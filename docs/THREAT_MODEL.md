# Threat Model & Security Architecture (`agentic-harness`)

## 1. Threat Profile
The agent harness executes LLM-proposed actions against a local code repository. Language models frequently hallucinate destructive command arguments, attempt unauthorized file traversals, invoke shell interpreters with arbitrary sub-shells, or perform reward hacking by rewriting tests to artificially pass verification.

The goal of this security architecture is to provide **fail-closed, type-enforced, kernel-isolated confinement** where untrusted model outputs cannot escape declared workspace boundaries, access host secrets, execute arbitrary commands, or change what is in `tests/`. Unit tests inside of `src/` are not protected, and whether code is honest with the tests is another matter (see section 4).

---

## 2. Controls Currently Implemented and Tested

- **Type-Enforced Execution Gate (`AuthorizedCall`):**
  - `AuthorizedCall` has private fields (`exe: String, args: Vec<String>`) with no public constructor outside `src/policy.rs`.
  - The only mechanism to construct an `AuthorizedCall` is via successful evaluation by a `Policy` (`evaluate`).
  - `ScopedRunner::execute` accepts ONLY `&AuthorizedCall`. All raw, untrusted execution entry points have been eliminated.
  - Automated verification commands traverse the identical policy gate.
  - Every call has an id of its own, commands of the harness included. For a command the policy is asked twice, by the loop and by the tool, with the same id (tested by `test_11e_the_policy_can_tell_all_calls_apart`).

- **Fail-Closed Policy Allowlist:**
  - Allowed binaries are strictly limited to `["cargo", "rustc"]`.
  - Dangerous utilities (`cat`, `ls`, `git`) and shell interpreters (`sh`, `bash`, `zsh`, `python*`, `node`, `perl`, `ruby`, `env`) are denied at policy evaluation.
  - File operations must traverse typed, path-jailed tools (`read_file`, `write_file`, `list_dir`).
  - `write_file` only writes inside of `src/`, also if a command has put a link in there that leads elsewhere (tested by `test_11e_a_link_in_src_leads_nowhere_else`).

- **Kernel-Level Bubblewrap Confinement:**
  - **No Fallback:** If Bubblewrap is not installed, the default policy denies every command. A runner that was told to use it with `with_bwrap(true)` fails, too, instead of running the command without it.
  - **Read-Only Container Root (`--remount-ro /`):** The container root tmpfs is remounted strictly read-only. Creating files under `/` fails with `EROFS` (tested by `test_11d_sandbox_root_ro_write_fails_with_erofs`).
  - **Read-Only Device Filesystem (`--remount-ro /dev`):** Devtmpfs contains only standard POSIX virtual device nodes (`null`, `zero`, `full`, `random`, `urandom`, `tty`) and is remounted read-only.
  - **Read-Only `tests/` (`--ro-bind tests/ tests/`):** The test directory has a dedicated read-only kernel mount. Writes fail with `EROFS` (tested by `test_11d_sandbox_tests_dir_ro_write_fails_with_erofs`).
  - **Read-Only Workspace Configuration:** Root workspace files (`Cargo.toml`, `Cargo.lock`, `.cargo/`, `build.rs`) are mounted read-only. Overwrites fail with `EROFS` (tested by `test_11d_sandbox_unintended_workspace_cargo_toml_ro_fails`).
  - **Authorized `src/` Read-Write Zone:** Only `<workspace>/src` is mounted read-write for model mutations (tested by `test_11d_sandbox_authorized_src_dir_write_succeeds`).
  - **Host Path Isolation:** Host sensitive directories (`/etc/shadow`, `/etc/passwd`, `/root`, host `$HOME`) are completely unmapped or masked with empty tmpfs (tested by `test_11d_sandbox_unauthorized_host_paths_inaccessible`).
  - **Ephemeral Compilation Cache:** Host `target/` is not bound; `CARGO_TARGET_DIR` points to `/tmp/target` in tmpfs, eliminating build-cache poisoning (tested by `test_g1_target_dir_tmpfs_confinement_prevents_cache_poisoning`).
  - **Bounded `tmpfs` Limits:**
    - `/tmp` capped at 1 GiB (`--size 1073741824`).
    - `$HOME` capped at 64 MiB (`--size 67108864`).
    - `/dev/shm` capped at 64 MiB (`--size 67108864`).
    - Writes exceeding capacity fail with `ENOSPC` (tested by `test_i2_sandboxed_mounts_and_home_tmpfs_enospc`).
  - **Terminal Injection Prevention (`--new-session`):** Isolates the process in a new session, preventing `TIOCSTI` ioctl terminal injection into the host shell.
  - **Namespace Unsharing (`--unshare-all`):** Unshares mount, IPC, PID, network, UTS, and cgroup namespaces. Network access is disabled.

