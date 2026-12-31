//! Runs commands: with a time limit, an output limit, no leftovers, and fenced in on Linux.

use crate::cancel::Cancel;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    Sh,
    PowerShell,
}

impl Shell {
    pub fn here() -> Self {
        if cfg!(windows) { Shell::PowerShell } else { Shell::Sh }
    }

    pub fn name(self) -> &'static str {
        match self {
            Shell::Sh => "Linux shell",
            Shell::PowerShell => "Windows PowerShell",
        }
    }
}

/// What keeps a command from doing more than it should.
#[derive(Clone, Debug, PartialEq)]
pub enum Fence {
    /// The user said yes to exactly this command, or the system offers nothing.
    None,
    /// For commands that only look: the whole disk is read-only. Everything else stays as it
    /// is, because a container would show wrong owners, groups and processes.
    Look { tmp: PathBuf },
    /// For commands that change things: only the working folder can change.
    Folder { tmp: PathBuf, network: bool },
}

#[derive(Clone, Debug)]
pub struct Job<'a> {
    pub command: &'a str,
    pub cwd: &'a Path,
    pub limit: Duration,
    pub fence: Fence,
    /// The user may need to type a password (sudo), so stay attached to their terminal.
    pub attached: bool,
    /// Something keeps running after the command returns. Its output goes to this file.
    pub log: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Exited(i32),
    TimedOut,
    Cancelled,
    NotStarted,
}

#[derive(Clone, Debug)]
pub struct Out {
    pub text: String,
    /// Its result, apart from messages, is empty or nothing but a zero.
    pub nothing: bool,
    pub end: End,
    pub ms: u64,
}

impl Out {
    pub fn ok(&self) -> bool {
        // 141 is `yes | head`: the reader had enough. Nothing went wrong.
        matches!(self.end, End::Exited(0 | 141))
    }
}

/// Of a longer output only the first and the last part are kept. Errors are at the end.
const KEEP: usize = 2 * 1024 * 1024;

pub fn sandbox_available() -> bool {
    use std::sync::OnceLock;
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        cfg!(target_os = "linux")
            && crate::sys::which("bwrap").is_some()
            // Present is not enough: some kernels forbid unprivileged namespaces.
            && std::process::Command::new("bwrap")
                .args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--unshare-pid", "true"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
    })
}

/// Services that would do things for a command outside the sandbox if it could reach them.
const SERVICES: &[&str] = &[
    "/run/user", "/run/dbus", "/run/systemd", "/run/docker.sock", "/run/podman", "/run/containerd", "/run/libvirt",
    "/run/snapd.socket",
];

/// Variables that hold keys, or lead to the desktop, where a program could type for the user.
fn is_sensitive(name: &str) -> bool {
    let n = name.to_uppercase();
    // Without its GIT_CONFIG_KEY_0, git would refuse to work with the rest of them.
    ["KEY", "TOKEN", "SECRET", "PASSW", "CREDENTIAL", "GIT_CONFIG_COUNT", "GIT_CONFIG_VALUE", "GIT_CONFIG_PARAMETERS"]
        .iter()
        .any(|w| n.contains(w))
        || matches!(
            n.as_str(),
            "SSH_AUTH_SOCK"
                | "DBUS_SESSION_BUS_ADDRESS"
                | "GPG_AGENT_INFO"
                | "DISPLAY"
                | "WAYLAND_DISPLAY"
                | "XAUTHORITY"
                | "XDG_RUNTIME_DIR"
        )
}

/// Whether a failure looks like the sandbox's doing rather than the command's own.
pub fn needs_outside(output: &str) -> bool {
    [
        "Read-only file system", "Permission denied (publickey", "Could not read from remote repository",
        "could not read Username", "Host key verification failed", "no new privileges", "cannot open display",
        "Missing X server", "Failed to connect to bus", "Cannot connect to the Docker daemon", "could not lock config file",
        "Device or resource busy",
    ]
    .iter()
    .any(|w| output.contains(w))
}

