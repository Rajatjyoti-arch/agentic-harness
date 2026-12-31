use crate::policy::{AuthorizedCall, is_bwrap_available};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

/// Errors arising during process lifecycle management.
#[derive(Debug, thiserror::Error)]
pub enum ExecutionError {
    #[error("Command execution timed out after {0:?}")]
    Timeout(Duration),

    #[error("Command execution was cancelled")]
    Cancelled,

    #[error("Process I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Output captured from a bounded process execution.
#[derive(Debug, Clone)]
pub struct ExecutionOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
    pub truncated: bool,
    pub duration: Duration,
}

/// Bounded subprocess runner enforcing Linux resource limits, environment sanitization,
/// output caps, minimal containerized bubblewrap confinement, and process-group termination.
pub struct ScopedRunner {
    workspace_root: PathBuf,
    default_timeout: Duration,
    max_output_bytes: usize,
    use_bwrap: bool,
    rlimit_as: u64,
}

impl ScopedRunner {
    /// Creates a new `ScopedRunner` locked to `workspace_root`.
    pub fn new(workspace_root: impl AsRef<Path>) -> Self {
        Self {
            workspace_root: workspace_root.as_ref().to_path_buf(),
            default_timeout: Duration::from_secs(30),
            max_output_bytes: 512 * 1024, // 512 KB
            use_bwrap: is_bwrap_available(),
            rlimit_as: 4 * 1024 * 1024 * 1024, // 4 GiB default virtual address space ceiling
        }
    }