- **Resource Limits (`setrlimit`):**
  - Every process gets 4 GiB of address space (`RLIMIT_AS`, configurable) and can write files of up to 64 MiB (`RLIMIT_FSIZE`). Both are checked from inside of the sandbox: 5 GiB can't be reserved, and a byte too much ends the program with `SIGXFSZ` (tested by `test_11e_limits_hold_inside_the_sandbox`).
  - Every process is ended after 60 seconds of computing (`RLIMIT_CPU`). That test takes a minute of CPU time, so it only runs with `cargo test --locked -- --ignored` (`test_11e_endless_computing_is_ended`).
  - A command doesn't start if a limit can't be set. Lower limits that the harness itself was started with stay as they are.

- **Verifier Multi-Summary Integrity & Baseline Derivation:**
  - Pristine baseline test suite captured before Turn 1 via `cargo test --offline --locked -- --list`.
  - Parses and aggregates across ALL libtest `test result:` summary lines.
  - Requires 0 failed, 0 ignored, 0 filtered out, and every test of the baseline among those that passed. The model may add tests (tested by `test_11e_every_repair_that_passes_all_tests_can_end`).
  - Rejects deleted tests, ignored tests, and early exits like `std::process::exit(0)` (tested by `test_11d_adversarial_exit_zero_before_reporting_fails_verification`).
  - A run with verification only ends as `Stop` if the tests pass. If the model says that it is done, they run again unless they have passed since the last tool call that could change a file. A failure counts as a repair attempt and goes back to the model (tested by `test_11e_done_while_tests_fail_is_sent_back` and `test_11e_code_broken_after_the_verification_is_noticed`).

- **Process Tree Management & Cancellation:**
  - `setpgid(0, 0)` isolates child into its own process group.
  - Timeouts and cancellations kill the entire process group with `SIGKILL` (tested by `test_t3_rewritten_timeout_kills_grandchild_process_group` and `test_stage_5_4_1_subprocess_tool_cancellation_kills_and_reaps`).
  - What a command leaves running in the background is killed when the command ends, and can't hold up the result (tested by `test_11e_what_a_command_leaves_behind_does_not_hold_it_up`).

- **Native Ollama Tool-Calling Protocol:**
  - Serializes `role: "tool"`, `tool_name: "<name>"`, and stringified `content`.
  - Correlates tool requests with results in exact sequence (tested by `test_11d_native_ollama_tool_payload_format` and `test_11d_multiple_tool_calls_and_results_in_one_turn`).
  - Connect timeout (5s) and request timeout (configurable, default 300s) prevent permanent hangs (tested by `test_11d_provider_timeout_with_slow_server`), also while the answer is being read (tested by `test_11e_failures_of_the_model_server_are_told_apart`).
  - A cancel or a timeout closes the connection (tested by `test_11e_a_cancel_hangs_up_on_the_model_server`).
  - Ollama silently drops the beginning of a conversation that is too long. So an answer that takes it beyond 90% of the configured context window is not acted on, and the run stops with `ContextNearLimit` (tested by `test_11e_the_context_limit_is_that_of_the_model`). What Ollama reports is compared with an estimate of its own: every digit counts as a token, and so do three bytes of anything else. Text that needs more tokens than that, such as some other scripts, may still get past it.

---

## 3. Controls Implemented but Not Independently Verified