/// Programs that do the same job, the usual one first. Models often know only one of them, and Arch
/// for example comes without `netstat` and `ifconfig`.
const ALIKE: &[&[&str]] = &[
    &["ss", "nmap", "lsof", "nc", "netstat"],
    &["ip", "ifconfig", "route", "arp"],
    &["curl", "wget"],
    &["python3", "python"],
    &["pip3", "pip", "pipx", "uv"],
    &["node", "nodejs", "bun", "deno"],
    &["dig", "drill", "nslookup", "host", "resolvectl", "getent"],
    &["traceroute", "tracepath", "mtr"],
    &["pacman", "apt", "apt-get", "dnf", "yum", "zypper", "apk"],
    &["bsdtar", "unzip", "zip", "7z", "unrar", "tar"],
    &["find", "fd", "locate", "tree"],
    &["grep", "rg", "ag", "ack"],
    &["python3", "awk", "bc", "jq"],
    &["xxd", "hexdump", "od"],
    &["magick", "convert", "ffmpeg"],
    &["podman", "docker"],
    &["systemctl", "service"],
    &["pkill", "killall"],
    &["ps", "top", "htop"],
];

/// If a command was not found: what to use instead, out of what is installed.
pub fn instead(output: &str) -> Option<String> {
    let missing = output.lines().find_map(|l| {
        let (before, _) = l.split_once(": command not found").or_else(|| l.split_once(": not found"))?;
        before.rsplit([' ', ':']).next()
    })?;
    let alike = ALIKE.iter().filter(|g| g.contains(&missing)).flat_map(|g| g.iter());
    let there: Vec<&str> = alike.copied().filter(|p| *p != missing && crate::sys::which(p).is_some()).collect();
    (!there.is_empty()).then(|| format!("{missing} is not installed here. These are: {}", there.join(", ")))
}

/// Whether a failure is about reaching other computers.
pub fn needs_network(output: &str) -> bool {
    [
        "Temporary failure in name resolution", "Could not resolve", "Network is unreachable", "Name or service not known",
        "Failed to resolve", "Failed to connect to", "Connection refused",
    ]
    .iter()
    .any(|w| output.contains(w))
}

/// Where git keeps settings and hooks that it runs on its own, later and outside the sandbox.
/// The name is enough: a command may have removed the rest to make it look like something else.
/// shortcut: only the first 50 and not those more than two folders down; look further if people
/// work above that many.
fn repositories(cwd: &Path) -> Vec<PathBuf> {
    let folders = |d: &Path| -> Vec<PathBuf> {
        let all = std::fs::read_dir(d).into_iter().flatten().flatten();
        all.filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()
    };
    let near = folders(cwd);
    let below: Vec<PathBuf> = near.iter().flat_map(|d| folders(d)).collect();
    let mut all: Vec<PathBuf> = std::iter::once(cwd.to_path_buf()).chain(near).chain(below).map(|d| d.join(".git")).collect();
    all.extend(folders(&cwd.join(".git/modules")));
    all.retain(|g| g.exists());
    all.truncate(50);
    all
}