    /// Configures the wall-clock execution timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.default_timeout = timeout;
        self
    }

    /// Configures the maximum stdout/stderr capture buffer size in bytes.
    pub fn with_max_output_bytes(mut self, max_bytes: usize) -> Self {
        self.max_output_bytes = max_bytes;
        self
    }

    /// Configures whether bubblewrap isolation is enabled. By default it is if bubblewrap is installed.
    pub fn with_bwrap(mut self, enabled: bool) -> Self {
        self.use_bwrap = enabled;
        self
    }

    /// Configures the maximum virtual address space limit (RLIMIT_AS) in bytes.
    pub fn with_rlimit_as(mut self, limit_bytes: u64) -> Self {
        self.rlimit_as = limit_bytes;
        self
    }

    /// Executes an authorized command within the sandboxed environment with cooperative cancellation.
    ///
    /// Accepts ONLY `&AuthorizedCall`, strictly guaranteeing that no unverified or raw commands
    /// can be dispatched without traversing the policy gate.
    pub async fn execute(
        &self,
        call: &AuthorizedCall,
        cancel_token: &CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        // Cargo can't write its lock file into a read-only workspace. So that is done before, and nothing
        // else is writable then.
        let cargo_lock = self.workspace_root.join("Cargo.lock");
        let missing = std::fs::metadata(&cargo_lock).map_or(true, |m| m.len() == 0);
        if missing && self.workspace_root.join("Cargo.toml").exists() {
            // Bubblewrap can only mount what is there.
            std::fs::File::create(&cargo_lock)?;
            let args = ["generate-lockfile", "--offline"].map(String::from);
            let made = self.run("cargo", &args, &cargo_lock, cancel_token).await;
            if !matches!(&made, Ok(out) if out.exit_code == Some(0)) {
                let _ = std::fs::remove_file(&cargo_lock);
                return made;
            }
        }
        let src_dir = self.workspace_root.join("src");
        self.run(call.exe(), call.args(), &src_dir, cancel_token)
            .await
    }

    /// Internal execution engine. Never exposed outside this module. In the sandbox, `writable` is the
    /// only place of the workspace that can be written to.
    async fn run(
        &self,
        program: &str,
        args: &[String],
        writable: &Path,
        cancel_token: &CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        // If bubblewrap is enabled, construct the sandboxed container command. If it isn't installed, that
        // fails. Running without it would be worse.
        let (exec_program, exec_args) = if self.use_bwrap {
            let mut bwrap_args = Vec::new();

            // Prevent TIOCSTI ioctl terminal injection
            bwrap_args.push("--new-session".to_string());

            // Minimal host layout: /usr read-only
            bwrap_args.extend([
                "--ro-bind".to_string(),
                "/usr".to_string(),
                "/usr".to_string(),
            ]);

            // Symlinks and system directories for /bin, /lib, /lib64
            for path_str in &["/bin", "/lib", "/lib64"] {
                let p = Path::new(path_str);
                if let Ok(meta) = std::fs::symlink_metadata(p) {
                    if meta.file_type().is_symlink() {
                        if let Ok(target) = std::fs::read_link(p) {
                            bwrap_args.extend([
                                "--symlink".to_string(),
                                target.to_string_lossy().to_string(),
                                path_str.to_string(),
                            ]);
                        }
                    } else if meta.is_dir() {
                        bwrap_args.extend([
                            "--ro-bind".to_string(),
                            path_str.to_string(),
                            path_str.to_string(),
                        ]);
                    }
                }
            }

            // Narrow /etc to dynamic linker files and timezone on Arch Linux:
            // /etc/ld.so.cache, /etc/ld.so.conf, /etc/ld.so.conf.d, and /etc/localtime.
            // Host files like /etc/passwd, /etc/shadow, /etc/machine-id, /etc/hostname are NOT bound.
            bwrap_args.extend(["--dir".to_string(), "/etc".to_string()]);
            for etc_file in &[
                "/etc/ld.so.cache",
                "/etc/ld.so.conf",
                "/etc/ld.so.conf.d",
                "/etc/localtime",
            ] {
                let p = Path::new(etc_file);
                if p.exists() {
                    bwrap_args.extend([
                        "--ro-bind".to_string(),
                        etc_file.to_string(),
                        etc_file.to_string(),
                    ]);
                }
            }

            // Standard runtime mounts: proc, dev (restricted/remounted read-only),
            // bounded /dev/shm (64 MiB), bounded /tmp (1 GiB)
            bwrap_args.extend([
                "--proc".to_string(),
                "/proc".to_string(),
                "--dev".to_string(),
                "/dev".to_string(),
                "--remount-ro".to_string(),
                "/dev".to_string(),
                "--dir".to_string(),
                "/dev/shm".to_string(),
                "--size".to_string(),
                "67108864".to_string(),
                "--tmpfs".to_string(),
                "/dev/shm".to_string(),
                "--size".to_string(),
                "1073741824".to_string(),
                "--tmpfs".to_string(),
                "/tmp".to_string(),
            ]);

            // Mask $HOME completely with a 64 MiB bounded tmpfs to prevent secret laundering and resource exhaustion
            if let Ok(home) = std::env::var("HOME") {
                let home_path = PathBuf::from(&home);
                if let Some(parent) = home_path.parent() {
                    bwrap_args.extend(["--dir".to_string(), parent.to_string_lossy().into_owned()]);
                }
                bwrap_args.extend([
                    "--dir".to_string(),
                    home_path.to_string_lossy().into_owned(),
                    "--size".to_string(),
                    "67108864".to_string(),
                    "--tmpfs".to_string(),
                    home_path.to_string_lossy().into_owned(),
                ]);
            }

            // Remount container root filesystem strictly read-only
            bwrap_args.extend(["--remount-ro".to_string(), "/".to_string()]);

            // Workspace confinement:
            // Mount workspace root strictly read-only. This protects Cargo.toml,
            // Cargo.lock, tests/, .cargo/, build.rs from being tampered with by
            // model code at test time.
            bwrap_args.extend([
                "--ro-bind".to_string(),
                self.workspace_root.to_string_lossy().into_owned(),
                self.workspace_root.to_string_lossy().into_owned(),
            ]);

            // Overlay src/ (model mutation zone) or the new lock file as read-write
            if writable.exists() {
                bwrap_args.extend([
                    "--bind".to_string(),
                    writable.to_string_lossy().into_owned(),
                    writable.to_string_lossy().into_owned(),
                ]);
            }

            // Explicitly enforce kernel-level read-only mount on tests/
            let tests_dir = self.workspace_root.join("tests");
            if tests_dir.is_dir() {
                bwrap_args.extend([
                    "--ro-bind".to_string(),
                    tests_dir.to_string_lossy().into_owned(),
                    tests_dir.to_string_lossy().into_owned(),
                ]);
            }

            // Target directory is NOT bound into the container.
            // CARGO_TARGET_DIR is redirected to /tmp/target in ephemeral tmpfs,
            // preventing build-cache poisoning or persistent artifact planting.

            bwrap_args.extend([
                "--chdir".to_string(),
                self.workspace_root.to_string_lossy().into_owned(),
                "--unshare-all".to_string(),
                "--die-with-parent".to_string(),
            ]);

            bwrap_args.push("--".to_string());
            bwrap_args.push(program.to_string());
            bwrap_args.extend_from_slice(args);
            eprintln!("[bwrap argv] bwrap {}", bwrap_args.join(" "));
            ("bwrap".to_string(), bwrap_args)
        } else {
            (program.to_string(), args.to_vec())
        };

        let mut cmd = Command::new(&exec_program);
        cmd.args(&exec_args);

        // 1. Working directory locked to workspace root
        cmd.current_dir(&self.workspace_root);

        // 2. Clear all environment variables and whitelist safe primitives only
        cmd.env_clear();
        if let Ok(path) = std::env::var("PATH") {
            cmd.env("PATH", path);
        }
        if let Ok(home) = std::env::var("HOME") {
            cmd.env("HOME", home);
        }
        cmd.env("RUST_BACKTRACE", "1");
        cmd.env("CARGO_TARGET_DIR", "/tmp/target");

        // 3. Process Group Leader & POSIX Resource Limits via pre_exec
        let rlimit_as = self.rlimit_as;
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(move || {
                // Isolate child into its own process group to prevent orphan leaks
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }

                // Without its limits a command must not start. A lower one that is there already stays.
                let limit = |kind, soft: u64, hard: u64| {
                    let mut now = libc::rlimit {
                        rlim_cur: 0,
                        rlim_max: 0,
                    };
                    if libc::getrlimit(kind, &mut now) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    now.rlim_max = now.rlim_max.min(hard);
                    now.rlim_cur = now.rlim_cur.min(soft);
                    if libc::setrlimit(kind, &now) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                };
                // Seconds of computing, bytes of address space, bytes of a file.
                limit(libc::RLIMIT_CPU, 60, 61)?;
                limit(libc::RLIMIT_AS, rlimit_as, rlimit_as)?;
                limit(libc::RLIMIT_FSIZE, 64 << 20, 64 << 20)?;

                Ok(())
            });
        }

        // Configure piped stdout and stderr for streaming truncation
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        cmd.kill_on_drop(true);

        let start_time = Instant::now();
        let mut child = cmd.spawn()?;

        let group = ProcessGroup(child.id());
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let max_bytes = self.max_output_bytes;

        // The pipes only end when every process that holds them has ended.
        let finish = async {
            let wait = async {
                let status = child.wait().await;
                drop(group);
                status
            };
            tokio::join!(
                wait,
                read_capped(stdout, max_bytes),
                read_capped(stderr, max_bytes)
            )
        };

        // Wait with wall-clock timeout and cooperative cancellation token
        let timeout_duration = self.default_timeout;
        let finished = tokio::select! {
            res = finish => Ok(res),
            _ = tokio::time::sleep(timeout_duration) => Err(ExecutionError::Timeout(timeout_duration)),
            _ = cancel_token.cancelled() => Err(ExecutionError::Cancelled),
        };

        match finished {
            Ok((status, (stdout, stdout_cut), (stderr, stderr_cut))) => Ok(ExecutionOutput {
                stdout,
                stderr,
                exit_code: status?.code(),
                truncated: stdout_cut || stderr_cut,
                duration: start_time.elapsed(),
            }),
            Err(err) => {
                // It has been killed. Reap the child to prevent zombies
                let _ = child.wait().await;
                Err(err)
            }
        }
    }
}