- **Offline Lockfile Generation:**
  When `Cargo.lock` is absent or empty, `ScopedRunner::execute` first runs `cargo generate-lockfile --offline`. It goes through the same sandbox, limits, timeout and cancellation as every command, with `Cargo.lock` as the only writable file instead of `src/`. If that fails, its error is the result, and the command doesn't run (both tested by `test_11e_the_lock_file_is_made_under_the_same_rules`, except that nothing else is writable). Tested on zero-dependency fixtures, but complex workspace inheritance or multi-member crates have not been exhaustively exercised.

---

## 4. Known Limitations and Residual Risks

- **Unit Tests in `src/` Can Be Rewritten:**
  The model may write everything in `src/`, and with it the `#[cfg(test)]` modules. The verifier notices if such a test is missing, but not if it has been emptied. Keep the tests that a repair is measured by in `tests/`.
- **Code Can Lie to the Tests:**
  What the model writes runs in the same process as the test framework, and the verifier only sees the output and the exit code of that process. A fake summary from `println!` doesn't get through, because libtest captures it (tested by `test_f4_forged_summary_line_fails_verification`). But code that writes a complete fake run to `std::io::stdout()` and then exits with 0 passes the verification (tried by hand). So does code that only knows the answers which the tests expect. The verifier protects against mistakes and simple shortcuts, not against code that is written to deceive it. Read the diff before you use it.
- **`RLIMIT_RSS` Not Enforced by Linux Kernel:**
  POSIX virtual address space (`RLIMIT_AS`) is bounded, but resident set size (RSS) limits are ignored by the Linux kernel. A true resident memory ceiling requires cgroup v2 `memory.max`, which is not implemented in this prototype.
- **Limits Count per Process:**
  A command that starts several processes can use each limit several times, and the number of processes is not limited. Only the timeout ends all of them together.
- **Virtual Memory Ceiling Floor:**
  `cargo test` compiling zero-dependency fixtures requires at least 2 GiB virtual address space (1.5 GiB with `-C link-arg=-Wl,--threads=1`). At 1 GiB or below, the linker/rustc aborts with out-of-memory errors. Complex dependencies or procedural macros require higher limits.
- **Ollama Works On for a Moment After a Cancel:**
  The agent loop ends at once, and Ollama stops when it notices that the connection is closed. Measured with Ollama 0.40.26 on four CPU cores: within one second while it was generating, and after five seconds while it was reading a long prompt, because it finishes the current batch first. Other versions and other providers have not been measured.
- **Offline Compilation Restriction:**
  Network unsharing forbids network access. Crates with external dependencies not present in a pre-populated vendoring directory or local cache cannot compile.
- **Rust Has to Be Installed for the Whole System:**
  The sandbox hides the home folder, and with it a toolchain that rustup has put there. No command finds `cargo` then.
- **Workspace-Local Path Dependencies Only:**
  Path dependencies resolving outside `<workspace>` fail because external host filesystems are unmounted.

---

## 5. Assumptions About Linux, Bubblewrap, and the Host Kernel

- Assumes unprivileged user namespaces (`CLONE_NEWUSER`) or a setuid `bwrap` binary is available and functional on the host kernel.
- Assumes kernel filesystem permissions and mount flags (`MS_RDONLY`) are correctly enforced by the Linux kernel VFS layer.
- Assumes `/proc` and `/dev` virtual filesystems provided by Bubblewrap do not leak host kernel exploitable vulnerabilities.
- Assumes `libc::setpgid` and `libc::kill(-pgid, ...)` correctly signal all child processes that do not create new process groups or detach sessions.

---

## 6. Threats Not Addressed by the Current Prototype

- **Kernel Zero-Day Exploits:** Local privilege escalation via kernel vulnerabilities (e.g. Linux user namespace privilege escalation bugs) is out of scope.
- **Hardware Side-Channels:** Microarchitectural side-channel attacks (Spectre, Meltdown, cache-timing attacks) between the sandboxed process and the host CPU are not mitigated.
- **Host Filesystem Resource Starvation:** If the host filesystem runs out of disk space or inodes outside `/tmp`, the harness cannot compensate.
- **Compromised Host Toolchain:** If system binaries under `/usr` (`rustc`, `cargo`, dynamic linkers) are maliciously tampered with on the host, the sandbox inherits them.