fn bwrap_args(job: &Job<'_>, tmp: &Path, network: bool) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut add = |parts: &[&str]| a.extend(parts.iter().map(|s| (*s).to_string()));
    add(&["--new-session", "--unshare-pid", "--unshare-ipc", "--unshare-uts"]);
    if job.log.is_none() {
        add(&["--die-with-parent"]);
    }
    if !network {
        add(&["--unshare-net"]);
    }
    let cwd = job.cwd.to_string_lossy();
    // Later mounts cover earlier ones, so everything that hides something comes last.
    add(&["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
    add(&["--bind", &tmp.to_string_lossy(), "/tmp", "--bind", &cwd, &cwd, "--chdir", &cwd]);
    let repos = repositories(job.cwd);
    // Neither they nor the folders around them can be moved away, to put another in their place.
    let around: BTreeSet<&Path> = repos.iter().flat_map(|g| g.ancestors().take_while(|p| *p != job.cwd)).collect();
    for p in around {
        let s = p.to_string_lossy();
        add(&["--bind", &s, &s]);
    }
    for git in &repos {
        // In a submodule it is a file that says where the real one is.
        let parts = if git.is_file() { vec![git.clone()] } else { vec![git.join("hooks"), git.join("config")] };
        for f in parts {
            let s = f.to_string_lossy();
            match f.exists() {
                true => add(&["--ro-bind", &s, &s]),
                false if f.ends_with("hooks") => add(&["--tmpfs", &s]),
                false => add(&["--ro-bind", "/dev/null", &s]),
            }
        }
    }
    let places = crate::files::private_places().iter().cloned().chain(SERVICES.iter().map(PathBuf::from));
    for p in places {
        // Mounting over a link fails, so cover what it points to.
        let Ok(p) = p.canonicalize() else { continue };
        if job.cwd.starts_with(&p) {
            continue; // the user is working in there
        }
        let s = p.to_string_lossy();
        if p.is_dir() {
            add(&["--tmpfs", &s]);
        } else {
            add(&["--ro-bind", "/dev/null", &s]);
        }
    }
    add(&["--ro-bind-try", "/run/systemd/resolve", "/run/systemd/resolve"]); // name lookups
    a
}

fn build(job: &Job<'_>) -> Command {
    let mut cmd = match Shell::here() {
        Shell::Sh => {
            let bash = Path::new("/bin/bash").exists();
            let sh = if bash { "/bin/bash" } else { "/bin/sh" };
            let mut c = match &job.fence {
                Fence::Folder { tmp, network } => {
                    let mut c = Command::new("bwrap");
                    c.args(bwrap_args(job, tmp, *network)).arg("--").arg(sh);
                    c
                }
                _ => Command::new(sh),
            };
            if bash {
                // Without this, `make | tail` succeeds even when make fails.
                c.args(["-o", "pipefail"]);
            }
            c.arg("-c").arg(job.command);
            c
        }
        Shell::PowerShell => {
            let mut c = Command::new("powershell.exe");
            c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command"]);
            c.arg(format!(
                "[Console]::OutputEncoding=[Text.Encoding]::UTF8\n{}\n$ok=$?\nif ($LASTEXITCODE) {{ exit $LASTEXITCODE }}\nif (-not $ok) {{ exit 1 }}",
                job.command
            ));
            c
        }
    };
    let log = job.log.as_ref().and_then(|p| std::fs::File::create(p).ok());
    let pipe = || log.as_ref().and_then(|f| f.try_clone().ok()).map_or_else(Stdio::piped, Stdio::from);
    cmd.current_dir(job.cwd)
        .stdin(if job.attached { Stdio::inherit() } else { Stdio::null() })
        .stdout(pipe())
        .stderr(pipe())
        .kill_on_drop(true);
    // Programs that detect a terminal page or colour their output, which only wastes tokens.
    for (k, v) in [
        ("NO_COLOR", "1"),
        ("TERM", "dumb"),
        ("PAGER", "cat"),
        ("GIT_PAGER", "cat"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("PYTHONUNBUFFERED", "1"),
        // Python takes its compiled copy for current if a file changed twice within a second.
        ("PYTHONDONTWRITEBYTECODE", "1"),
        ("DEBIAN_FRONTEND", "noninteractive"),
    ] {
        cmd.env(k, v);
    }
    if job.fence != Fence::None {
        for (k, _) in std::env::vars_os() {
            if is_sensitive(&k.to_string_lossy()) {
                cmd.env_remove(k);
            }
        }
    }
    #[cfg(target_os = "linux")]
    if let Fence::Look { tmp } = &job.fence {
        cmd.env("TMPDIR", tmp);
        if let Some(rules) = landlock::look_only(tmp) {
            // SAFETY: between fork and exec this makes two system calls and nothing else.
            unsafe { cmd.pre_exec(move || landlock::enter(&rules)) };
        }
    }
    #[cfg(unix)]
    if !job.attached {
        cmd.process_group(0); // so a timeout can stop the whole family
    }
    crate::sys::ends_with_us(&mut cmd);
    cmd
}

/// The kernel's own fence. It needs no other program and no special rights.
#[cfg(target_os = "linux")]
mod landlock {
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::path::{Path, PathBuf};

    const WRITE: u64 = 1 << 1;
    const READ: u64 = 1 << 2;
    const TRUNCATE: u64 = 1 << 14;
    /// Writing, deleting, and creating files, folders, links, sockets and devices.
    const CHANGES: u64 = WRITE | 0b1_1111_1111 << 4;

    #[repr(C)]
    struct Rules {
        files: u64,
        network: u64,
        scope: u64,
    }

    #[repr(C, packed)]
    struct Below {
        allow: u64,
        folder: i32,
    }

    /// Prepares the rules: nothing can change except in `tmp`, no connections, and private files
    /// can't be read. `None` if the kernel is too old.
    pub fn look_only(tmp: &Path) -> Option<OwnedFd> {
        // SAFETY: asks for the version only; the pointer is null and the size zero, as documented.
        let version = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<Rules>(), 0usize, 1u32) };
        if version < 1 {
            return None;
        }
        let truncate = if version >= 3 { TRUNCATE } else { 0 };
        let rules = Rules { files: CHANGES | READ | truncate, network: 3, scope: 3 };
        // Older kernels refuse fields they don't know.
        let size: usize = if version >= 6 {
            24
        } else if version >= 4 {
            16
        } else {
            8
        };
        // SAFETY: `rules` is at least `size` bytes long and outlives the call.
        let fd = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, &raw const rules, size, 0u32) };
        if fd < 0 {
            return None;
        }
        // SAFETY: the kernel just gave us this descriptor and nobody else has it.
        let set = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        allow(&set, Path::new("/dev/null"), WRITE | READ | truncate);
        allow(&set, tmp, CHANGES | READ | truncate);
        let hidden: Vec<PathBuf> = crate::files::private_places().iter().filter_map(|p| p.canonicalize().ok()).collect();
        allow_reading(&set, Path::new("/"), &hidden);
        Some(set)
    }

    /// Rules can only add places, so everything around a private one is added piece by piece.
    fn allow_reading(set: &OwnedFd, at: &Path, hidden: &[PathBuf]) {
        if !hidden.iter().any(|h| h.starts_with(at)) {
            allow(set, at, READ);
        } else if !hidden.iter().any(|h| h == at) {
            for e in std::fs::read_dir(at).into_iter().flatten().flatten() {
                // What a link points to is reached, or hidden, at its own place.
                if e.file_type().is_ok_and(|t| !t.is_symlink()) {
                    allow_reading(set, &e.path(), hidden);
                }
            }
        }
    }

    fn allow(set: &OwnedFd, path: &Path, what: u64) {
        use std::os::unix::fs::OpenOptionsExt;
        let Ok(f) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_PATH).open(path) else { return };
        let rule = Below { allow: what, folder: f.as_raw_fd() };
        // SAFETY: both descriptors are open and `rule` has the layout the kernel expects.
        unsafe { libc::syscall(libc::SYS_landlock_add_rule, set.as_raw_fd(), 1u32, &raw const rule, 0u32) };
    }

    /// Puts the calling process, and everything it will start, behind the rules.
    pub fn enter(set: &OwnedFd) -> io::Result<()> {
        // SAFETY: plain system calls on a descriptor that stays open until exec.
        unsafe {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::syscall(libc::SYS_landlock_restrict_self, set.as_raw_fd(), 0u32) != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

/// The first and the last part of what a command prints.
#[derive(Default)]
struct Kept {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    lost: usize,
}

impl Kept {
    fn push(&mut self, bytes: &[u8]) {
        let (first, rest) = bytes.split_at(bytes.len().min(KEEP - self.head.len()));
        self.head.extend_from_slice(first);
        self.tail.extend(rest);
        let over = self.tail.len().saturating_sub(KEEP);
        self.tail.drain(..over);
        self.lost += over;
    }

    fn text(&mut self) -> String {
        let mut all = std::mem::take(&mut self.head);
        if self.lost > 0 {
            all.extend_from_slice(format!("\n[{} bytes left out here]\n", self.lost).as_bytes());
        }
        all.extend(self.tail.drain(..));
        clean(&String::from_utf8_lossy(&all))
    }
}

/// Runs the job to its end. `on_text` sees output as it arrives.
pub async fn run(job: &Job<'_>, cancel: &Cancel, on_text: &dyn Fn(&str)) -> Out {
    let begin = Instant::now();
    if let Fence::Folder { tmp, .. } | Fence::Look { tmp } = &job.fence {
        let _ = std::fs::create_dir_all(tmp);
    }
    let nothing = Cell::new(true);
    let done = |text: String, end| Out { text, nothing: nothing.get(), end, ms: begin.elapsed().as_millis() as u64 };
    let mut child = match build(job).spawn() {
        Ok(c) => c,
        Err(e) => return done(format!("could not start the shell: {e}"), End::NotStarted),
    };
    let family = Family::of(&child, job.attached);

    let kept = RefCell::new(Kept::default());
    let (out, err) = (child.stdout.take(), child.stderr.take());
    let on_result = |t: &str| {
        nothing.set(nothing.get() && t.chars().all(|c| c.is_whitespace() || c == '0'));
        on_text(t);
    };
    let io = async {
        tokio::join!(pump(out, &kept, &on_result), pump(err, &kept, on_text));
    };
    tokio::pin!(io);
    let limit = tokio::time::sleep(job.limit);
    tokio::pin!(limit);

    let mut drained = false;
    let end = loop {
        tokio::select! {
            biased;
            () = cancel.wait() => break End::Cancelled,
            () = &mut limit => break End::TimedOut,
            s = child.wait() => break s.map_or(End::NotStarted, |s| End::Exited(code(&s))),
            () = &mut io, if !drained => drained = true,
        }
    };
    if !matches!(end, End::Exited(_)) {
        family.stop(&mut child).await;
    }
    if !drained {
        // Something started in the background may hold the pipe open. Don't wait for it.
        let _ = tokio::time::timeout(Duration::from_millis(300), &mut io).await;
    }
    if let Some(log) = &job.log {
        // Long enough for a server that can't start to say why.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        kept.borrow_mut().push(&std::fs::read(log).unwrap_or_default());
    }
    let text = kept.borrow_mut().text();
    done(text, end)
}

fn code(s: &std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        s.code().or_else(|| s.signal().map(|n| 128 + n)).unwrap_or(-1)
    }
    #[cfg(not(unix))]
    s.code().unwrap_or(-1)
}

async fn pump<R: AsyncRead + Unpin>(from: Option<R>, kept: &RefCell<Kept>, on_text: &dyn Fn(&str)) {
    let Some(mut from) = from else { return };
    let mut chunk = [0u8; 8192];
    while let Ok(n) = from.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        kept.borrow_mut().push(&chunk[..n]);
        on_text(&String::from_utf8_lossy(&chunk[..n]));
    }
}