/// Keeps up to `max_bytes`, and tells whether there was more. Then the middle is missing: tests say at
/// the end how they went.
async fn read_capped(pipe: Option<impl AsyncRead + Unpin>, max_bytes: usize) -> (String, bool) {
    const GAP: &[u8] = b"\n[...]\n";
    let tail = max_bytes / 2;
    let head = max_bytes.saturating_sub(tail + GAP.len());
    let mut buf = Vec::new();
    let mut truncated = false;
    if let Some(mut pipe) = pipe {
        // Closed too early, the pipe would end the program in the middle of its work.
        while pipe.read_buf(&mut buf).await.is_ok_and(|n| n > 0) {
            if buf.len() > 2 * max_bytes {
                buf.drain(head..buf.len() - tail);
                truncated = true;
            }
        }
    }
    if truncated || buf.len() > max_bytes {
        buf.splice(head..buf.len() - tail, GAP.iter().copied());
        truncated = true;
    }
    (String::from_utf8_lossy(&buf).into_owned(), truncated)
}

/// The command and all that it has started. Dropping this kills what is left of it: after a timeout or
/// a cancel, when nobody waits for the result any more, and also when the command has ended by itself.
struct ProcessGroup(Option<u32>);

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(id) = self.0 {
            unsafe { libc::kill(-(id as i32), libc::SIGKILL) };
        }
    }
}