/// Removes colour codes and keeps only the final state of progress bars that redraw a line.
fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\u{1b}' => match it.peek() {
                Some('[') => {
                    it.next();
                    while it.next().is_some_and(|c| !c.is_ascii_alphabetic()) {}
                }
                Some(']') => while it.next().is_some_and(|c| c != '\u{7}' && c != '\\') {},
                _ => {
                    it.next();
                }
            },
            '\r' if it.peek() == Some(&'\n') => {}
            '\r' => {
                let line = out.rfind('\n').map_or(0, |i| i + 1);
                out.truncate(line);
            }
            '\u{8}' => {
                out.pop();
            }
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out.trim_end().to_string()
}

/// The command and everything it started, so all of it can be stopped together.
struct Family {
    #[cfg(unix)]
    group: Option<i32>,
    #[cfg(windows)]
    job: windows_sys::Win32::Foundation::HANDLE,
}

impl Family {
    fn of(child: &tokio::process::Child, attached: bool) -> Self {
        #[cfg(unix)]
        {
            Self { group: child.id().filter(|_| !attached).map(|p| p as i32) }
        }
        #[cfg(windows)]
        // SAFETY: the handles come from the OS and the info struct is sized as required.
        unsafe {
            use windows_sys::Win32::System::JobObjects::*;
            let _ = attached;
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of_val(&info) as u32,
            );
            if let Some(h) = child.raw_handle() {
                AssignProcessToJobObject(job, h as _);
            }
            Self { job }
        }
    }

    async fn stop(&self, child: &mut tokio::process::Child) {
        #[cfg(unix)]
        if let Some(g) = self.group {
            // SAFETY: signals only the process group we created for this command.
            unsafe { libc::kill(-g, libc::SIGTERM) };
            let _ = tokio::time::timeout(Duration::from_millis(1500), child.wait()).await;
            // Also for children that ignored SIGTERM while the leader obeyed it.
            unsafe { libc::kill(-g, libc::SIGKILL) };
        }
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    }
}

#[cfg(windows)]
impl Drop for Family {
    fn drop(&mut self) {
        // SAFETY: closing the job we own; with KILL_ON_JOB_CLOSE this also stops leftovers.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.job) };
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn job<'a>(command: &'a str, cwd: &'a Path) -> Job<'a> {
        Job { command, cwd, limit: Duration::from_secs(10), fence: Fence::None, attached: false, log: None }
    }

    async fn go(j: Job<'_>) -> Out {
        run(&j, &Cancel::default(), &|_| {}).await
    }

    /// A working folder and a temporary folder, outside /tmp because the sandbox replaces that.
    fn place() -> (PathBuf, PathBuf, PathBuf) {
        let base = Path::new("/var/tmp").join(format!("sahayak-exec-{}", crate::sys::new_id()));
        let (work, tmp) = (base.join("work"), base.join("tmp"));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&tmp).unwrap();
        (base, work, tmp)
    }

    #[cfg(unix)]
    #[test]
    fn keys_stay_out_of_commands() {
        for key in ["OPENAI_API_KEY", "GH_TOKEN", "DISPLAY", "GIT_CONFIG_KEY_0", "GIT_CONFIG_VALUE_0", "GIT_CONFIG_COUNT"] {
            assert!(is_sensitive(key), "{key}");
        }
        assert!(!["PATH", "HOME", "GIT_CONFIG_GLOBAL", "LANG"].into_iter().any(is_sensitive));
    }

    #[test]
    fn knows_what_to_use_instead() {
        let hint = instead("a.txt\n/bin/bash: line 1: fd: command not found").unwrap();
        assert!(hint.starts_with("fd is not installed here. These are: find"), "{hint}");
        assert!(instead("sh: 1: rg: not found").unwrap().contains("grep"));
        assert_eq!(instead("bash: line 1: frobnicate: command not found"), None);
        assert_eq!(instead("404: not found"), None);
    }

    #[tokio::test]
    async fn captures_output_and_exit_code() {
        let tmp = std::env::temp_dir();
        let seen = RefCell::new(String::new());
        let out = run(&job("echo hi; echo err >&2; exit 3", &tmp), &Cancel::default(), &|s| {
            seen.borrow_mut().push_str(s);
        })
        .await;
        assert_eq!(out.end, End::Exited(3));
        assert!(out.text.contains("hi") && out.text.contains("err"));
        assert!(seen.borrow().contains("hi"));
        assert!(!go(job("false | tail -5", &tmp)).await.ok(), "a failure in front of a pipe counts");
        assert!(go(job("yes | head -1", &tmp)).await.ok());
    }

    #[test]
    fn long_output_keeps_both_ends() {
        let mut k = Kept::default();
        k.push(b"first line\n");
        for _ in 0..600 {
            k.push(&[b'x'; 8192]);
        }
        k.push(b"\nerror: the reason");
        let t = k.text();
        assert!(t.starts_with("first line") && t.ends_with("error: the reason"));
        assert!(t.contains("bytes left out here") && t.len() < 2 * KEEP + 100);
    }

    #[tokio::test]
    async fn timeout_stops_children_too() {
        let tmp = std::env::temp_dir();
        let mark = format!("sleep 31.{}", std::process::id());
        let cmd = format!("({mark} & {mark}) ; wait");
        let mut j = job(&cmd, &tmp);
        j.limit = Duration::from_millis(300);
        assert_eq!(go(j).await.end, End::TimedOut);
        let begin = Instant::now();
        while !std::process::Command::new("pgrep").args(["-f", &format!("^{mark}")]).output().unwrap().stdout.is_empty() {
            assert!(begin.elapsed() < Duration::from_secs(5), "left running");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn cancel_stops_at_once() {
        let tmp = std::env::temp_dir();
        let (c, begin) = (Cancel::default(), Instant::now());
        let j = job("sleep 20", &tmp);
        let (out, ()) = tokio::join!(run(&j, &c, &|_| {}), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            c.cancel();
        });
        assert_eq!(out.end, End::Cancelled);
        assert!(begin.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn cleans_colours_and_progress_bars() {
        assert_eq!(clean("\u{1b}[31mred\u{1b}[0m\r\n10%\r50%\r100%\nend\n"), "red\n100%\nend");
    }

    #[tokio::test]
    async fn background_programs_keep_running_in_the_sandbox() {
        let (base, work, tmp) = place();
        let mark = format!("sleep 41.{}", std::process::id());
        for fence in [Fence::None, Fence::Folder { tmp: tmp.clone(), network: true }] {
            if fence != Fence::None && !sandbox_available() {
                continue;
            }
            let cmd = format!("(echo up; exec {mark}) & echo started");
            let mut j = job(&cmd, &work);
            (j.fence, j.log) = (fence, Some(tmp.join("bg.log")));
            let begin = Instant::now();
            let out = go(j).await;
            assert!(out.ok() && out.text.contains("started") && out.text.contains("up"), "{out:?}");
            assert!(begin.elapsed() < Duration::from_secs(5));
            let running = || std::process::Command::new("pgrep").args(["-f", &format!("^{mark}")]).output().unwrap().stdout;
            assert!(!running().is_empty(), "it was stopped");
            let _ = std::process::Command::new("pkill").args(["-f", &format!("^{mark}")]).status();
            while !running().is_empty() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[tokio::test]
    async fn looking_shows_the_real_system_but_changes_nothing() {
        let (base, work, tmp) = place();
        if landlock::look_only(&tmp).is_none() {
            eprintln!("skipped: this kernel has no Landlock");
            return;
        }
        std::fs::write(work.join("a"), "text").unwrap();
        let look = |c| Job { fence: Fence::Look { tmp: tmp.clone() }, ..job(c, &work) };
        for c in
            ["echo x > b", "echo x > a", "rm a", "mkdir d", "ln -s a l", "mv a c", "truncate -s0 a", "echo x > /tmp/sahayak-x"]
        {
            assert!(!go(look(c)).await.ok(), "{c} worked");
        }
        assert_eq!(std::fs::read_to_string(work.join("a")).unwrap(), "text");
        assert!(go(look("cat a 2>/dev/null; ls | sort > /dev/null")).await.ok());
        assert!(!go(look("exec 3<>/dev/tcp/127.0.0.1/11434")).await.ok(), "no connections");
        // Owners and groups are the real ones. In a container both would be wrong.
        for c in ["id", "ls -ld /etc /usr/bin", "ps -e | wc -l"] {
            let (real, seen) = (go(job(c, &work)).await.text, go(look(c)).await.text);
            if c.starts_with("ps") {
                let n = |s: &str| s.trim().parse::<i64>().unwrap();
                assert!((n(&real) - n(&seen)).abs() < 25, "{real} {seen}");
            } else {
                assert_eq!(real, seen, "{c}");
            }
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[tokio::test]
    async fn the_sandbox_only_lets_the_folder_change() {
        if !sandbox_available() {
            eprintln!("skipped: bubblewrap is not usable here");
            return;
        }
        let (base, work, tmp) = place();
        let repos = [".git", "sub/.git", ".git/modules/lib"];
        for r in repos {
            std::fs::create_dir_all(work.join(r).join("hooks")).unwrap();
            std::fs::write(work.join(r).join("HEAD"), "x").unwrap();
            std::fs::write(work.join(r).join("config"), "x").unwrap();
        }
        std::fs::create_dir(work.join("module")).unwrap();
        std::fs::write(work.join("module/.git"), "gitdir: ../.git/modules/lib").unwrap();
        let outside = base.join("outside.txt");
        std::fs::write(&outside, "safe").unwrap();
        // Git would run what is written there later, outside.
        let ways = ["echo x > R/hooks/pre-commit", "echo x > R/config", "mv R old", "rm -rf R"];
        let mut later: Vec<String> = repos.iter().flat_map(|r| ways.map(|w| w.replace('R', r))).collect();
        later.extend(["mv sub old", "mv .git/modules old", "echo gitdir: ../evil > module/.git"].map(String::from));
        let fine = repos.map(|r| format!("echo x > {r}/index"));
        let fenced = |c, network| Job { fence: Fence::Folder { tmp: tmp.clone(), network }, ..job(c, &work) };
        assert!(go(fenced("echo a > in.txt && cat in.txt", true)).await.ok());
        assert!(work.join("in.txt").exists());

        let bad = format!("echo gone > {}", outside.display());
        let out = go(fenced(&bad, true)).await;
        assert!(!out.ok() && needs_outside(&out.text), "{out:?}");
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "safe");
        // Twice, because what a failed one leaves behind must not help the next.
        for bad in later.iter().chain(&later) {
            assert!(!go(fenced(bad, true)).await.ok(), "{bad}");
            for r in repos.map(|r| work.join(r)) {
                assert_eq!(std::fs::read_to_string(r.join("config")).unwrap(), "x", "{bad}");
                assert!(!r.join("hooks/pre-commit").exists(), "{bad}");
            }
        }
        for fine in &fine {
            assert!(go(fenced(fine, true)).await.ok(), "{fine}");
        }

        // /tmp is kept between commands but is not the real /tmp.
        assert!(go(fenced("echo b > /tmp/kept", true)).await.ok());
        assert_eq!(go(fenced("cat /tmp/kept", true)).await.text, "b");
        assert!(tmp.join("kept").exists());
        assert_eq!(go(fenced("cat /proc/net/dev | grep -c :", false)).await.text, "1", "only loopback");
        std::fs::remove_dir_all(&base).unwrap();
    }
}
