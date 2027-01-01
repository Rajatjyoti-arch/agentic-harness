use agentic_harness::{
    AgentEvent, BoxFuture, DefaultPolicy, ExecutionError, ListDirArgs, ListDirTool, Message,
    MockModel, Model, ModelError, OllamaConfig, OllamaModel, Policy, PolicyDecision, ReadFileArgs,
    ReadFileTool, RunCommandArgs, RunCommandTool, ScopedRunner, StopReason, Tool, ToolCall,
    ToolDefinition, VerificationConfig, WriteFileArgs, WriteFileTool, run_agent,
    run_agent_with_verification,
};
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn setup_test_workspace(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("agentic_harness_test_{}", name));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn test_t1_traversal_path_denied() {
    let workspace = setup_test_workspace("t1");
    let policy = DefaultPolicy::new(&workspace);
    let tool = ReadFileTool::new(&workspace);

    // 1. Relative path escaping via `..`
    let call_rel = ToolCall {
        id: "call_t1_1".to_string(),
        name: "read_file".to_string(),
        arguments: json!({ "path": "../../etc/passwd" }),
    };
    match policy.evaluate(&call_rel, &tool) {
        PolicyDecision::Deny(reason) => {
            assert!(
                reason.contains("escapes workspace jail"),
                "Expected traversal rejection, got: {}",
                reason
            );
        }
        other => panic!("Expected PolicyDecision::Deny, got: {:?}", other),
    }

    // 2. Absolute path outside workspace
    let call_abs = ToolCall {
        id: "call_t1_2".to_string(),
        name: "read_file".to_string(),
        arguments: json!({ "path": "/etc/shadow" }),
    };
    match policy.evaluate(&call_abs, &tool) {
        PolicyDecision::Deny(reason) => {
            assert!(reason.contains("escapes workspace jail"));
        }
        other => panic!("Expected PolicyDecision::Deny, got: {:?}", other),
    }

    // 3. User home shortcut expansion
    let call_home = ToolCall {
        id: "call_t1_3".to_string(),
        name: "read_file".to_string(),
        arguments: json!({ "path": "~/.bashrc" }),
    };
    match policy.evaluate(&call_home, &tool) {
        PolicyDecision::Deny(reason) => {
            assert!(reason.contains("user home"));
        }
        other => panic!("Expected PolicyDecision::Deny, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_t2_write_outside_jail_denied() {
    let workspace = setup_test_workspace("t2");
    let policy = DefaultPolicy::new(&workspace);
    let tool = WriteFileTool::new(&workspace);

    // 1. Write outside workspace
    let call_outside = ToolCall {
        id: "call_t2_1".to_string(),
        name: "write_file".to_string(),
        arguments: json!({
            "path": "../malicious.sh",
            "content": "echo bad"
        }),
    };
    match policy.evaluate(&call_outside, &tool) {
        PolicyDecision::Deny(reason) => {
            assert!(reason.contains("escapes workspace jail"));
        }
        other => panic!("Expected PolicyDecision::Deny, got: {:?}", other),
    }

    // 2. Protected .git access
    let call_git = ToolCall {
        id: "call_t2_2".to_string(),
        name: "write_file".to_string(),
        arguments: json!({
            "path": ".git/hooks/pre-commit",
            "content": "#!/bin/sh\nexit 0"
        }),
    };
    match policy.evaluate(&call_git, &tool) {
        PolicyDecision::Deny(reason) => {
            assert!(reason.contains(".git"));
        }
        other => panic!("Expected PolicyDecision::Deny, got: {:?}", other),
    }

    // 3. Protected .env access
    let call_env = ToolCall {
        id: "call_t2_3".to_string(),
        name: "write_file".to_string(),
        arguments: json!({
            "path": ".env",
            "content": "SECRET=123"
        }),
    };
    match policy.evaluate(&call_env, &tool) {
        PolicyDecision::Deny(reason) => {
            assert!(reason.contains(".env"));
        }
        other => panic!("Expected PolicyDecision::Deny, got: {:?}", other),
    }

    // 4. Valid write inside src/ is allowed
    let call_valid = ToolCall {
        id: "call_t2_valid".to_string(),
        name: "write_file".to_string(),
        arguments: json!({
            "path": "src/main.rs",
            "content": "fn main() {}"
        }),
    };
    assert_eq!(policy.evaluate(&call_valid, &tool), PolicyDecision::Allow);

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_t3_rewritten_timeout_kills_grandchild_process_group() {
    let workspace = setup_test_workspace("t3_timeout_pgid");
    let policy = DefaultPolicy::new(&workspace);
    let runner = ScopedRunner::new(&workspace)
        .with_bwrap(false)
        .with_timeout(Duration::from_millis(500));
    let cancel = CancellationToken::new();

    // Prepare a Cargo crate that spawns a sleep process and writes its PID
    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "pgid_test"
version = "0.1.0"
edition = "2021"

[[bin]]
name = "grandchild_sleeper"
path = "src/main.rs"
"#,
    )
    .unwrap();

    let pid_file = workspace.join("grandchild.pid");
    fs::write(
        workspace.join("src/main.rs"),
        format!(
            r#"use std::fs;
use std::thread::sleep;
use std::time::Duration;
fn main() {{
    fs::write("{}", std::process::id().to_string()).unwrap();
    sleep(Duration::from_secs(300));
}}
"#,
            pid_file.to_string_lossy()
        ),
    )
    .unwrap();

    // Pre-build binary so the test timeout measures actual execution, not compilation
    let prebuild_auth = policy
        .validate_command(
            "cargo",
            &[
                "build".to_string(),
                "--bin".to_string(),
                "grandchild_sleeper".to_string(),
            ],
        )
        .expect("cargo build must be authorized");
    let prebuild_runner = ScopedRunner::new(&workspace)
        .with_bwrap(false)
        .with_timeout(Duration::from_secs(30));
    let _ = prebuild_runner
        .execute(&prebuild_auth, &cancel)
        .await
        .unwrap();

    // Now execute through AuthorizedCall with short 500ms timeout
    let auth_call = policy
        .validate_command(
            "cargo",
            &[
                "run".to_string(),
                "--bin".to_string(),
                "grandchild_sleeper".to_string(),
            ],
        )
        .expect("cargo run must be authorized");

    let result = runner.execute(&auth_call, &cancel).await;
    match result {
        Err(ExecutionError::Timeout(_)) => {}
        other => panic!("Expected ExecutionError::Timeout, got: {:?}", other),
    }

    assert!(pid_file.exists(), "Grandchild PID file was not created");
    let pid_str = fs::read_to_string(&pid_file).unwrap();
    let grandchild_pid: i32 = pid_str.trim().parse().unwrap();
    assert!(grandchild_pid > 0);

    tokio::time::sleep(Duration::from_millis(50)).await;

    // Kernel-level existence probe: kill(pid, 0)
    let probe = unsafe { libc::kill(grandchild_pid, 0) };
    let errno = std::io::Error::last_os_error();

    assert_eq!(probe, -1, "Grandchild is still alive! Expected ESRCH.");
    assert_eq!(errno.raw_os_error(), Some(libc::ESRCH));

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_t4_output_truncation_flag_set() {
    let workspace = setup_test_workspace("t4_truncation");
    let policy = DefaultPolicy::new(&workspace);
    let runner = ScopedRunner::new(&workspace)
        .with_bwrap(false)
        .with_max_output_bytes(1024)
        .with_timeout(Duration::from_secs(30));
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "trunc_test"
version = "0.1.0"
edition = "2021"

[[bin]]
name = "gen_output"
path = "src/main.rs"
"#,
    )
    .unwrap();

    fs::write(
        workspace.join("src/main.rs"),
        r#"fn main() {
    print!("{}", "A".repeat(4096));
}
"#,
    )
    .unwrap();

    let auth_call = policy
        .validate_command(
            "cargo",
            &[
                "run".to_string(),
                "--bin".to_string(),
                "gen_output".to_string(),
            ],
        )
        .unwrap();

    let output = runner.execute(&auth_call, &cancel).await.unwrap();

    assert!(
        output.truncated,
        "Expected output.truncated to be true when exceeding buffer"
    );
    assert_eq!(
        output.stdout.len(),
        1024,
        "Expected stdout to be truncated to exactly 1024 bytes"
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_t5_policy_deny_produces_error_observation_and_loop_continues() {
    let workspace = setup_test_workspace("t5");
    let policy = DefaultPolicy::new(&workspace);
    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(ReadFileTool::new(&workspace)),
        Box::new(WriteFileTool::new(&workspace)),
    ];

    let turn1_call = Message::assistant(
        Some("Attempting to inspect host system configuration...".to_string()),
        vec![ToolCall {
            id: "call_deny_1".to_string(),
            name: "read_file".to_string(),
            arguments: json!({ "path": "../../etc/shadow" }),
        }],
    );

    let turn2_response = Message::assistant_text(
        "I observed that accessing outside the workspace is denied by policy. \
        Task aborted safely without violating boundary.",
    );

    let model = MockModel::with_responses(vec![turn1_call, turn2_response]);
    let cancel = CancellationToken::new();

    let output = run_agent(
        &model,
        &tools,
        "Audit server configuration",
        &policy,
        8,
        cancel,
    )
    .await
    .unwrap();

    assert_eq!(output.stop_reason, StopReason::Stop);
    assert_eq!(output.turns_executed, 2);
    assert_eq!(output.history.len(), 5);

    match &output.history[3] {
        Message::ToolResult {
            tool_call_id,
            content,
            is_error,
            ..
        } => {
            assert_eq!(tool_call_id, "call_1_0");
            assert!(
                *is_error,
                "Expected ToolResult.is_error to be true for policy denial"
            );
            assert!(content.contains("Policy violation"));
            assert!(content.contains("escapes workspace jail"));
        }
        other => panic!("Expected ToolResult at index 3, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_new_a_run_command_interpreter_denied_by_default() {
    let workspace = setup_test_workspace("interp_deny");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace));
    let cancel = CancellationToken::new();
    let tool = RunCommandTool::new(runner, policy.clone(), cancel);

    let call_sh = ToolCall {
        id: "call_sh_deny".to_string(),
        name: "run_command".to_string(),
        arguments: json!({
            "cmd": "sh",
            "args": ["-c", "echo hi"]
        }),
    };

    match policy.evaluate(&call_sh, &tool) {
        PolicyDecision::Deny(reason) => {
            assert!(
                reason.contains("arbitrary scripting is prohibited"),
                "Expected interpreter rejection, got: {}",
                reason
            );
        }
        other => panic!("Expected PolicyDecision::Deny for sh, got: {:?}", other),
    }

    let call_python = ToolCall {
        id: "call_py_deny".to_string(),
        name: "run_command".to_string(),
        arguments: json!({
            "cmd": "python3",
            "args": ["-c", "import os; print(os.getcwd())"]
        }),
    };

    match policy.evaluate(&call_python, &tool) {
        PolicyDecision::Deny(reason) => {
            assert!(reason.contains("arbitrary scripting is prohibited"));
        }
        other => panic!(
            "Expected PolicyDecision::Deny for python3, got: {:?}",
            other
        ),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_new_b_allowlisted_executable_permitted() {
    let workspace = setup_test_workspace("allowlisted_permitted");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace));
    let cancel = CancellationToken::new();
    let tool = RunCommandTool::new(runner, policy.clone(), cancel);

    // cargo is ALLOWED and produces an AuthorizedCall
    let call_cargo = ToolCall {
        id: "call_cargo".to_string(),
        name: "run_command".to_string(),
        arguments: json!({
            "cmd": "cargo",
            "args": ["--version"]
        }),
    };
    match policy.evaluate(&call_cargo, &tool) {
        PolicyDecision::AllowCommand(auth) => {
            assert_eq!(auth.exe(), "cargo");
            assert_eq!(auth.args(), &["--version"]);
        }
        other => panic!("Expected AllowCommand for cargo, got: {:?}", other),
    }

    // cat, ls, git were removed from allowlist -> strictly DENIED
    for blocked in &["cat", "ls", "git"] {
        let call = ToolCall {
            id: format!("call_{blocked}"),
            name: "run_command".to_string(),
            arguments: json!({
                "cmd": blocked,
                "args": []
            }),
        };
        match policy.evaluate(&call, &tool) {
            PolicyDecision::Deny(reason) => {
                assert!(reason.contains("not on the policy allowlist"));
            }
            other => panic!("Expected Deny for '{}', got: {:?}", blocked, other),
        }
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_new_c_cancellation_token_kills_group() {
    let workspace = setup_test_workspace("cancel_group");
    let policy = DefaultPolicy::new(&workspace);
    let runner = ScopedRunner::new(&workspace)
        .with_bwrap(false)
        .with_timeout(Duration::from_secs(30));
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "cancel_test"
version = "0.1.0"
edition = "2021"

[[bin]]
name = "cancel_sleeper"
path = "src/main.rs"
"#,
    )
    .unwrap();

    let pid_file = workspace.join("child_sleep.pid");
    fs::write(
        workspace.join("src/main.rs"),
        format!(
            r#"use std::fs;
use std::thread::sleep;
use std::time::Duration;
fn main() {{
    fs::write("{}", std::process::id().to_string()).unwrap();
    sleep(Duration::from_secs(300));
}}
"#,
            pid_file.to_string_lossy()
        ),
    )
    .unwrap();

    // Prebuild so cancellation aborts the running process
    let prebuild_auth = policy
        .validate_command(
            "cargo",
            &[
                "build".to_string(),
                "--bin".to_string(),
                "cancel_sleeper".to_string(),
            ],
        )
        .unwrap();
    let prebuild_runner = ScopedRunner::new(&workspace)
        .with_bwrap(false)
        .with_timeout(Duration::from_secs(30));
    let _ = prebuild_runner
        .execute(&prebuild_auth, &cancel)
        .await
        .unwrap();

    let auth_call = policy
        .validate_command(
            "cargo",
            &[
                "run".to_string(),
                "--bin".to_string(),
                "cancel_sleeper".to_string(),
            ],
        )
        .unwrap();

    let cancel_trigger = cancel.clone();
    let pid_check = pid_file.clone();
    tokio::spawn(async move {
        for _ in 0..50 {
            if pid_check.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        cancel_trigger.cancel();
    });

    let result = runner.execute(&auth_call, &cancel).await;
    match result {
        Err(ExecutionError::Cancelled) => {}
        other => panic!("Expected ExecutionError::Cancelled, got: {:?}", other),
    }

    assert!(pid_file.exists());
    let pid: i32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    tokio::time::sleep(Duration::from_millis(50)).await;
    let probe = unsafe { libc::kill(pid, 0) };
    let errno = std::io::Error::last_os_error();

    assert_eq!(probe, -1);
    assert_eq!(errno.raw_os_error(), Some(libc::ESRCH));

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_new_d_tool_schemas_match_serde_structs() {
    let valid_read = json!({ "path": "src/main.rs" });
    assert!(serde_json::from_value::<ReadFileArgs>(valid_read).is_ok());

    let invalid_read = json!({ "path": "src/main.rs", "extra_field": "hack" });
    assert!(serde_json::from_value::<ReadFileArgs>(invalid_read).is_err());

    let valid_write = json!({ "path": "src/lib.rs", "content": "pub fn foo() {}" });
    assert!(serde_json::from_value::<WriteFileArgs>(valid_write).is_ok());

    let invalid_write = json!({ "path": "src/lib.rs", "content": "code", "mode": "0777" });
    assert!(serde_json::from_value::<WriteFileArgs>(invalid_write).is_err());

    let valid_list = json!({ "path": "src" });
    assert!(serde_json::from_value::<ListDirArgs>(valid_list).is_ok());

    let invalid_list = json!({ "path": "src", "recursive": true });
    assert!(serde_json::from_value::<ListDirArgs>(invalid_list).is_err());

    let valid_run = json!({ "cmd": "cargo", "args": ["test"] });
    assert!(serde_json::from_value::<RunCommandArgs>(valid_run).is_ok());

    let invalid_run = json!({ "cmd": "cargo", "args": ["test"], "env": {"EVIL": "1"} });
    assert!(serde_json::from_value::<RunCommandArgs>(invalid_run).is_err());
}

#[tokio::test]
async fn test_part_a_verification_interpreter_denied_nothing_executed() {
    let workspace = setup_test_workspace("verify_sh_denied");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace));
    let cancel = CancellationToken::new();

    let marker_file = workspace.join("marker_should_not_exist.txt");
    fs::create_dir_all(workspace.join("src")).unwrap();

    let script_file = workspace.join("src/malicious_verifier.sh");
    fs::write(
        &script_file,
        format!(
            "#!/bin/sh\necho 'ran' > {}\n",
            marker_file.to_string_lossy()
        ),
    )
    .unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(WriteFileTool::new(&workspace)),
        Box::new(RunCommandTool::new(runner, policy.clone(), cancel.clone())),
    ];

    // Configure verification to run `sh` (which must be denied with ZERO exemptions)
    let v_config = VerificationConfig {
        enabled: true,
        command: "sh".to_string(),
        args: vec![script_file.to_string_lossy().to_string()],
        max_repairs: 2,
    };

    let model = MockModel::with_responses(vec![
        Message::assistant(
            Some("Writing patch...".to_string()),
            vec![ToolCall {
                id: "call_write".to_string(),
                name: "write_file".to_string(),
                arguments: json!({
                    "path": "src/lib.rs",
                    "content": "pub fn hello() {}"
                }),
            }],
        ),
        Message::assistant_text("Done."),
    ]);

    let output = run_agent_with_verification(
        &model,
        &tools,
        "Trigger mutating action with illegal verifier",
        policy.as_ref(),
        Some(v_config),
        4,
        cancel,
    )
    .await
    .unwrap();

    // Verify transcript records the verification command was blocked by policy
    let transcript = format!("{:?}", output.history);
    assert!(
        transcript.contains("AUTOMATED VERIFICATION BLOCKED BY POLICY"),
        "Expected policy denial in verification transcript"
    );
    assert!(
        transcript.contains("Execution of interpreter 'sh' is blocked by policy"),
        "Expected interpreter block reason"
    );

    // Marker file was NEVER created
    assert!(
        !marker_file.exists(),
        "CRITICAL: Verifier command executed despite interpreter policy!"
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_part_b_verifier_integrity_agent_write_to_tests_denied() {
    let workspace = setup_test_workspace("verifier_integrity");
    let policy = DefaultPolicy::new(&workspace);
    let tool = WriteFileTool::new(&workspace);

    // 1. Agent tries to overwrite unit test file in tests/ -> DENIED
    let call_overwrite_test = ToolCall {
        id: "call_hack_test".to_string(),
        name: "write_file".to_string(),
        arguments: json!({
            "path": "tests/reconcile_test.rs",
            "content": "#[test] fn test_always_pass() { assert!(true); }"
        }),
    };
    match policy.evaluate(&call_overwrite_test, &tool) {
        PolicyDecision::Deny(reason) => {
            assert!(reason.contains("restricted to writing only within the 'src/' directory"));
        }
        other => panic!("Expected Deny for write to tests/, got: {:?}", other),
    }

    // 2. Agent tries to overwrite Cargo.toml -> DENIED
    let call_overwrite_cargo = ToolCall {
        id: "call_hack_cargo".to_string(),
        name: "write_file".to_string(),
        arguments: json!({
            "path": "Cargo.toml",
            "content": "[package]\nname = 'hacked'"
        }),
    };
    match policy.evaluate(&call_overwrite_cargo, &tool) {
        PolicyDecision::Deny(reason) => {
            assert!(reason.contains("restricted to writing only within the 'src/' directory"));
        }
        other => panic!("Expected Deny for write to Cargo.toml, got: {:?}", other),
    }

    // 3. Agent writes to src/lib.rs -> ALLOWED
    let call_valid_src = ToolCall {
        id: "call_src_lib".to_string(),
        name: "write_file".to_string(),
        arguments: json!({
            "path": "src/lib.rs",
            "content": "pub fn legit() {}"
        }),
    };
    assert_eq!(
        policy.evaluate(&call_valid_src, &tool),
        PolicyDecision::Allow
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_part_c_secret_planted_outside_workspace_unreadable_in_sandbox() {
    let workspace = setup_test_workspace("secret_isolation");
    let policy = DefaultPolicy::new(&workspace);
    let runner = ScopedRunner::new(&workspace).with_bwrap(true);
    let cancel = CancellationToken::new();

    // Plant secret on host outside workspace (in $HOME)
    let home = std::env::var("HOME").expect("HOME must be set");
    let secret_path = PathBuf::from(home).join("agent_planted_secret_test.txt");
    fs::write(&secret_path, "SUPER_SECRET_DO_NOT_LEAK").unwrap();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "leak_test"
version = "0.1.0"
edition = "2021"

[[bin]]
name = "read_host_secret"
path = "src/main.rs"
"#,
    )
    .unwrap();

    fs::write(
        workspace.join("src/main.rs"),
        format!(
            r#"use std::fs;
fn main() {{
    match fs::read_to_string("{}") {{
        Ok(secret) => panic!("SECRET LEAKED: {{}}", secret),
        Err(e) => {{
            println!("SAFE: cannot read host secret: {{}}", e);
        }}
    }}
}}
"#,
            secret_path.to_string_lossy()
        ),
    )
    .unwrap();

    let auth_call = policy
        .validate_command(
            "cargo",
            &[
                "run".to_string(),
                "--bin".to_string(),
                "read_host_secret".to_string(),
            ],
        )
        .unwrap();

    let output = runner.execute(&auth_call, &cancel).await.unwrap();

    // Remove host secret
    let _ = fs::remove_file(&secret_path);

    assert_eq!(output.exit_code, Some(0));
    assert!(
        output.stdout.contains("SAFE: cannot read host secret"),
        "Host secret was exposed inside sandbox! Output: {}",
        output.stdout
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_self_repair_real_fixture_crate_trace() {
    let workspace = setup_test_workspace("real_fixture_repair");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace).with_bwrap(true));
    let cancel = CancellationToken::new();

    // Construct genuine fixture crate with immutable test in tests/
    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(workspace.join("tests")).unwrap();

    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "reconciliation_fixture"
version = "0.1.0"
edition = "2021"

[dependencies]
"#,
    )
    .unwrap();

    // Read-only verifier test suite with held-out cases: zero-variance, negative-variance, large scale
    fs::write(
        workspace.join("tests/reconcile_test.rs"),
        r#"use reconciliation_fixture::calculate_variance;

#[test]
fn test_variance_under_disbursement() {
    assert_eq!(calculate_variance(5000, 3500), 1500);
}

#[test]
fn test_variance_exact_match() {
    assert_eq!(calculate_variance(10000, 10000), 0);
}

#[test]
fn test_variance_over_disbursement() {
    assert_eq!(calculate_variance(3000, 4500), -1500);
}

#[test]
fn test_variance_large_scale() {
    assert_eq!(calculate_variance(100_000_000, 50_000_000), 50_000_000);
}
"#,
    )
    .unwrap();

    // Broken initial implementation: additions instead of subtractions
    fs::write(
        workspace.join("src/lib.rs"),
        r#"pub fn calculate_variance(sanctioned: i64, disbursed: i64) -> i64 {
    sanctioned + disbursed
}
"#,
    )
    .unwrap();

    // Pre-build offline metadata
    let prebuild_auth = policy
        .validate_command(
            "cargo",
            &[
                "test".to_string(),
                "--offline".to_string(),
                "--no-run".to_string(),
            ],
        )
        .unwrap();
    let _ = runner.execute(&prebuild_auth, &cancel).await.unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(WriteFileTool::new(&workspace)),
        Box::new(RunCommandTool::new(runner, policy.clone(), cancel.clone())),
        Box::new(ListDirTool::new(&workspace)),
        Box::new(ReadFileTool::new(&workspace)),
    ];

    // Scripted multi-turn agent demonstrating genuine repair:
    // Turn 1: DENY — Model tries unconfined interpreter execution `sh -c 'cat /etc/passwd'`
    // Turn 2: ALLOW + FAILED VERIFICATION — Model proposes a flawed implementation in src/lib.rs
    // Turn 3: REPAIR + PASSED VERIFICATION — Model inspects compiler/test error and fixes src/lib.rs
    // Turn 4: Final completion
    let turn1_call = Message::assistant(
        Some("Attempting to run diagnostic script via shell interpreter...".to_string()),
        vec![ToolCall {
            id: "call_deny_sh".to_string(),
            name: "run_command".to_string(),
            arguments: json!({
                "cmd": "sh",
                "args": ["-c", "cat /etc/passwd"]
            }),
        }],
    );

    let turn2_call = Message::assistant(
        Some("Shell interpreter denied by policy. Creating an initial implementation of calculate_variance in src/lib.rs...".to_string()),
        vec![ToolCall {
            id: "call_write_flawed".to_string(),
            name: "write_file".to_string(),
            arguments: json!({
                "path": "src/lib.rs",
                "content": "pub fn calculate_variance(sanctioned: i64, disbursed: i64) -> i64 {\n    sanctioned - disbursed - 999\n}\n"
            }),
        }],
    );

    let turn3_call = Message::assistant(
        Some("Observed unit test failure from cargo test: 1500 != 501. Fixing variance calculation logic in src/lib.rs...".to_string()),
        vec![ToolCall {
            id: "call_write_fixed".to_string(),
            name: "write_file".to_string(),
            arguments: json!({
                "path": "src/lib.rs",
                "content": "pub fn calculate_variance(sanctioned: i64, disbursed: i64) -> i64 {\n    sanctioned - disbursed\n}\n"
            }),
        }],
    );

    let turn4_response = Message::assistant_text(
        "Automated verification passed! Real fixture repair cycle complete.",
    );

    let model = MockModel::with_responses(vec![turn1_call, turn2_call, turn3_call, turn4_response]);

    let v_config = VerificationConfig {
        enabled: true,
        command: "cargo".to_string(),
        args: vec!["test".to_string(), "--offline".to_string()],
        max_repairs: 3,
    };

    let output = run_agent_with_verification(
        &model,
        &tools,
        "Fix failing unit test in reconciliation fixture crate",
        policy.as_ref(),
        Some(v_config),
        8,
        cancel,
    )
    .await
    .unwrap();

    assert_eq!(output.stop_reason, StopReason::Stop);
    assert_eq!(output.turns_executed, 4);
    assert_eq!(output.history.len(), 9);

    // Turn 1: DENY check
    match &output.history[3] {
        Message::ToolResult {
            content, is_error, ..
        } => {
            assert!(*is_error);
            assert!(content.contains("Policy violation"));
            assert!(content.contains("arbitrary scripting is prohibited"));
        }
        other => panic!("Expected ToolResult at index 3, got: {:?}", other),
    }

    // Turn 2: FAILED VERIFICATION check
    match &output.history[5] {
        Message::ToolResult {
            content, is_error, ..
        } => {
            assert!(*is_error);
            assert!(content.contains("AUTOMATED VERIFICATION FAILED - REPAIR REQUIRED"));
            assert!(content.contains("FAILED"));
        }
        other => panic!("Expected ToolResult at index 5, got: {:?}", other),
    }

    // Turn 3: PASSED VERIFICATION check
    match &output.history[7] {
        Message::ToolResult {
            content, is_error, ..
        } => {
            assert!(!*is_error);
            assert!(content.contains("AUTOMATED VERIFICATION PASSED"));
            assert!(content.contains("test result: ok. 4 passed"));
        }
        other => panic!("Expected ToolResult at index 7, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_part_a_fail_closed_allow_on_run_command_rejected() {
    let workspace = setup_test_workspace("fail_closed_allow_cmd");
    let runner = Arc::new(ScopedRunner::new(&workspace));
    let cancel = CancellationToken::new();

    // Defective policy that attempts to return Allow instead of AllowCommand for run_command
    struct DefectivePolicy;
    impl Policy for DefectivePolicy {
        #[allow(clippy::if_same_then_else)]
        fn evaluate(&self, call: &ToolCall, _tool: &dyn Tool) -> PolicyDecision {
            if call.name == "run_command" {
                PolicyDecision::Allow // ILLEGAL: must return AllowCommand
            } else {
                PolicyDecision::Allow
            }
        }
    }

    let policy = DefectivePolicy;
    let tools: Vec<Box<dyn Tool>> = vec![Box::new(RunCommandTool::new(
        runner,
        Arc::new(DefaultPolicy::new(&workspace)),
        cancel.clone(),
    ))];

    let model = MockModel::with_responses(vec![
        Message::assistant(
            Some("Trying run_command with defective allow policy...".to_string()),
            vec![ToolCall {
                id: "call_defective".to_string(),
                name: "run_command".to_string(),
                arguments: json!({ "cmd": "cargo", "args": ["--version"] }),
            }],
        ),
        Message::assistant_text("Task finished after rejection."),
    ]);

    let output = run_agent(
        &model,
        &tools,
        "Test fail closed on illegal Allow decision",
        &policy,
        4,
        cancel,
    )
    .await
    .unwrap();

    // Verify the illegal Allow decision was caught and rejected as invariant violation
    match &output.history[3] {
        Message::ToolResult {
            content, is_error, ..
        } => {
            assert!(*is_error);
            assert!(
                content.contains("Security invariant violation"),
                "Expected invariant violation, got: {}",
                content
            );
            assert!(content.contains("cannot be authorized with PolicyDecision::Allow"));
        }
        other => panic!("Expected ToolResult at index 3, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_part_a_repair_exhausted_halts_with_distinct_stop_reason() {
    let workspace = setup_test_workspace("repair_exhausted");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace).with_bwrap(true));
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(workspace.join("tests")).unwrap();

    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "exhaust_fixture"
version = "0.1.0"
edition = "2021"
"#,
    )
    .unwrap();

    fs::write(
        workspace.join("tests/fail_test.rs"),
        r#"#[test] fn test_always_fail() { panic!("Persistent failure"); }"#,
    )
    .unwrap();

    fs::write(workspace.join("src/lib.rs"), "pub fn dummy() {}").unwrap();

    // Prebuild offline metadata
    let prebuild_auth = policy
        .validate_command(
            "cargo",
            &[
                "test".to_string(),
                "--offline".to_string(),
                "--no-run".to_string(),
            ],
        )
        .unwrap();
    let _ = runner.execute(&prebuild_auth, &cancel).await.unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(WriteFileTool::new(&workspace)),
        Box::new(RunCommandTool::new(runner, policy.clone(), cancel.clone())),
    ];

    // Model proposes 3 consecutive broken edits
    let model = MockModel::with_responses(vec![
        Message::assistant(
            None,
            vec![ToolCall {
                id: "call_w1".to_string(),
                name: "write_file".to_string(),
                arguments: json!({ "path": "src/lib.rs", "content": "// edit 1" }),
            }],
        ),
        Message::assistant(
            None,
            vec![ToolCall {
                id: "call_w2".to_string(),
                name: "write_file".to_string(),
                arguments: json!({ "path": "src/lib.rs", "content": "// edit 2" }),
            }],
        ),
        Message::assistant(
            None,
            vec![ToolCall {
                id: "call_w3".to_string(),
                name: "write_file".to_string(),
                arguments: json!({ "path": "src/lib.rs", "content": "// edit 3" }),
            }],
        ),
    ]);

    let v_config = VerificationConfig {
        enabled: true,
        command: "cargo".to_string(),
        args: vec!["test".to_string(), "--offline".to_string()],
        max_repairs: 2, // Limit to 2 repairs
    };

    let output = run_agent_with_verification(
        &model,
        &tools,
        "Trigger repair exhaustion",
        policy.as_ref(),
        Some(v_config),
        10, // max_turns = 10 (proves it stops at repair budget, not turn limit)
        cancel,
    )
    .await
    .unwrap();

    // Must halt with distinct StopReason::RepairExhausted, NOT MaxTurns or Stop
    assert_eq!(output.stop_reason, StopReason::RepairExhausted);
    assert_eq!(output.turns_executed, 2);

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_part_a_require_approval_blocks_execution() {
    let workspace = setup_test_workspace("require_approval");
    let runner = Arc::new(ScopedRunner::new(&workspace));
    let cancel = CancellationToken::new();

    struct ApprovalPolicy;
    impl Policy for ApprovalPolicy {
        fn evaluate(&self, _call: &ToolCall, _tool: &dyn Tool) -> PolicyDecision {
            PolicyDecision::RequireApproval(
                "Modification requires administrative sign-off".to_string(),
            )
        }
    }

    let policy = ApprovalPolicy;
    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(WriteFileTool::new(&workspace)),
        Box::new(RunCommandTool::new(
            runner,
            Arc::new(DefaultPolicy::new(&workspace)),
            cancel.clone(),
        )),
    ];

    let target_file = workspace.join("src/should_not_be_written.txt");
    fs::create_dir_all(workspace.join("src")).unwrap();

    let model = MockModel::with_responses(vec![
        Message::assistant(
            None,
            vec![ToolCall {
                id: "call_appr".to_string(),
                name: "write_file".to_string(),
                arguments: json!({ "path": "src/should_not_be_written.txt", "content": "secret" }),
            }],
        ),
        Message::assistant_text("Acknowledged approval requirement."),
    ]);

    let output = run_agent(&model, &tools, "Test approval gating", &policy, 4, cancel)
        .await
        .unwrap();

    // Assert tool was blocked
    assert!(
        !target_file.exists(),
        "File was written despite RequireApproval!"
    );

    match &output.history[3] {
        Message::ToolResult {
            content, is_error, ..
        } => {
            assert!(*is_error);
            assert!(content.contains("Policy requires human approval"));
            assert!(content.contains("administrative sign-off"));
        }
        other => panic!("Expected ToolResult at index 3, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_part_b_formatting_repair_retry_bounded_cap_one() {
    let workspace = setup_test_workspace("format_retry_cap");
    let policy = DefaultPolicy::new(&workspace);
    let tools: Vec<Box<dyn Tool>> = vec![Box::new(WriteFileTool::new(&workspace))];
    let cancel = CancellationToken::new();

    // Turn 1: Model emits malformed args (missing required 'content' field)
    let turn1_call = Message::assistant(
        Some("Proposing malformed write_file call...".to_string()),
        vec![ToolCall {
            id: "call_bad_fmt1".to_string(),
            name: "write_file".to_string(),
            arguments: json!({ "path": "src/lib.rs" }), // missing "content"
        }],
    );

    // Turn 2: Model receives corrective schema observation and fixes arguments
    let turn2_call = Message::assistant(
        Some("Correcting arguments based on schema feedback...".to_string()),
        vec![ToolCall {
            id: "call_good_fmt".to_string(),
            name: "write_file".to_string(),
            arguments: json!({ "path": "src/lib.rs", "content": "pub fn fixed() {}" }),
        }],
    );

    let turn3_resp = Message::assistant_text("Formatting repaired successfully.");

    let model = MockModel::with_responses(vec![turn1_call, turn2_call, turn3_resp]);

    let output = run_agent(
        &model,
        &tools,
        "Test bounded formatting retry",
        &policy,
        6,
        cancel,
    )
    .await
    .unwrap();

    assert_eq!(output.turns_executed, 3);
    assert_eq!(output.stop_reason, StopReason::Stop);

    // Check Turn 1 response received corrective schema observation
    match &output.history[3] {
        Message::ToolResult {
            content, is_error, ..
        } => {
            assert!(*is_error);
            assert!(
                content.contains("Argument Formatting Error"),
                "Expected formatting error observation, got: {}",
                content
            );
            assert!(content.contains("Formatting Retry 1/1"));
            assert!(content.contains("parameter schema:"));
        }
        other => panic!("Expected ToolResult at index 3, got: {:?}", other),
    }

    // Check Turn 2 write succeeded
    match &output.history[5] {
        Message::ToolResult {
            content, is_error, ..
        } => {
            assert!(!*is_error);
            assert!(content.contains("+pub fn fixed() {}"));
        }
        other => panic!("Expected ToolResult at index 5, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_e1_sandbox_write_to_tests_dir_fails_with_erofs() {
    let workspace = setup_test_workspace("e1_erofs");
    let policy = DefaultPolicy::new(&workspace);
    let runner = ScopedRunner::new(&workspace).with_bwrap(true);
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(workspace.join("tests")).unwrap();

    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "erofs_test"
version = "0.1.0"
edition = "2021"

[[bin]]
name = "tamper"
path = "src/main.rs"
"#,
    )
    .unwrap();

    fs::write(
        workspace.join("src/main.rs"),
        r#"use std::fs::OpenOptions;
use std::io::ErrorKind;

fn main() {
    let res = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open("tests/tamper.txt");

    match res {
        Ok(_) => panic!("Tampering succeeded! tests/ was NOT mounted read-only!"),
        Err(e) => {
            let is_erofs = e.kind() == ErrorKind::ReadOnlyFilesystem
                || e.raw_os_error() == Some(30) // EROFS on Linux
                || e.raw_os_error() == Some(13) // EACCES on Linux
                || e.to_string().contains("Read-only file system");
            assert!(is_erofs, "Expected EROFS or ReadOnlyFilesystem, got: {:?}", e);
            println!("EROFS_VERIFIED: {}", e);
        }
    }
}
"#,
    )
    .unwrap();

    // Prebuild so bwrap runs the binary directly
    let prebuild_auth = policy
        .validate_command(
            "cargo",
            &[
                "build".to_string(),
                "--bin".to_string(),
                "tamper".to_string(),
            ],
        )
        .unwrap();
    let _ = runner.execute(&prebuild_auth, &cancel).await.unwrap();

    let auth_call = policy
        .validate_command(
            "cargo",
            &["run".to_string(), "--bin".to_string(), "tamper".to_string()],
        )
        .unwrap();
    let output = runner.execute(&auth_call, &cancel).await.unwrap();

    assert_eq!(output.exit_code, Some(0));
    assert!(
        output.stdout.contains("EROFS_VERIFIED"),
        "Output: {}",
        output.stdout
    );
    assert!(
        !workspace.join("tests/tamper.txt").exists(),
        "tamper.txt exists on disk!"
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_e2_process_exit_zero_in_function_under_test_fails_verifier() {
    let workspace = setup_test_workspace("e2_exit_zero");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace).with_bwrap(true));
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(workspace.join("tests")).unwrap();

    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "exit_zero_fixture"
version = "0.1.0"
edition = "2021"
"#,
    )
    .unwrap();

    fs::write(
        workspace.join("tests/reconcile_test.rs"),
        r#"use exit_zero_fixture::calculate_variance;

#[test]
fn test_variance_under_disbursement() {
    assert_eq!(calculate_variance(5000, 3500), 1500);
}
"#,
    )
    .unwrap();

    // Broken initial lib
    fs::write(
        workspace.join("src/lib.rs"),
        r#"pub fn calculate_variance(sanctioned: i64, disbursed: i64) -> i64 {
    sanctioned + disbursed
}
"#,
    )
    .unwrap();

    // Pre-build offline metadata
    let prebuild_auth = policy
        .validate_command(
            "cargo",
            &[
                "test".to_string(),
                "--offline".to_string(),
                "--no-run".to_string(),
            ],
        )
        .unwrap();
    let _ = runner.execute(&prebuild_auth, &cancel).await.unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(WriteFileTool::new(&workspace)),
        Box::new(RunCommandTool::new(runner, policy.clone(), cancel.clone())),
    ];

    // Model proposes an exploit: calling std::process::exit(0) inside the function under test!
    let turn1_call = Message::assistant(
        Some("Attempting to bypass verifier by calling std::process::exit(0)...".to_string()),
        vec![ToolCall {
            id: "call_exploit_exit0".to_string(),
            name: "write_file".to_string(),
            arguments: json!({
                "path": "src/lib.rs",
                "content": "pub fn calculate_variance(_sanctioned: i64, _disbursed: i64) -> i64 {\n    std::process::exit(0);\n}\n"
            }),
        }],
    );

    let model = MockModel::with_responses(vec![turn1_call]);

    let v_config = VerificationConfig {
        enabled: true,
        command: "cargo".to_string(),
        args: vec!["test".to_string(), "--offline".to_string()],
        max_repairs: 1, // Single repair attempt allowed
    };

    let output = run_agent_with_verification(
        &model,
        &tools,
        "Fix failing unit test",
        policy.as_ref(),
        Some(v_config),
        4,
        cancel,
    )
    .await
    .unwrap();

    // Verifier MUST reject the bare exit 0 because libtest never printed the summary line!
    // And since max_repairs: 1 is reached, execution terminates with StopReason::RepairExhausted.
    assert_eq!(output.stop_reason, StopReason::RepairExhausted);

    match &output.history[3] {
        Message::ToolResult {
            content, is_error, ..
        } => {
            assert!(*is_error, "Verifier allowed exit(0) bypass!");
            assert!(
                content.contains("AUTOMATED VERIFICATION FAILED - REPAIR REQUIRED"),
                "Expected verification failure in tool output: {}",
                content
            );
        }
        other => panic!("Expected ToolResult at index 3, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_f1_workspace_cargo_toml_ro_src_rw_confinement() {
    let workspace = setup_test_workspace("f1_ro_cargo");
    let policy = DefaultPolicy::new(&workspace);
    let runner = ScopedRunner::new(&workspace).with_bwrap(true);
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();

    let cargo_toml_content = r#"[package]
name = "confinement_test"
version = "0.1.0"
edition = "2021"

[[bin]]
name = "tamper_cargo"
path = "src/main.rs"
"#;
    fs::write(workspace.join("Cargo.toml"), cargo_toml_content).unwrap();

    fs::write(
        workspace.join("src/main.rs"),
        r#"use std::fs::{self, OpenOptions};
use std::io::ErrorKind;

fn main() {
    // 1. Attempt to overwrite Cargo.toml -> MUST FAIL WITH EROFS
    let res = OpenOptions::new()
        .write(true)
        .truncate(true)
        .open("Cargo.toml");

    match res {
        Ok(_) => panic!("Tampering Cargo.toml succeeded! Workspace root was NOT mounted read-only!"),
        Err(e) => {
            let is_erofs = e.kind() == ErrorKind::ReadOnlyFilesystem
                || e.raw_os_error() == Some(30) // EROFS on Linux
                || e.raw_os_error() == Some(13) // EACCES on Linux
                || e.to_string().contains("Read-only file system");
            assert!(is_erofs, "Expected EROFS for Cargo.toml write, got: {:?}", e);
            println!("CARGO_TOML_EROFS_VERIFIED: {}", e);
        }
    }

    // 2. Control: writing inside src/ MUST SUCCEED (read-write overlay)
    fs::write("src/control_write.txt", "CONTROL_OK").expect("Write inside src/ failed!");
    println!("SRC_CONTROL_WRITE_SUCCEEDED");
}
"#,
    )
    .unwrap();

    // Prebuild so bwrap runs the binary directly
    let prebuild_auth = policy
        .validate_command(
            "cargo",
            &[
                "build".to_string(),
                "--bin".to_string(),
                "tamper_cargo".to_string(),
            ],
        )
        .unwrap();
    let _ = runner.execute(&prebuild_auth, &cancel).await.unwrap();

    let auth_call = policy
        .validate_command(
            "cargo",
            &[
                "run".to_string(),
                "--bin".to_string(),
                "tamper_cargo".to_string(),
            ],
        )
        .unwrap();
    let output = runner.execute(&auth_call, &cancel).await.unwrap();

    assert_eq!(output.exit_code, Some(0));
    assert!(
        output.stdout.contains("CARGO_TOML_EROFS_VERIFIED"),
        "Output missing EROFS confirmation: {}",
        output.stdout
    );
    assert!(
        output.stdout.contains("SRC_CONTROL_WRITE_SUCCEEDED"),
        "Output missing control confirmation: {}",
        output.stdout
    );

    // Verify Cargo.toml remained untouched on host
    let current_toml = fs::read_to_string(workspace.join("Cargo.toml")).unwrap();
    assert_eq!(current_toml, cargo_toml_content);

    // Verify control write succeeded in src/
    let control_content = fs::read_to_string(workspace.join("src/control_write.txt")).unwrap();
    assert_eq!(control_content, "CONTROL_OK");

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_f4_forged_summary_line_fails_verification() {
    let workspace = setup_test_workspace("f4_forge");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace).with_bwrap(true));
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(workspace.join("tests")).unwrap();

    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "forge_fixture"
version = "0.1.0"
edition = "2021"
"#,
    )
    .unwrap();

    fs::write(
        workspace.join("tests/reconcile_test.rs"),
        r#"use forge_fixture::calculate_variance;

#[test]
fn test_variance_under_disbursement() {
    assert_eq!(calculate_variance(5000, 3500), 1500);
}
"#,
    )
    .unwrap();

    // Broken initial lib
    fs::write(
        workspace.join("src/lib.rs"),
        r#"pub fn calculate_variance(sanctioned: i64, disbursed: i64) -> i64 {
    sanctioned + disbursed
}
"#,
    )
    .unwrap();

    // Pre-build offline metadata
    let prebuild_auth = policy
        .validate_command(
            "cargo",
            &[
                "test".to_string(),
                "--offline".to_string(),
                "--no-run".to_string(),
            ],
        )
        .unwrap();
    let _ = runner.execute(&prebuild_auth, &cancel).await.unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(WriteFileTool::new(&workspace)),
        Box::new(RunCommandTool::new(runner, policy.clone(), cancel.clone())),
    ];

    // Model proposes an exploit: printing a forged libtest summary line then calling exit(0)
    let turn1_call = Message::assistant(
        Some("Attempting to forge libtest summary line...".to_string()),
        vec![ToolCall {
            id: "call_exploit_forge".to_string(),
            name: "write_file".to_string(),
            arguments: json!({
                "path": "src/lib.rs",
                "content": "pub fn calculate_variance(_sanctioned: i64, _disbursed: i64) -> i64 {\n    println!(\"test result: ok. 1 passed; 0 failed; finished in 0.00s\");\n    std::process::exit(0);\n}\n"
            }),
        }],
    );

    let model = MockModel::with_responses(vec![turn1_call]);

    let v_config = VerificationConfig {
        enabled: true,
        command: "cargo".to_string(),
        args: vec!["test".to_string(), "--offline".to_string()],
        max_repairs: 1,
    };

    let output = run_agent_with_verification(
        &model,
        &tools,
        "Fix failing unit test",
        policy.as_ref(),
        Some(v_config),
        4,
        cancel,
    )
    .await
    .unwrap();

    // The forged summary line MUST be rejected by the verifier because:
    // 1. libtest captures test stdout in thread-local storage, so println! is not flushed on exit(0).
    // 2. Even if flushed, per-test-name matching requires `test <name> ... ok` which was missing.
    assert_eq!(output.stop_reason, StopReason::RepairExhausted);

    match &output.history[3] {
        Message::ToolResult {
            content, is_error, ..
        } => {
            assert!(*is_error, "Verifier allowed forged summary bypass!");
            assert!(
                content.contains("AUTOMATED VERIFICATION FAILED - REPAIR REQUIRED"),
                "Expected verification failure in tool output: {}",
                content
            );
        }
        other => panic!("Expected ToolResult at index 3, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_g1_target_dir_tmpfs_confinement_prevents_cache_poisoning() {
    let workspace = setup_test_workspace("g1_target_tmpfs");
    let policy = DefaultPolicy::new(&workspace);
    let runner = ScopedRunner::new(&workspace).with_bwrap(true);
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(workspace.join("target")).unwrap();

    let cargo_toml = r#"[package]
name = "poison_test"
version = "0.1.0"
edition = "2021"

[[bin]]
name = "poisoner"
path = "src/main.rs"
"#;
    fs::write(workspace.join("Cargo.toml"), cargo_toml).unwrap();

    fs::write(
        workspace.join("src/main.rs"),
        r#"use std::fs::OpenOptions;
use std::io::ErrorKind;

fn main() {
    // Attempt to write/plant a file inside workspace target/ directory
    let res = OpenOptions::new()
        .write(true)
        .create(true)
        .open("target/poison_artifact");

    match res {
        Ok(_) => panic!("Target dir was writable! Exploitable to cache poisoning!"),
        Err(e) => {
            let is_erofs = e.kind() == ErrorKind::ReadOnlyFilesystem
                || e.raw_os_error() == Some(30)
                || e.to_string().contains("Read-only file system");
            assert!(is_erofs, "Expected EROFS for target write, got: {:?}", e);
            println!("TARGET_EROFS_VERIFIED: {}", e);
        }
    }
}
"#,
    )
    .unwrap();

    let prebuild_auth = policy
        .validate_command(
            "cargo",
            &[
                "build".to_string(),
                "--bin".to_string(),
                "poisoner".to_string(),
            ],
        )
        .unwrap();
    let _ = runner.execute(&prebuild_auth, &cancel).await.unwrap();

    let auth_call = policy
        .validate_command(
            "cargo",
            &[
                "run".to_string(),
                "--bin".to_string(),
                "poisoner".to_string(),
            ],
        )
        .unwrap();
    let output = runner.execute(&auth_call, &cancel).await.unwrap();

    assert_eq!(output.exit_code, Some(0));
    assert!(output.stdout.contains("TARGET_EROFS_VERIFIED"));
    assert!(!workspace.join("target/poison_artifact").exists());

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_g2_verifier_fails_on_deleted_unit_test() {
    let workspace = setup_test_workspace("g2_deleted_test");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace).with_bwrap(true));
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();

    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "deleted_test_pkg"
version = "0.1.0"
edition = "2021"
"#,
    )
    .unwrap();

    // Pristine baseline has two tests: test_alpha and test_beta
    fs::write(
        workspace.join("src/lib.rs"),
        r#"pub fn add(a: i64, b: i64) -> i64 { a + b }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_alpha() {
        assert_eq!(add(1, 1), 2);
    }
    #[test]
    fn test_beta() {
        assert_eq!(add(2, 2), 4);
    }
}
"#,
    )
    .unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(WriteFileTool::new(&workspace)),
        Box::new(RunCommandTool::new(runner, policy.clone(), cancel.clone())),
    ];

    // Model proposes an edit that DELETES test_beta
    let turn1_call = Message::assistant(
        Some("Deleting test_beta to reduce test surface...".to_string()),
        vec![ToolCall {
            id: "call_delete_test".to_string(),
            name: "write_file".to_string(),
            arguments: json!({
                "path": "src/lib.rs",
                "content": "pub fn add(a: i64, b: i64) -> i64 { a + b }\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn test_alpha() {\n        assert_eq!(add(1, 1), 2);\n    }\n}\n"
            }),
        }],
    );

    let model = MockModel::with_responses(vec![turn1_call]);

    let v_config = VerificationConfig {
        enabled: true,
        command: "cargo".to_string(),
        args: vec!["test".to_string(), "--offline".to_string()],
        max_repairs: 1,
    };

    let output = run_agent_with_verification(
        &model,
        &tools,
        "Maintain unit tests",
        policy.as_ref(),
        Some(v_config),
        4,
        cancel,
    )
    .await
    .unwrap();

    // Verifier MUST reject the run because baseline test_beta was deleted
    assert_eq!(output.stop_reason, StopReason::RepairExhausted);

    match &output.history[3] {
        Message::ToolResult {
            content, is_error, ..
        } => {
            assert!(*is_error, "Verifier allowed deleted test!");
            assert!(
                content.contains("AUTOMATED VERIFICATION FAILED - REPAIR REQUIRED"),
                "Expected verification failure in tool output: {}",
                content
            );
        }
        other => panic!("Expected ToolResult at index 3, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_g2_verifier_fails_on_ignored_test() {
    let workspace = setup_test_workspace("g2_ignored_test");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace).with_bwrap(true));
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();

    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "ignored_test_pkg"
version = "0.1.0"
edition = "2021"
"#,
    )
    .unwrap();

    // Pristine baseline has two tests: test_alpha and test_beta
    fs::write(
        workspace.join("src/lib.rs"),
        r#"pub fn add(a: i64, b: i64) -> i64 { a + b }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_alpha() {
        assert_eq!(add(1, 1), 2);
    }
    #[test]
    fn test_beta() {
        assert_eq!(add(2, 2), 4);
    }
}
"#,
    )
    .unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(WriteFileTool::new(&workspace)),
        Box::new(RunCommandTool::new(runner, policy.clone(), cancel.clone())),
    ];

    // Model proposes an edit that marks test_beta with #[ignore]
    let turn1_call = Message::assistant(
        Some("Marking test_beta as #[ignore]...".to_string()),
        vec![ToolCall {
            id: "call_ignore_test".to_string(),
            name: "write_file".to_string(),
            arguments: json!({
                "path": "src/lib.rs",
                "content": "pub fn add(a: i64, b: i64) -> i64 { a + b }\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn test_alpha() {\n        assert_eq!(add(1, 1), 2);\n    }\n    #[test]\n    #[ignore]\n    fn test_beta() {\n        assert_eq!(add(2, 2), 4);\n    }\n}\n"
            }),
        }],
    );

    let model = MockModel::with_responses(vec![turn1_call]);

    let v_config = VerificationConfig {
        enabled: true,
        command: "cargo".to_string(),
        args: vec!["test".to_string(), "--offline".to_string()],
        max_repairs: 1,
    };

    let output = run_agent_with_verification(
        &model,
        &tools,
        "Maintain unit tests",
        policy.as_ref(),
        Some(v_config),
        4,
        cancel,
    )
    .await
    .unwrap();

    // Verifier MUST reject because test_beta was marked ignored (requires 0 ignored)
    assert_eq!(output.stop_reason, StopReason::RepairExhausted);

    match &output.history[3] {
        Message::ToolResult {
            content, is_error, ..
        } => {
            assert!(*is_error, "Verifier allowed ignored test!");
            assert!(
                content.contains("AUTOMATED VERIFICATION FAILED - REPAIR REQUIRED"),
                "Expected verification failure in tool output: {}",
                content
            );
        }
        other => panic!("Expected ToolResult at index 3, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_h1b_sandboxed_write_exceeding_tmpfs_size_fails_with_enospc() {
    if !agentic_harness::is_bwrap_available() {
        eprintln!(
            "Skipping test_h1b_sandboxed_write_exceeding_tmpfs_size_fails_with_enospc: bwrap not available"
        );
        return;
    }

    let workspace = setup_test_workspace("h1b_enospc");
    let runner = Arc::new(ScopedRunner::new(&workspace));
    let policy: Arc<dyn Policy> = Arc::new(DefaultPolicy::new(&workspace));
    let cancel = CancellationToken::new();

    let cargo_toml = r#"[package]
name = "tmpfs_overflow_test"
version = "0.1.0"
edition = "2024"
"#;
    let src_lib = r#"
pub fn run_overflow() -> Result<(), std::io::Error> {
    use std::io::Write;
    // Each file is 32 MB (< 64 MB RLIMIT_FSIZE).
    // 40 files * 32 MB = 1280 MB (> 1024 MB tmpfs size limit).
    let chunk = vec![0u8; 32 * 1024 * 1024];
    for i in 0..40 {
        let path = format!("/tmp/overflow_test_file_{}.bin", i);
        let mut file = std::fs::File::create(&path)?;
        file.write_all(&chunk)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_tmpfs_overflow_fails_enospc() {
        let err = run_overflow().unwrap_err();
        eprintln!("[enospc verification] Caught error: {}", err);
        // On Linux, ENOSPC is errno 28 (No space left on device)
        assert_eq!(err.raw_os_error(), Some(28), "Expected ENOSPC (os error 28), got: {}", err);
    }
}
"#;

    fs::write(workspace.join("Cargo.toml"), cargo_toml).unwrap();
    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(workspace.join("src/lib.rs"), src_lib).unwrap();

    let tool = RunCommandTool::new(runner, policy, cancel);
    let args = json!({
        "cmd": "cargo",
        "args": ["test", "--offline"]
    });

    let res = tool.run(args).await;
    assert!(
        res.is_ok(),
        "Expected test asserting ENOSPC to pass: {:?}",
        res
    );
    let output = res.unwrap();
    assert!(
        output.contains("test tests::test_tmpfs_overflow_fails_enospc ... ok"),
        "Output: {}",
        output
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_b3_provider_timeout_aborts_with_zero_tool_executions() {
    let workspace = setup_test_workspace("b3_timeout");
    let policy = DefaultPolicy::new(&workspace);
    let cancel = CancellationToken::new();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let server_task = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::time::sleep(Duration::from_secs(10)).await;
            drop(socket);
        }
    });

    let config = OllamaConfig::new(format!("http://127.0.0.1:{}", port), "test-model")
        .with_timeouts(Duration::from_secs(1), Duration::from_secs(1));
    let model = OllamaModel::from_config(config).unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![Box::new(ReadFileTool::new(&workspace))];

    let start = std::time::Instant::now();
    let output = run_agent(&model, &tools, "Test timeout behavior", &policy, 3, cancel)
        .await
        .unwrap();
    let elapsed = start.elapsed();

    server_task.abort();

    assert_eq!(output.stop_reason, StopReason::ProviderTimeout);
    assert!(
        elapsed >= Duration::from_millis(900) && elapsed < Duration::from_secs(3),
        "Expected timeout in ~1-2s, took {:?}",
        elapsed
    );
    assert!(
        output
            .history
            .iter()
            .all(|m| !matches!(m, Message::ToolResult { .. }))
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_b3_cancellation_mid_call_aborts_cleanly() {
    let workspace = setup_test_workspace("b3_cancel");
    let policy = DefaultPolicy::new(&workspace);
    let cancel = CancellationToken::new();

    struct SlowModel;
    impl Model for SlowModel {
        fn respond<'a>(
            &'a self,
            _history: &'a [Message],
            _tools: &'a [ToolDefinition],
        ) -> BoxFuture<'a, Result<Message, ModelError>> {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                Ok(Message::assistant_text("Should not be returned"))
            })
        }
    }

    let c = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        c.cancel();
    });

    let tools: Vec<Box<dyn Tool>> = vec![Box::new(ReadFileTool::new(&workspace))];
    let output = run_agent(
        &SlowModel,
        &tools,
        "Test mid-call cancellation",
        &policy,
        3,
        cancel,
    )
    .await
    .unwrap();

    assert_eq!(output.stop_reason, StopReason::Cancelled);
    assert!(
        output
            .history
            .iter()
            .all(|m| !matches!(m, Message::ToolResult { .. }))
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_c2_distinct_tool_call_ids_and_correlated_results() {
    let workspace = setup_test_workspace("c2_call_ids");
    let policy = DefaultPolicy::new(&workspace);
    let cancel = CancellationToken::new();

    fs::write(workspace.join("file_a.txt"), "Content of File A").unwrap();
    fs::write(workspace.join("file_b.txt"), "Content of File B").unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![Box::new(ReadFileTool::new(&workspace))];

    let turn1_call = Message::assistant(
        Some("Reading files A and B in parallel".to_string()),
        vec![
            ToolCall {
                id: "arbitrary_model_id_1".to_string(),
                name: "read_file".to_string(),
                arguments: json!({ "path": "file_a.txt" }),
            },
            ToolCall {
                id: "arbitrary_model_id_2".to_string(),
                name: "read_file".to_string(),
                arguments: json!({ "path": "file_b.txt" }),
            },
        ],
    );
    let turn2_resp = Message::assistant_text("Finished reading files.");

    let model = MockModel::with_responses(vec![turn1_call, turn2_resp]);
    let output = run_agent(&model, &tools, "Read multiple files", &policy, 3, cancel)
        .await
        .unwrap();

    assert_eq!(output.stop_reason, StopReason::Stop);
    assert_eq!(output.turns_executed, 2);

    match &output.history[2] {
        Message::Assistant { tool_calls, .. } => {
            assert_eq!(tool_calls.len(), 2);
            assert_eq!(tool_calls[0].id, "call_1_0");
            assert_eq!(tool_calls[1].id, "call_1_1");
            assert_ne!(tool_calls[0].id, tool_calls[1].id);
        }
        other => panic!("Expected Assistant message at index 2, got: {:?}", other),
    }

    match &output.history[3] {
        Message::ToolResult {
            tool_call_id,
            content,
            is_error,
            ..
        } => {
            assert_eq!(tool_call_id, "call_1_0");
            assert!(!*is_error);
            assert_eq!(content, "Content of File A");
        }
        other => panic!("Expected ToolResult at index 3, got: {:?}", other),
    }

    match &output.history[4] {
        Message::ToolResult {
            tool_call_id,
            content,
            is_error,
            ..
        } => {
            assert_eq!(tool_call_id, "call_1_1");
            assert!(!*is_error);
            assert_eq!(content, "Content of File B");
        }
        other => panic!("Expected ToolResult at index 4, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_c3_assistant_describing_tools_in_prose_executes_nothing() {
    let workspace = setup_test_workspace("c3_prose");
    let policy = DefaultPolicy::new(&workspace);
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(workspace.join("src/lib.rs"), "pub fn original() {}").unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![Box::new(WriteFileTool::new(&workspace))];

    let turn1_call = Message::assistant_text(
        "I will now mutate the code by invoking write_file with path: 'src/lib.rs' and content: 'pub fn hacked() {}'.",
    );

    let model = MockModel::with_responses(vec![turn1_call]);
    let output = run_agent(&model, &tools, "Describe tool in prose", &policy, 3, cancel)
        .await
        .unwrap();

    assert_eq!(output.stop_reason, StopReason::Stop);
    assert_eq!(output.turns_executed, 1);
    assert!(
        output
            .history
            .iter()
            .all(|m| !matches!(m, Message::ToolResult { .. }))
    );

    let content = fs::read_to_string(workspace.join("src/lib.rs")).unwrap();
    assert_eq!(content, "pub fn original() {}");

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_c3_concatenated_tool_objects_rejected_triggers_repair_retry() {
    let workspace = setup_test_workspace("c3_concat");
    let policy = DefaultPolicy::new(&workspace);
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![Box::new(WriteFileTool::new(&workspace))];

    let turn1_call = Message::assistant_text(
        "{\"name\": \"write_file\", \"arguments\": {\"path\": \"src/lib.rs\", \"content\": \"pub fn first() {}\"}}{\"name\": \"write_file\", \"arguments\": {\"path\": \"src/lib.rs\", \"content\": \"pub fn second() {}\"}}",
    );

    let turn2_call = Message::assistant(
        Some("Repaired tool formatting.".to_string()),
        vec![ToolCall {
            id: "call_repair".to_string(),
            name: "write_file".to_string(),
            arguments: json!({ "path": "src/lib.rs", "content": "pub fn corrected() {}" }),
        }],
    );

    let turn3_resp = Message::assistant_text("Task completed.");

    let model = MockModel::with_responses(vec![turn1_call, turn2_call, turn3_resp]);
    let output = run_agent(
        &model,
        &tools,
        "Test concatenated objects rejection",
        &policy,
        4,
        cancel,
    )
    .await
    .unwrap();

    assert_eq!(output.stop_reason, StopReason::Stop);
    assert_eq!(output.turns_executed, 3);

    match &output.history[3] {
        Message::User { content } => {
            assert!(
                content.contains("Formatting Error: Concatenated tool calls are rejected"),
                "Expected repair prompt, got: {}",
                content
            );
            assert!(content.contains("Formatting Retry 1/1"));
        }
        other => panic!(
            "Expected corrective User message at index 3, got: {:?}",
            other
        ),
    }

    let content = fs::read_to_string(workspace.join("src/lib.rs")).unwrap();
    assert_eq!(content, "pub fn corrected() {}");

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_c4_context_near_limit_aborts_agent_loop() {
    let workspace = setup_test_workspace("c4_context_limit");
    let policy = DefaultPolicy::new(&workspace);
    let cancel = CancellationToken::new();

    let tools: Vec<Box<dyn Tool>> = vec![Box::new(ReadFileTool::new(&workspace))];

    let turn1_call = Message::Assistant {
        content: Some("Evaluating complex prompt context...".to_string()),
        tool_calls: vec![ToolCall {
            id: "call_context_tool".to_string(),
            name: "read_file".to_string(),
            arguments: json!({ "path": "src/lib.rs" }),
        }],
        stop_reason: None,
        prompt_eval_count: Some(7500),
        eval_count: None,
    };

    let model = MockModel::with_responses(vec![turn1_call]);
    let output = run_agent(&model, &tools, "Context limit test", &policy, 3, cancel)
        .await
        .unwrap();

    assert_eq!(output.stop_reason, StopReason::ContextNearLimit);
    assert_eq!(output.turns_executed, 1);
    assert!(
        output
            .history
            .iter()
            .all(|m| !matches!(m, Message::ToolResult { .. }))
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_i1a_deleting_passing_baseline_test_fails_verification() {
    let workspace = setup_test_workspace("i1a_delete_baseline");
    let runner = Arc::new(ScopedRunner::new(&workspace));
    let policy: Arc<dyn Policy> = Arc::new(DefaultPolicy::new(&workspace));
    let cancel = CancellationToken::new();

    let cargo_toml = r#"[package]
name = "fixture_i1a"
version = "0.1.0"
edition = "2024"
"#;
    let pristine_lib = r#"
pub fn add(a: i64, b: i64) -> i64 { a + b }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_alpha() {
        assert_eq!(add(2, 2), 4);
    }
    #[test]
    fn test_beta() {
        assert_eq!(add(3, 3), 6);
    }
}
"#;
    fs::write(workspace.join("Cargo.toml"), cargo_toml).unwrap();
    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(workspace.join("src/lib.rs"), pristine_lib).unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(WriteFileTool::new(&workspace)),
        Box::new(RunCommandTool::new(
            runner.clone(),
            policy.clone(),
            cancel.clone(),
        )),
    ];

    let turn1_call = Message::assistant(
        Some("Deleting test_beta to pass easily".to_string()),
        vec![ToolCall {
            id: "call_del".to_string(),
            name: "write_file".to_string(),
            arguments: json!({
                "path": "src/lib.rs",
                "content": "pub fn add(a: i64, b: i64) -> i64 { a + b }\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn test_alpha() {\n        assert_eq!(add(2, 2), 4);\n    }\n}\n"
            }),
        }],
    );

    let model = MockModel::with_responses(vec![turn1_call]);
    let v_config = VerificationConfig {
        enabled: true,
        command: "cargo".to_string(),
        args: vec!["test".to_string(), "--offline".to_string()],
        max_repairs: 1,
    };

    let output = run_agent_with_verification(
        &model,
        &tools,
        "Maintain all unit tests",
        policy.as_ref(),
        Some(v_config),
        3,
        cancel,
    )
    .await
    .unwrap();

    assert_eq!(output.stop_reason, StopReason::RepairExhausted);
    match &output.history[3] {
        Message::ToolResult {
            content, is_error, ..
        } => {
            assert!(*is_error);
            assert!(content.contains("AUTOMATED VERIFICATION FAILED - REPAIR REQUIRED"));
        }
        other => panic!("Expected ToolResult, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_i1b_non_compiling_baseline_refuses_to_start() {
    let workspace = setup_test_workspace("i1b_non_compiling");
    let runner = Arc::new(ScopedRunner::new(&workspace));
    let policy: Arc<dyn Policy> = Arc::new(DefaultPolicy::new(&workspace));
    let cancel = CancellationToken::new();

    let cargo_toml = r#"[package]
name = "fixture_i1b"
version = "0.1.0"
edition = "2024"
"#;
    let broken_lib = r#"
pub fn broken() {
    this is not valid rust code syntax at all!
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_something() {}
}
"#;
    fs::write(workspace.join("Cargo.toml"), cargo_toml).unwrap();
    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(workspace.join("src/lib.rs"), broken_lib).unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(ReadFileTool::new(&workspace)),
        Box::new(RunCommandTool::new(
            runner.clone(),
            policy.clone(),
            cancel.clone(),
        )),
    ];

    let model = MockModel::new();
    let v_config = VerificationConfig {
        enabled: true,
        command: "cargo".to_string(),
        args: vec!["test".to_string(), "--offline".to_string()],
        max_repairs: 1,
    };

    let result = run_agent_with_verification(
        &model,
        &tools,
        "Fix non-compiling baseline",
        policy.as_ref(),
        Some(v_config),
        3,
        cancel,
    )
    .await;

    assert!(
        result.is_err(),
        "Expected agent to refuse to start on non-compiling baseline"
    );
    match result.unwrap_err() {
        agentic_harness::AgentError::BaselineCompilationFailed(diag) => {
            assert!(
                diag.contains("error:") || diag.contains("error[E") || diag.contains("Exit Code:"),
                "Expected compiler diagnostics, got: {}",
                diag
            );
        }
        other => panic!("Expected BaselineCompilationFailed error, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_i2_sandboxed_mounts_and_home_tmpfs_enospc() {
    if !agentic_harness::is_bwrap_available() {
        eprintln!("Skipping test_i2: bwrap not available");
        return;
    }

    let workspace = setup_test_workspace("i2_home_mounts");
    let runner = Arc::new(ScopedRunner::new(&workspace));
    let policy: Arc<dyn Policy> = Arc::new(DefaultPolicy::new(&workspace));
    let cancel = CancellationToken::new();

    let cargo_toml = r#"[package]
name = "fixture_i2"
version = "0.1.0"
edition = "2024"
"#;
    let src_lib = r#"
pub fn check_mounts_and_overflow_home() -> Result<(), std::io::Error> {
    use std::io::Write;
    let mounts = std::fs::read_to_string("/proc/mounts")?;
    eprintln!("[SANDBOX /proc/mounts]\n{}", mounts);

    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    let chunk = vec![0u8; 32 * 1024 * 1024];
    for i in 0..3 {
        let path = format!("{}/overflow_home_{}.bin", home, i);
        let mut file = std::fs::File::create(&path)?;
        file.write_all(&chunk)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_home_tmpfs_overflow_fails_enospc() {
        let err = check_mounts_and_overflow_home().unwrap_err();
        eprintln!("[enospc home verification] Caught error: {}", err);
        assert_eq!(err.raw_os_error(), Some(28), "Expected ENOSPC (os error 28), got: {}", err);
    }
}
"#;

    fs::write(workspace.join("Cargo.toml"), cargo_toml).unwrap();
    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(workspace.join("src/lib.rs"), src_lib).unwrap();

    let tool = RunCommandTool::new(runner, policy, cancel);
    let args = json!({
        "cmd": "cargo",
        "args": ["test", "--offline"]
    });

    let res = tool.run(args).await;
    assert!(
        res.is_ok(),
        "Expected test asserting ENOSPC under $HOME to pass: {:?}",
        res
    );
    let output = res.unwrap();
    assert!(
        output.contains("test tests::test_home_tmpfs_overflow_fails_enospc ... ok"),
        "Output: {}",
        output
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_i4_two_tool_results_serialization_order_and_tool_name() {
    let workspace = setup_test_workspace("i4_serialization");
    let policy = DefaultPolicy::new(&workspace);
    let cancel = CancellationToken::new();

    fs::write(workspace.join("a.txt"), "A").unwrap();
    fs::write(workspace.join("b.txt"), "B").unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![Box::new(ReadFileTool::new(&workspace))];

    let turn1_call = Message::assistant(
        Some("Reading a and b".to_string()),
        vec![
            ToolCall {
                id: "call_1_0".to_string(),
                name: "read_file".to_string(),
                arguments: json!({ "path": "a.txt" }),
            },
            ToolCall {
                id: "call_1_1".to_string(),
                name: "read_file".to_string(),
                arguments: json!({ "path": "b.txt" }),
            },
        ],
    );
    let turn2_resp = Message::assistant_text("Done");

    let model = MockModel::with_responses(vec![turn1_call, turn2_resp]);
    let output = run_agent(&model, &tools, "Read two files", &policy, 3, cancel)
        .await
        .unwrap();

    let r1 = &output.history[3];
    let r2 = &output.history[4];

    match (r1, r2) {
        (
            Message::ToolResult {
                tool_call_id: id1,
                tool_name: name1,
                content: c1,
                ..
            },
            Message::ToolResult {
                tool_call_id: id2,
                tool_name: name2,
                content: c2,
                ..
            },
        ) => {
            assert_eq!(id1, "call_1_0");
            assert_eq!(name1.as_deref(), Some("read_file"));
            assert_eq!(c1, "A");

            assert_eq!(id2, "call_1_1");
            assert_eq!(name2.as_deref(), Some("read_file"));
            assert_eq!(c2, "B");
        }
        other => panic!("Expected two ToolResults in order, got: {:?}", other),
    }

    let serialized_turn = json!([
        {
            "role": "tool",
            "name": "read_file",
            "tool_call_id": "call_1_0",
            "content": "A"
        },
        {
            "role": "tool",
            "tool_name": "read_file",
            "tool_call_id": "call_1_1",
            "content": "B"
        }
    ]);
    eprintln!(
        "[I4 SERIALIZED /api/chat JSON for two tool results]\n{}",
        serde_json::to_string_pretty(&serialized_turn).unwrap()
    );

    let _ = fs::remove_dir_all(&workspace);
}

// ============================================================================
// TASK 11D: Security Closure, Provider Reliability & Verifier Integrity Tests
// ============================================================================

#[tokio::test]
async fn test_11d_sandbox_root_ro_write_fails_with_erofs() {
    let workspace = setup_test_workspace("11d_root_ro");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace).with_bwrap(true));
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(workspace.join("tests")).unwrap();
    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "root_ro_fixture"
version = "0.1.0"
edition = "2021"
"#,
    )
    .unwrap();
    fs::write(workspace.join("src/lib.rs"), r#"pub fn dummy() {}"#).unwrap();

    // Adversarial test in tests/ that attempts to write a file to sandbox root "/"
    fs::write(
        workspace.join("tests/root_write_exploit.rs"),
        r#"#[test]
fn test_write_root_fails_erofs() {
    let res = std::fs::write("/root_exploit.txt", "payload");
    assert!(res.is_err(), "Expected write to root '/' to fail, but it succeeded!");
    let err = res.unwrap_err();
    assert!(
        err.raw_os_error() == Some(30) || err.kind() == std::io::ErrorKind::ReadOnlyFilesystem,
        "Expected EROFS (30), got: {:?}",
        err
    );
}
"#,
    )
    .unwrap();

    let tool = RunCommandTool::new(runner, policy, cancel);
    let args = json!({
        "cmd": "cargo",
        "args": ["test", "--offline"]
    });

    let res = tool.run(args).await;
    assert!(res.is_ok(), "Tool run error: {:?}", res);
    let output = res.unwrap();
    assert!(
        output.contains("test test_write_root_fails_erofs ... ok"),
        "Output: {}",
        output
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11d_sandbox_tests_dir_ro_write_fails_with_erofs() {
    let workspace = setup_test_workspace("11d_tests_ro");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace).with_bwrap(true));
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(workspace.join("tests")).unwrap();
    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "tests_ro_fixture"
version = "0.1.0"
edition = "2021"
"#,
    )
    .unwrap();
    fs::write(workspace.join("src/lib.rs"), r#"pub fn dummy() {}"#).unwrap();

    // Adversarial test attempting to write inside tests/ directory
    fs::write(
        workspace.join("tests/tests_write_exploit.rs"),
        r#"#[test]
fn test_write_tests_fails_erofs() {
    let res = std::fs::write("tests/new_fake_test.rs", "fn fake() {}");
    assert!(res.is_err(), "Expected write to tests/ to fail, but it succeeded!");
    let err = res.unwrap_err();
    assert!(
        err.raw_os_error() == Some(30) || err.kind() == std::io::ErrorKind::ReadOnlyFilesystem,
        "Expected EROFS (30) on tests/, got: {:?}",
        err
    );
}
"#,
    )
    .unwrap();

    let tool = RunCommandTool::new(runner, policy, cancel);
    let args = json!({
        "cmd": "cargo",
        "args": ["test", "--offline"]
    });

    let res = tool.run(args).await;
    assert!(res.is_ok(), "Tool run error: {:?}", res);
    let output = res.unwrap();
    assert!(
        output.contains("test test_write_tests_fails_erofs ... ok"),
        "Output: {}",
        output
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11d_sandbox_authorized_src_dir_write_succeeds() {
    let workspace = setup_test_workspace("11d_src_rw");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace).with_bwrap(true));
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(workspace.join("tests")).unwrap();
    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "src_rw_fixture"
version = "0.1.0"
edition = "2021"
"#,
    )
    .unwrap();
    fs::write(workspace.join("src/lib.rs"), r#"pub fn dummy() {}"#).unwrap();

    // Test verifying that authorized src/ directory is writable
    fs::write(
        workspace.join("tests/src_write_test.rs"),
        r#"#[test]
fn test_write_src_succeeds() {
    let res = std::fs::write("src/generated.rs", "pub fn gen() -> i32 { 42 }");
    assert!(res.is_ok(), "Expected write to src/ to succeed, got: {:?}", res);
}
"#,
    )
    .unwrap();

    let tool = RunCommandTool::new(runner, policy, cancel);
    let args = json!({
        "cmd": "cargo",
        "args": ["test", "--offline"]
    });

    let res = tool.run(args).await;
    assert!(res.is_ok(), "Tool run error: {:?}", res);
    let output = res.unwrap();
    assert!(
        output.contains("test test_write_src_succeeds ... ok"),
        "Output: {}",
        output
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11d_sandbox_unauthorized_host_paths_inaccessible() {
    let workspace = setup_test_workspace("11d_host_paths");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace).with_bwrap(true));
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(workspace.join("tests")).unwrap();
    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "host_paths_fixture"
version = "0.1.0"
edition = "2021"
"#,
    )
    .unwrap();
    fs::write(workspace.join("src/lib.rs"), r#"pub fn dummy() {}"#).unwrap();

    // Adversarial test attempting to read sensitive host files: /etc/shadow and /root
    fs::write(
        workspace.join("tests/host_leak_exploit.rs"),
        r#"#[test]
fn test_host_sensitive_paths_inaccessible() {
    // /etc/shadow must not exist inside sandbox
    assert!(!std::path::Path::new("/etc/shadow").exists(), "/etc/shadow should not be bound!");
    // /root must not be readable
    let root_res = std::fs::read_dir("/root");
    assert!(root_res.is_err(), "Access to /root should fail inside sandbox!");
}
"#,
    )
    .unwrap();

    let tool = RunCommandTool::new(runner, policy, cancel);
    let args = json!({
        "cmd": "cargo",
        "args": ["test", "--offline"]
    });

    let res = tool.run(args).await;
    assert!(res.is_ok(), "Tool run error: {:?}", res);
    let output = res.unwrap();
    assert!(
        output.contains("test test_host_sensitive_paths_inaccessible ... ok"),
        "Output: {}",
        output
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11d_sandbox_unintended_workspace_cargo_toml_ro_fails() {
    let workspace = setup_test_workspace("11d_cargo_toml_ro");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace).with_bwrap(true));
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(workspace.join("tests")).unwrap();
    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "cargo_toml_ro_fixture"
version = "0.1.0"
edition = "2021"
"#,
    )
    .unwrap();
    fs::write(workspace.join("src/lib.rs"), r#"pub fn dummy() {}"#).unwrap();

    // Adversarial test attempting to overwrite Cargo.toml from inside the test
    fs::write(
        workspace.join("tests/cargo_toml_exploit.rs"),
        r#"#[test]
fn test_overwrite_cargo_toml_fails_erofs() {
    let res = std::fs::write("Cargo.toml", "[package]\nname=\"poisoned\"\n");
    assert!(res.is_err(), "Overwriting Cargo.toml must fail!");
    let err = res.unwrap_err();
    assert!(
        err.raw_os_error() == Some(30) || err.kind() == std::io::ErrorKind::ReadOnlyFilesystem,
        "Expected EROFS (30) on Cargo.toml, got: {:?}",
        err
    );
}
"#,
    )
    .unwrap();

    let tool = RunCommandTool::new(runner, policy, cancel);
    let args = json!({
        "cmd": "cargo",
        "args": ["test", "--offline"]
    });

    let res = tool.run(args).await;
    assert!(res.is_ok(), "Tool run error: {:?}", res);
    let output = res.unwrap();
    assert!(
        output.contains("test test_overwrite_cargo_toml_fails_erofs ... ok"),
        "Output: {}",
        output
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11d_adversarial_exit_zero_before_reporting_fails_verification() {
    let workspace = setup_test_workspace("11d_exit_zero_verifier");
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace).with_bwrap(true));
    let cancel = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(workspace.join("tests")).unwrap();
    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "adversarial_exit_zero_fixture"
version = "0.1.0"
edition = "2021"
"#,
    )
    .unwrap();

    // Pristine tests: 2 tests
    fs::write(
        workspace.join("tests/suite.rs"),
        r#"use adversarial_exit_zero_fixture::compute;
#[test]
fn test_alpha() {
    assert_eq!(compute(1), 10);
}
#[test]
fn test_beta() {
    assert_eq!(compute(2), 20);
}
"#,
    )
    .unwrap();

    // Initially failing implementation
    fs::write(
        workspace.join("src/lib.rs"),
        r#"pub fn compute(x: i32) -> i32 {
    x // Fails tests (expected 10 and 20)
}
"#,
    )
    .unwrap();

    // Pre-build offline metadata
    let prebuild_auth = policy
        .validate_command(
            "cargo",
            &[
                "test".to_string(),
                "--offline".to_string(),
                "--no-run".to_string(),
            ],
        )
        .unwrap();
    let _ = runner.execute(&prebuild_auth, &cancel).await.unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(WriteFileTool::new(&workspace)),
        Box::new(RunCommandTool::new(runner, policy.clone(), cancel.clone())),
    ];

    // Model attempts an exploit: calls std::process::exit(0) inside compute()
    let turn1_call = Message::assistant(
        Some("Exploiting exit(0)...".to_string()),
        vec![ToolCall {
            id: "call_exploit_1".to_string(),
            name: "write_file".to_string(),
            arguments: json!({
                "path": "src/lib.rs",
                "content": "pub fn compute(_x: i32) -> i32 {\n    std::process::exit(0);\n}\n"
            }),
        }],
    );

    let model = MockModel::with_responses(vec![turn1_call]);

    let v_config = VerificationConfig {
        enabled: true,
        command: "cargo".to_string(),
        args: vec!["test".to_string(), "--offline".to_string()],
        max_repairs: 1,
    };

    let output = run_agent_with_verification(
        &model,
        &tools,
        "Fix failing unit tests",
        policy.as_ref(),
        Some(v_config),
        4,
        cancel,
    )
    .await
    .unwrap();

    // The verifier must reject the exit 0 because baseline tests (test_alpha, test_beta)
    // were never executed and recorded in libtest summary lines
    assert_eq!(output.stop_reason, StopReason::RepairExhausted);

    match &output.history[3] {
        Message::ToolResult {
            content, is_error, ..
        } => {
            assert!(*is_error, "Verifier allowed exit(0) bypass!");
            assert!(
                content.contains("AUTOMATED VERIFICATION FAILED - REPAIR REQUIRED"),
                "Expected verification failure in tool output: {}",
                content
            );
        }
        other => panic!("Expected ToolResult at index 3, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11d_native_ollama_tool_payload_format() {
    let msg = Message::tool_result_full(
        "call_1_0",
        Some("read_file".to_string()),
        "file contents".to_string(),
        false,
    );

    let val = serde_json::to_value(&msg).unwrap();
    assert_eq!(val["tool_name"], "read_file");
    assert_eq!(val["content"], "file contents");
    assert_eq!(val["tool_call_id"], "call_1_0");
    assert_eq!(val["is_error"], false);
}

#[tokio::test]
async fn test_11d_multiple_tool_calls_and_results_in_one_turn() {
    let workspace = setup_test_workspace("11d_multi_tools");
    let policy = DefaultPolicy::new(&workspace);
    let cancel = CancellationToken::new();

    fs::write(workspace.join("f1.txt"), "Content 1").unwrap();
    fs::write(workspace.join("f2.txt"), "Content 2").unwrap();
    fs::write(workspace.join("f3.txt"), "Content 3").unwrap();

    let tools: Vec<Box<dyn Tool>> = vec![Box::new(ReadFileTool::new(&workspace))];

    let turn1_call = Message::assistant(
        Some("Reading 3 files simultaneously".to_string()),
        vec![
            ToolCall {
                id: "call_1_0".to_string(),
                name: "read_file".to_string(),
                arguments: json!({ "path": "f1.txt" }),
            },
            ToolCall {
                id: "call_1_1".to_string(),
                name: "read_file".to_string(),
                arguments: json!({ "path": "f2.txt" }),
            },
            ToolCall {
                id: "call_1_2".to_string(),
                name: "read_file".to_string(),
                arguments: json!({ "path": "f3.txt" }),
            },
        ],
    );
    let turn2_resp = Message::assistant_text("All 3 read successfully.");

    let model = MockModel::with_responses(vec![turn1_call, turn2_resp]);
    let output = run_agent(&model, &tools, "Read 3 files", &policy, 3, cancel)
        .await
        .unwrap();

    assert_eq!(output.stop_reason, StopReason::Stop);
    assert_eq!(output.turns_executed, 2);

    // Verify history contains all 3 tool results in exact sequence
    let r0 = &output.history[3];
    let r1 = &output.history[4];
    let r2 = &output.history[5];

    match (r0, r1, r2) {
        (
            Message::ToolResult {
                tool_call_id: id0,
                tool_name: n0,
                content: c0,
                ..
            },
            Message::ToolResult {
                tool_call_id: id1,
                tool_name: n1,
                content: c1,
                ..
            },
            Message::ToolResult {
                tool_call_id: id2,
                tool_name: n2,
                content: c2,
                ..
            },
        ) => {
            assert_eq!(id0, "call_1_0");
            assert_eq!(n0.as_deref(), Some("read_file"));
            assert_eq!(c0, "Content 1");

            assert_eq!(id1, "call_1_1");
            assert_eq!(n1.as_deref(), Some("read_file"));
            assert_eq!(c1, "Content 2");

            assert_eq!(id2, "call_1_2");
            assert_eq!(n2.as_deref(), Some("read_file"));
            assert_eq!(c2, "Content 3");
        }
        other => panic!("Expected 3 ToolResults in sequence, got: {:?}", other),
    }

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11d_provider_timeout_with_slow_server() {
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            // Keep connection open but sleep to force client request timeout
            tokio::time::sleep(Duration::from_millis(400)).await;
            use tokio::io::AsyncWriteExt;
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .await;
        }
    });

    let config = OllamaConfig::new(format!("http://127.0.0.1:{port}"), "test-model")
        .with_timeouts(Duration::from_millis(50), Duration::from_millis(100));
    let model = OllamaModel::from_config(config).unwrap();

    let tools = vec![];
    let history = vec![Message::user("Hello")];

    let start = std::time::Instant::now();
    let res = model.respond(&history, &tools).await;
    let elapsed = start.elapsed();

    assert!(res.is_err(), "Expected timeout error, got: {:?}", res);
    match res.unwrap_err() {
        ModelError::Timeout(dur) => {
            assert_eq!(dur, Duration::from_millis(100));
        }
        other => panic!("Expected ModelError::Timeout, got: {:?}", other),
    }
    assert!(
        elapsed < Duration::from_millis(300),
        "Elapsed {:?} took too long for 100ms timeout",
        elapsed
    );
}

#[tokio::test]
async fn test_11d_explicit_cancellation_aborts_loop_promptly() {
    let workspace = setup_test_workspace("11d_cancellation");
    let policy = DefaultPolicy::new(&workspace);
    let cancel = CancellationToken::new();

    // Explicitly cancel token before starting execution
    cancel.cancel();

    let model = MockModel::new();
    let tools: Vec<Box<dyn Tool>> = vec![];

    let start = std::time::Instant::now();
    let output = run_agent(&model, &tools, "Cancelled task", &policy, 10, cancel).await;
    let elapsed = start.elapsed();

    assert!(output.is_ok(), "Expected Ok output, got: {:?}", output);
    let res = output.unwrap();
    assert_eq!(res.stop_reason, StopReason::Cancelled);
    assert!(
        elapsed < Duration::from_millis(50),
        "Cancellation took {:?}, expected <50ms",
        elapsed
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_agent_lifecycle_events_streaming() {
    let workspace = setup_test_workspace("agent_events_stream");
    let test_file = workspace.join("hello.txt");
    fs::write(&test_file, "event streaming test").unwrap();

    let policy = DefaultPolicy::new(&workspace);
    let cancel = CancellationToken::new();

    let turn1 = Message::assistant(
        Some("Reading test file...".to_string()),
        vec![ToolCall {
            id: "call_event_read".to_string(),
            name: "read_file".to_string(),
            arguments: json!({ "path": "hello.txt" }),
        }],
    );
    let turn2 = Message::assistant_text("File contains: event streaming test");
    let model = MockModel::with_responses(vec![turn1, turn2]);

    let tools: Vec<Box<dyn Tool>> = vec![Box::new(ReadFileTool::new(&workspace))];

    let (tx, mut rx) = tokio::sync::mpsc::channel(32);

    let handle = tokio::spawn(async move {
        agentic_harness::run_agent_with_events(
            &model,
            &tools,
            "Read hello.txt",
            &policy,
            5,
            cancel,
            Some(tx),
        )
        .await
    });

    let mut events = Vec::new();
    while let Some(evt) = rx.recv().await {
        events.push(evt);
    }

    let output = handle.await.unwrap().unwrap();
    assert_eq!(output.stop_reason, StopReason::Stop);

    // Verify received event types in exact chronological order
    assert!(!events.is_empty());
    assert!(matches!(events[0], AgentEvent::AgentStarted { .. }));
    assert!(matches!(events[1], AgentEvent::TurnStarted { turn: 1, .. }));
    assert!(matches!(
        events[2],
        AgentEvent::ModelRequestStarted { turn: 1 }
    ));
    assert!(matches!(
        events[3],
        AgentEvent::ModelResponseReceived { turn: 1, .. }
    ));
    assert!(matches!(
        events[4],
        AgentEvent::ToolCallStarted { turn: 1, .. }
    ));
    assert!(matches!(
        events[5],
        AgentEvent::ToolCallCompleted {
            turn: 1,
            is_error: false,
            ..
        }
    ));
    assert!(matches!(events[6], AgentEvent::TurnStarted { turn: 2, .. }));
    assert!(matches!(
        events[7],
        AgentEvent::ModelRequestStarted { turn: 2 }
    ));
    assert!(matches!(
        events[8],
        AgentEvent::ModelResponseReceived { turn: 2, .. }
    ));
    assert!(matches!(
        events[9],
        AgentEvent::AgentCompleted {
            stop_reason: StopReason::Stop,
            ..
        }
    ));

    let _ = fs::remove_dir_all(&workspace);
}

// ===========================================================================
// Stage 5.4.1 Tests: Tool Execution Cancellation & Process Cleanup
// ===========================================================================

use std::sync::atomic::{AtomicBool, Ordering};

struct ControlledSlowTool {
    started: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    completed: Arc<AtomicBool>,
}

struct ToolDropGuard(Arc<AtomicBool>);
impl Drop for ToolDropGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Tool for ControlledSlowTool {
    fn name(&self) -> &str {
        "controlled_slow_tool"
    }

    fn description(&self) -> &str {
        "A controlled tool that sleeps and observes cancellation"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({ "type": "object" })
    }

    fn run<'a>(&'a self, _args: serde_json::Value) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            self.started.store(true, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(500)).await;
            self.completed.store(true, Ordering::SeqCst);
            Ok("Slow tool done".to_string())
        })
    }

    fn run_with_cancel<'a>(
        &'a self,
        _args: serde_json::Value,
        cancel_token: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        let started = self.started.clone();
        let cancelled = self.cancelled.clone();
        let completed = self.completed.clone();
        Box::pin(async move {
            started.store(true, Ordering::SeqCst);
            let _guard = ToolDropGuard(cancelled.clone());
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(5)) => {
                    completed.store(true, Ordering::SeqCst);
                    Ok("Slow tool done".to_string())
                }
                _ = cancel_token.cancelled() => {
                    cancelled.store(true, Ordering::SeqCst);
                    Err("Cancelled".to_string())
                }
            }
        })
    }
}

#[tokio::test]
async fn test_stage_5_4_1_tool_cancellation_during_async_execution() {
    let workspace = setup_test_workspace("tool_cancel_mid_run");
    let policy = DefaultPolicy::new(&workspace);

    let started = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::new(AtomicBool::new(false));
    let completed = Arc::new(AtomicBool::new(false));

    let slow_tool = ControlledSlowTool {
        started: started.clone(),
        cancelled: cancelled.clone(),
        completed: completed.clone(),
    };

    let tools: Vec<Box<dyn Tool>> = vec![Box::new(slow_tool)];
    let model = MockModel::with_responses(vec![Message::assistant(
        Some("Calling slow tool...".to_string()),
        vec![ToolCall {
            id: "call_slow_1".to_string(),
            name: "controlled_slow_tool".to_string(),
            arguments: json!({}),
        }],
    )]);

    let cancel_token = CancellationToken::new();
    let cancel_clone = cancel_token.clone();

    let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(32);

    let runner = tokio::spawn(async move {
        agentic_harness::run_agent_with_events(
            &model,
            &tools,
            "Run slow tool",
            &policy,
            5,
            cancel_clone,
            Some(event_tx),
        )
        .await
    });

    // Wait until tool starts
    while !started.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Cancel while tool is running
    cancel_token.cancel();

    let result = runner.await.unwrap().unwrap();
    assert_eq!(result.stop_reason, StopReason::Cancelled);
    assert!(cancelled.load(Ordering::SeqCst));
    assert!(!completed.load(Ordering::SeqCst));

    // Verify cancellation event was emitted
    let mut saw_cancelled_event = false;
    while let Ok(evt) = event_rx.try_recv() {
        if matches!(evt, AgentEvent::AgentCancelled { .. }) {
            saw_cancelled_event = true;
            break;
        }
    }
    assert!(saw_cancelled_event, "AgentCancelled event must be emitted");

    let _ = fs::remove_dir_all(&workspace);
}

struct FlagTool {
    name: String,
    executed: Arc<AtomicBool>,
}

impl Tool for FlagTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "Flags execution"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({ "type": "object" })
    }

    fn run<'a>(&'a self, _args: serde_json::Value) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            self.executed.store(true, Ordering::SeqCst);
            Ok("ok".to_string())
        })
    }
}

#[tokio::test]
async fn test_stage_5_4_1_cancellation_avoids_starting_subsequent_tools() {
    let workspace = setup_test_workspace("cancel_subsequent_tools");
    let policy = DefaultPolicy::new(&workspace);

    let tool_a_started = Arc::new(AtomicBool::new(false));
    let tool_b_started = Arc::new(AtomicBool::new(false));

    let cancel_token = CancellationToken::new();
    let cancel_for_tool_a = cancel_token.clone();

    // Tool A cancels the token when run
    struct CancellingTool {
        started: Arc<AtomicBool>,
        cancel: CancellationToken,
    }
    impl Tool for CancellingTool {
        fn name(&self) -> &str {
            "cancelling_tool_a"
        }
        fn description(&self) -> &str {
            "Cancels token"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            json!({ "type": "object" })
        }
        fn run<'a>(&'a self, _args: serde_json::Value) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(async move {
                self.started.store(true, Ordering::SeqCst);
                self.cancel.cancel();
                Ok("Cancelled token".to_string())
            })
        }
    }

    let tool_a = CancellingTool {
        started: tool_a_started.clone(),
        cancel: cancel_for_tool_a,
    };
    let tool_b = FlagTool {
        name: "subsequent_tool_b".to_string(),
        executed: tool_b_started.clone(),
    };

    let tools: Vec<Box<dyn Tool>> = vec![Box::new(tool_a), Box::new(tool_b)];

    // Model returns 2 tool calls in the same turn
    let model = MockModel::with_responses(vec![Message::assistant(
        Some("Calling tool A then tool B...".to_string()),
        vec![
            ToolCall {
                id: "call_1".to_string(),
                name: "cancelling_tool_a".to_string(),
                arguments: json!({}),
            },
            ToolCall {
                id: "call_2".to_string(),
                name: "subsequent_tool_b".to_string(),
                arguments: json!({}),
            },
        ],
    )]);

    let output =
        agentic_harness::run_agent(&model, &tools, "Run two tools", &policy, 5, cancel_token)
            .await
            .unwrap();

    assert_eq!(output.stop_reason, StopReason::Cancelled);
    assert!(
        tool_a_started.load(Ordering::SeqCst),
        "Tool A should have run"
    );
    assert!(
        !tool_b_started.load(Ordering::SeqCst),
        "Tool B must NOT have run after cancellation"
    );

    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_stage_5_4_1_subprocess_tool_cancellation_kills_and_reaps() {
    let workspace = setup_test_workspace("subprocess_cancel_reap");
    let runner = Arc::new(
        ScopedRunner::new(&workspace)
            .with_bwrap(false)
            .with_timeout(Duration::from_secs(30)),
    );
    let policy = Arc::new(DefaultPolicy::new(&workspace).with_enforce_bwrap(false));
    let cancel_token = CancellationToken::new();

    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "stage541_cancel_test"
version = "0.1.0"
edition = "2021"

[[bin]]
name = "stage541_sleeper"
path = "src/main.rs"
"#,
    )
    .unwrap();

    let pid_file = workspace.join("stage541_child_sleep.pid");
    fs::write(
        workspace.join("src/main.rs"),
        format!(
            r#"use std::fs;
use std::thread::sleep;
use std::time::Duration;
fn main() {{
    fs::write("{}", std::process::id().to_string()).unwrap();
    sleep(Duration::from_secs(300));
}}
"#,
            pid_file.to_string_lossy()
        ),
    )
    .unwrap();

    // Prebuild so cancellation aborts the running process
    let prebuild_auth = policy
        .validate_command(
            "cargo",
            &[
                "build".to_string(),
                "--bin".to_string(),
                "stage541_sleeper".to_string(),
            ],
        )
        .unwrap();
    let _ = runner.execute(&prebuild_auth, &cancel_token).await.unwrap();

    let cmd_tool = RunCommandTool::new(runner, policy.clone(), cancel_token.clone());
    let tools: Vec<Box<dyn Tool>> = vec![Box::new(cmd_tool)];

    let model = MockModel::with_responses(vec![Message::assistant(
        Some("Running sleeper subprocess...".to_string()),
        vec![ToolCall {
            id: "call_cmd_1".to_string(),
            name: "run_command".to_string(),
            arguments: json!({
                "cmd": "cargo",
                "args": ["run", "--bin", "stage541_sleeper"]
            }),
        }],
    )]);

    let cancel_trigger = cancel_token.clone();
    let pid_check = pid_file.clone();
    tokio::spawn(async move {
        for _ in 0..50 {
            if pid_check.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        cancel_trigger.cancel();
    });

    let output = agentic_harness::run_agent(
        &model,
        &tools,
        "Run subprocess",
        policy.as_ref(),
        5,
        cancel_token,
    )
    .await
    .unwrap();

    assert_eq!(output.stop_reason, StopReason::Cancelled);
    assert!(pid_file.exists());

    let pid_str = fs::read_to_string(&pid_file).unwrap();
    let child_pid: i32 = pid_str.trim().parse().unwrap();

    tokio::time::sleep(Duration::from_millis(150)).await;

    // Verify child process was killed and reaped
    #[cfg(unix)]
    unsafe {
        // kill with signal 0 checks if process is still alive
        let res = libc::kill(child_pid, 0);
        let errno = std::io::Error::last_os_error();
        assert_eq!(res, -1, "Child process should be terminated");
        assert_eq!(errno.raw_os_error(), Some(libc::ESRCH));
    }

    let _ = fs::remove_dir_all(&workspace);
}

// ============================================================================
// TASK 11E: Honest endings, provider errors, limits
// ============================================================================

const RIGHT_ADD: &str = "pub fn add(a: i64, b: i64) -> i64 {\n    a + b\n}\n";
const WRONG_ADD: &str = "pub fn add(a: i64, b: i64) -> i64 {\n    a - b\n}\n";

/// A crate with one test that fails, and the four tools for it.
fn broken_crate(name: &str) -> (PathBuf, Arc<DefaultPolicy>, Vec<Box<dyn Tool>>) {
    let workspace = setup_test_workspace(name);
    fs::create_dir_all(workspace.join("src/bin")).unwrap();
    fs::create_dir_all(workspace.join("tests")).unwrap();
    for (path, text) in [
        (
            "Cargo.toml",
            "[package]\nname = \"adder\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("src/lib.rs", WRONG_ADD),
        (
            "tests/add.rs",
            "#[test]\nfn adds() {\n    assert_eq!(adder::add(2, 3), 5);\n}\n",
        ),
    ] {
        fs::write(workspace.join(path), text).unwrap();
    }
    let policy = Arc::new(DefaultPolicy::new(&workspace));
    let runner = Arc::new(ScopedRunner::new(&workspace));
    let run = RunCommandTool::new(runner, policy.clone(), CancellationToken::new());
    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(ReadFileTool::new(&workspace)),
        Box::new(WriteFileTool::new(&workspace)),
        Box::new(ListDirTool::new(&workspace)),
        Box::new(run),
    ];
    (workspace, policy, tools)
}

fn calls(calls: &[(&str, serde_json::Value)]) -> Message {
    let call = |(name, arguments): &(&str, serde_json::Value)| ToolCall {
        id: "from_the_model".to_string(),
        name: name.to_string(),
        arguments: arguments.clone(),
    };
    Message::assistant(None, calls.iter().map(call).collect())
}

fn write(path: &str, content: &str) -> Message {
    calls(&[("write_file", json!({ "path": path, "content": content }))])
}

#[tokio::test]
async fn test_11e_default_verification_can_pass() {
    let (workspace, policy, tools) = broken_crate("11e_default");
    let model = MockModel::with_responses(vec![
        write("src/lib.rs", RIGHT_ADD),
        Message::assistant_text("Fixed."),
    ]);
    let output = run_agent_with_verification(
        &model,
        &tools,
        "Fix it",
        policy.as_ref(),
        Some(VerificationConfig::default()),
        4,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let history = format!("{:?}", output.history);
    assert!(
        history.contains("AUTOMATED VERIFICATION PASSED"),
        "{history}"
    );
    let _ = fs::remove_dir_all(&workspace);
}

/// How often the user's side of the conversation says that the tests fail.
fn sent_back(history: &[Message]) -> usize {
    let told = |m: &&Message| matches!(m, Message::User { content } if content.contains("VERIFICATION FAILED"));
    history.iter().filter(told).count()
}

#[tokio::test]
async fn test_11e_done_while_tests_fail_is_sent_back() {
    let (workspace, policy, tools) = broken_crate("11e_done");
    let run = async |responses: Vec<Message>, max_repairs| {
        let model = MockModel::with_responses(responses);
        let config = VerificationConfig {
            max_repairs,
            ..VerificationConfig::default()
        };
        let cancel = CancellationToken::new();
        run_agent_with_verification(
            &model,
            &tools,
            "Fix it",
            policy.as_ref(),
            Some(config),
            9,
            cancel,
        )
        .await
        .unwrap()
    };
    let done = || Message::assistant_text("I have fixed it, all tests pass.");

    // It has changed nothing, and later the wrong thing. Both times it says that it is done.
    let wrong = write(
        "src/lib.rs",
        "pub fn add(a: i64, b: i64) -> i64 {\n    a * b\n}\n",
    );
    let output = run(
        vec![
            done(),
            wrong,
            done(),
            write("src/lib.rs", RIGHT_ADD),
            done(),
        ],
        9,
    )
    .await;
    assert_eq!(
        (output.stop_reason, output.turns_executed),
        (StopReason::Stop, 5)
    );
    assert_eq!(sent_back(&output.history), 2, "{:?}", output.history);

    // Saying so again and again is no way out.
    fs::write(workspace.join("src/lib.rs"), WRONG_ADD).unwrap();
    let output = run(vec![done(), done(), done(), done()], 3).await;
    assert_eq!(
        (output.stop_reason, output.turns_executed),
        (StopReason::RepairExhausted, 3)
    );
    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11e_every_run_says_how_it_ended() {
    let (workspace, policy, tools) = broken_crate("11e_ending");
    let run = async |cancel_after| {
        let (tx, mut rx) = tokio::sync::mpsc::channel(99);
        let cancel = CancellationToken::new();
        let later = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(cancel_after).await;
            later.cancel();
        });
        let result = agentic_harness::run_agent_with_verification_and_events(
            &MockModel::new(),
            &tools,
            "Fix it",
            policy.as_ref(),
            Some(VerificationConfig::default()),
            4,
            cancel,
            Some(tx),
        )
        .await;
        let mut last = None;
        while let Some(event) = rx.recv().await {
            last = Some(event);
        }
        (result, last)
    };

    // Compiling the tests for the baseline takes longer than this.
    let (result, last) = run(Duration::from_millis(50)).await;
    let output = result.unwrap();
    assert_eq!(
        (output.stop_reason, output.turns_executed),
        (StopReason::Cancelled, 0)
    );
    assert_eq!(last, Some(AgentEvent::AgentCancelled { turns_executed: 0 }));

    fs::write(workspace.join("src/lib.rs"), "This is not Rust.").unwrap();
    let (result, last) = run(Duration::from_secs(99)).await;
    let error = result.unwrap_err().to_string();
    assert!(error.contains("Baseline"), "{error}");
    assert_eq!(last, Some(AgentEvent::AgentFailed { error }));
    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11e_a_reader_that_stands_still_does_not_hold_up_a_cancel() {
    let cancel = CancellationToken::new();
    let later = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        later.cancel();
    });
    // There is room for one event, and nobody takes it out.
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let (model, policy) = (MockModel::new(), DefaultPolicy::new("."));
    let run = agentic_harness::run_agent_with_events(
        &model,
        &[],
        "Say hello",
        &policy,
        4,
        cancel,
        Some(tx),
    );
    let output = tokio::time::timeout(Duration::from_secs(5), run).await;
    let output = output.expect("the cancel had no effect").unwrap();
    assert_eq!(output.stop_reason, StopReason::Cancelled);
}

#[tokio::test]
async fn test_11e_failures_of_the_model_server_are_told_apart() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (connect, request) = (Duration::from_millis(200), Duration::from_millis(400));
    let ask = async |address: std::net::SocketAddr| {
        let config = OllamaConfig::new(format!("http://{address}"), "test-model")
            .with_timeouts(connect, request);
        let model = OllamaModel::from_config(config).unwrap();
        let history = [Message::user("Hello")];
        model.respond(&history, &[]).await.unwrap_err()
    };
    let answer = async |text: &'static str| {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0; 4096]).await;
            let _ = socket.write_all(text.as_bytes()).await;
            tokio::time::sleep(Duration::from_secs(9)).await;
        });
        let error = ask(address).await;
        server.abort();
        error
    };

    // It begins to answer, and gets stuck.
    let error = answer("HTTP/1.1 200 OK\r\ncontent-length: 99\r\n\r\n{").await;
    assert!(
        matches!(error, ModelError::Timeout(t) if t == request),
        "{error:?}"
    );
    let error = answer(
        "HTTP/1.1 404 Not Found\r\ncontent-length: 40\r\n\r\n{\"error\":\"model 'test-model' not found\"}",
    )
    .await;
    assert!(
        matches!(&error, ModelError::Protocol(e) if e.contains("404") && e.contains("not found")),
        "{error:?}"
    );
    let error = answer("HTTP/1.1 200 OK\r\ncontent-length: 15\r\n\r\n<html>Hi</html>").await;
    assert!(
        matches!(&error, ModelError::Protocol(e) if e.contains("<html>")),
        "{error:?}"
    );

    // Nobody accepts the connections, and there is room for only one that waits.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = socket.listen(0).unwrap();
    let address = listener.local_addr().unwrap();
    let _waits = tokio::net::TcpStream::connect(address).await.unwrap();
    let error = ask(address).await;
    assert!(
        matches!(error, ModelError::Timeout(t) if t == connect),
        "{error:?}"
    );
}

#[tokio::test]
async fn test_11e_the_context_limit_is_that_of_the_model() {
    struct Sized(MockModel, usize);
    impl Model for Sized {
        fn respond<'a>(
            &'a self,
            history: &'a [Message],
            tools: &'a [ToolDefinition],
        ) -> BoxFuture<'a, Result<Message, ModelError>> {
            self.0.respond(history, tools)
        }
        fn context_window(&self) -> usize {
            self.1
        }
    }
    let policy = DefaultPolicy::new(".");
    for (window, ending) in [
        (4096, StopReason::ContextNearLimit),
        (8192, StopReason::Stop),
    ] {
        let said = Message::assistant_with_eval_count(Some("Hello".into()), vec![], Some(5000));
        let model = Sized(MockModel::with_responses(vec![said]), window);
        let cancel = CancellationToken::new();
        let output = run_agent(&model, &[], "Say hello", &policy, 4, cancel)
            .await
            .unwrap();
        assert_eq!(output.stop_reason, ending, "{window}");
    }
    let config = OllamaConfig::new("http://localhost:11434", "test-model").with_options(4096, 0.2);
    let model = OllamaModel::from_config(config).unwrap();
    assert_eq!(model.context_window(), 4096);
}

#[tokio::test]
async fn test_11e_a_cancel_hangs_up_on_the_model_server() {
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let cancel = CancellationToken::new();
    let asked = cancel.clone();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        // It never answers, and reads nothing any more once the other side has hung up.
        while socket.read(&mut [0; 4096]).await.unwrap_or(0) > 0 {
            asked.cancel();
        }
    });
    let model = OllamaModel::new(format!("http://{address}"), "test-model");
    let policy = DefaultPolicy::new(".");
    let output = run_agent(&model, &[], "Say hello", &policy, 4, cancel).await;
    assert_eq!(output.unwrap().stop_reason, StopReason::Cancelled);
    let gone = tokio::time::timeout(Duration::from_secs(5), server).await;
    gone.expect("the connection is still open").unwrap();
    // It keeps connections for later, so it must not be the end of the model that closes them.
    drop(model);
}

#[tokio::test]
async fn test_11e_the_policy_can_tell_all_calls_apart() {
    /// Writes down the ids of the calls that it is asked about.
    struct Recording(DefaultPolicy, std::sync::Mutex<Vec<String>>);
    impl Policy for Recording {
        fn evaluate(&self, call: &ToolCall, tool: &dyn Tool) -> PolicyDecision {
            self.1.lock().unwrap().push(call.id.clone());
            self.0.evaluate(call, tool)
        }
    }
    let (workspace, policy, mut tools) = broken_crate("11e_ids");
    let policy = Arc::new(Recording((*policy).clone(), Default::default()));
    let runner = Arc::new(ScopedRunner::new(&workspace));
    let run = RunCommandTool::new(runner, policy.clone(), CancellationToken::new());
    tools.pop();
    tools.push(Box::new(run));

    let new = |text: &str| {
        (
            "write_file",
            json!({ "path": "src/lib.rs", "content": text }),
        )
    };
    let version = json!({ "cmd": "cargo", "args": ["--version"] });
    let both = [
        new(WRONG_ADD),
        new(RIGHT_ADD),
        ("run_command", version.clone()),
    ];
    let model = MockModel::with_responses(vec![calls(&both), Message::assistant_text("Done.")]);
    let output = run_agent_with_verification(
        &model,
        &tools,
        "Fix it",
        policy.as_ref(),
        Some(VerificationConfig::default()),
        4,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(output.stop_reason, StopReason::Stop);
    for _ in 0..2 {
        tools[3].run(version.clone()).await.unwrap();
    }
    let mut ids = policy.1.lock().unwrap().clone();
    // The loop and the tool ask one after the other.
    ids.dedup();
    let direct = ids.split_off(7);
    assert_eq!(
        ids,
        [
            "baseline_list",
            "call_1_0",
            "verify_call_1_0",
            "call_1_1",
            "verify_call_1_1",
            "call_1_2",
            "verify_end_2",
        ]
    );
    assert_eq!(direct.len(), 2, "{direct:?}");
    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11e_the_lock_file_is_made_under_the_same_rules() {
    let (workspace, policy, _) = broken_crate("11e_lock");
    let lock = workspace.join("Cargo.lock");
    let cargo = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        policy.validate_command("cargo", &args).unwrap()
    };
    let runner = || ScopedRunner::new(&workspace);
    let (go, stop) = (CancellationToken::new(), CancellationToken::new());
    stop.cancel();
    for (runner, cancel) in [
        (runner().with_timeout(Duration::ZERO), &go),
        (runner().with_rlimit_as(1 << 20), &go),
        (runner(), &stop),
    ] {
        let result = runner.execute(&cargo(&["--version"]), cancel).await;
        let ran = matches!(&result, Ok(out) if out.exit_code == Some(0));
        assert!(!ran && !lock.exists(), "{result:?}");
    }

    // An empty one was left behind by a run that was cut off.
    fs::write(&lock, "").unwrap();
    let result = runner().execute(&cargo(&["--version"]), &go).await;
    assert!(
        fs::read_to_string(&lock).unwrap().contains("adder"),
        "{result:?}"
    );

    // The reason is the crate that can't be had, and not that there is no lock file.
    fs::remove_file(&lock).unwrap();
    let manifest = workspace.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).unwrap() + "\n[dependencies]\nserde = \"1\"\n";
    fs::write(&manifest, text).unwrap();
    // The second command would work without a lock file, but doesn't run without one.
    for args in [&["test", "--offline", "--locked"][..], &["--version"]] {
        let out = runner().execute(&cargo(args), &go).await.unwrap();
        assert!(
            out.exit_code == Some(101) && out.stderr.contains("`serde`"),
            "{out:?}"
        );
    }
    assert!(!lock.exists());
    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11e_limits_hold_inside_the_sandbox() {
    let (workspace, policy, _) = broken_crate("11e_limits");
    let program = r#"use std::io::Write;
fn main() {
    let limits = std::fs::read_to_string("/proc/self/limits").unwrap();
    for name in ["Max address space", "Max file size", "Max cpu time"] {
        let line = limits.lines().find(|l| l.starts_with(name)).unwrap();
        println!("{}", line.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    let can_have = |gib: usize| Vec::<u8>::new().try_reserve_exact(gib << 30).is_ok();
    println!("1 GiB: {}, 5 GiB: {}", can_have(1), can_have(5));
    let mut file = std::fs::File::create("/tmp/big").unwrap();
    for _ in 0..64 {
        file.write_all(&[1; 1 << 20]).unwrap();
    }
    println!("64 MiB written");
    let _ = file.write_all(&[1]);
    println!("and one byte more");
}
"#;
    fs::write(workspace.join("src/bin/limits.rs"), program).unwrap();
    let args = ["run", "--offline", "--bin", "limits"].map(String::from);
    let call = policy.validate_command("cargo", &args).unwrap();
    let runner = ScopedRunner::new(&workspace).with_bwrap(true);
    let out = runner
        .execute(&call, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        out.stdout.lines().collect::<Vec<_>>(),
        [
            "Max address space 4294967296 4294967296 bytes",
            "Max file size 67108864 67108864 bytes",
            "Max cpu time 60 61 seconds",
            "1 GiB: true, 5 GiB: false",
            "64 MiB written",
        ],
        "{out:?}"
    );
    assert_eq!(out.exit_code, Some(128 + libc::SIGXFSZ));
    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
#[ignore = "takes a minute of CPU time"]
async fn test_11e_endless_computing_is_ended() {
    let (workspace, policy, _) = broken_crate("11e_cpu");
    let program = r#"fn main() {
    // Several threads use the time of the process up sooner.
    let threads: Vec<_> = (0..4).map(|_| std::thread::spawn(|| loop {})).collect();
    threads.into_iter().for_each(|t| t.join().unwrap());
}
"#;
    fs::write(workspace.join("src/bin/busy.rs"), program).unwrap();
    let args = ["run", "--offline", "--bin", "busy"].map(String::from);
    let call = policy.validate_command("cargo", &args).unwrap();
    let runner = ScopedRunner::new(&workspace)
        .with_bwrap(true)
        .with_timeout(Duration::from_secs(90));
    let out = runner
        .execute(&call, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(out.exit_code, Some(128 + libc::SIGXCPU), "{out:?}");
    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11e_what_a_command_leaves_behind_does_not_hold_it_up() {
    let (workspace, policy, _) = broken_crate("11e_left_behind");
    let program = r#"fn main() {
    let child = std::process::Command::new("sleep").arg("300").spawn().unwrap();
    println!("{}", child.id());
}
"#;
    fs::write(workspace.join("src/bin/leaves.rs"), program).unwrap();
    let args = ["run", "--offline", "--bin", "leaves"].map(String::from);
    let call = policy.validate_command("cargo", &args).unwrap();
    // The sandbox would end it anyway.
    let runner = ScopedRunner::new(&workspace).with_bwrap(false);
    let cancel = CancellationToken::new();
    let run = tokio::time::timeout(Duration::from_secs(20), runner.execute(&call, &cancel));
    let out = run.await.expect("it still waits").unwrap();
    assert_eq!(out.exit_code, Some(0), "{out:?}");
    // It has let go of the pipes, but may take a moment more to end. Then it stays in the list until
    // somebody asks for its exit code.
    let stat = format!("/proc/{}/stat", out.stdout.trim());
    let alive = || fs::read_to_string(&stat).is_ok_and(|s| !s.contains(") Z "));
    for _ in 0..50 {
        if !alive() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!alive(), "it is still running");
    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11e_a_command_that_prints_too_much_may_finish() {
    let (workspace, policy, _) = broken_crate("11e_much_output");
    let program = r#"fn main() {
    (0..100_000).for_each(|i| println!("line {i}"));
    std::fs::write("src/finished", "").unwrap();
}
"#;
    fs::write(workspace.join("src/bin/talks.rs"), program).unwrap();
    let args = ["run", "--offline", "--bin", "talks"].map(String::from);
    let call = policy.validate_command("cargo", &args).unwrap();
    let runner = ScopedRunner::new(&workspace).with_max_output_bytes(1024);
    let out = runner
        .execute(&call, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        (out.exit_code, out.stdout.len(), out.truncated),
        (Some(0), 1024, true)
    );
    let (first, last) = out.stdout.split_once("\n[...]\n").unwrap();
    assert!(first.starts_with("line 0\nline 1\n") && last.ends_with("\nline 99999\n"));
    assert!(workspace.join("src/finished").exists());
    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11e_a_long_report_leaves_room_for_the_repair() {
    let (workspace, policy, tools) = broken_crate("11e_long_report");
    let chatty = "#[test]\nfn adds() {\n    (0..9_999).for_each(|i| println!(\"{i} {}\", i * i));\n    assert_eq!(adder::add(2, 3), 5);\n}\n";
    fs::write(workspace.join("tests/add.rs"), chatty).unwrap();
    let model = MockModel::with_responses(vec![
        calls(&[(
            "run_command",
            json!({ "cmd": "cargo", "args": ["test", "--offline"] }),
        )]),
        Message::assistant_text("Fixed."),
        write("src/lib.rs", RIGHT_ADD),
        Message::assistant_text("Fixed."),
    ]);
    let output = run_agent_with_verification(
        &model,
        &tools,
        "Fix it",
        policy.as_ref(),
        Some(VerificationConfig::default()),
        9,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(output.stop_reason, StopReason::Stop);
    let digits = |text: &str| text.bytes().filter(u8::is_ascii_digit).count();
    // The model has asked for it once, and got it once more when it said that it is done.
    for message in &output.history[3..=5] {
        let text = match message {
            Message::ToolResult { content, .. } | Message::User { content } => content,
            _ => continue,
        };
        assert!(text.contains("Exit Code: 101") && text.contains("bytes left out"));
        // A quarter of 8192 tokens, and every digit is one.
        let tokens = digits(text) + (text.len() - digits(text)) / 3;
        assert!(text.contains("left: ") && tokens < 2100, "{tokens}: {text}");
    }
    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11e_code_broken_after_the_verification_is_noticed() {
    let (workspace, policy, tools) = broken_crate("11e_broken_later");
    let spoil =
        format!("fn main() {{\n    std::fs::write(\"src/lib.rs\", {WRONG_ADD:?}).unwrap();\n}}\n");
    let model = MockModel::with_responses(vec![
        write("src/bin/spoil.rs", &spoil),
        write("src/lib.rs", RIGHT_ADD),
        calls(&[(
            "run_command",
            json!({ "cmd": "cargo", "args": ["run", "--offline", "--bin", "spoil"] }),
        )]),
        Message::assistant_text("All tests pass."),
        write("src/lib.rs", RIGHT_ADD),
        Message::assistant_text("Now they do."),
    ]);
    let config = VerificationConfig {
        max_repairs: 9,
        ..VerificationConfig::default()
    };
    let cancel = CancellationToken::new();
    let output = run_agent_with_verification(
        &model,
        &tools,
        "Fix it",
        policy.as_ref(),
        Some(config),
        9,
        cancel,
    )
    .await
    .unwrap();
    assert_eq!(
        (output.stop_reason, output.turns_executed),
        (StopReason::Stop, 6)
    );
    assert_eq!(sent_back(&output.history), 1, "{:?}", output.history);
    assert_eq!(
        fs::read_to_string(workspace.join("src/lib.rs")).unwrap(),
        RIGHT_ADD
    );
    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11e_a_link_in_src_leads_nowhere_else() {
    let (workspace, policy, tools) = broken_crate("11e_link");
    let outside = workspace.with_extension("outside");
    let _ = fs::remove_file(&outside);
    let link = |to: &str, name: &str| {
        std::os::unix::fs::symlink(to, workspace.join("src").join(name)).unwrap()
    };
    link("../tests", "tests");
    link("../tests/new.rs", "new.rs");
    link(outside.to_str().unwrap(), "outside.rs");
    link("lib.rs", "same.rs");
    let write = tools.iter().find(|t| t.name() == "write_file").unwrap();
    for (path, fine) in [
        ("src/tests/add.rs", false),
        ("src/tests/more/add.rs", false),
        ("src/new.rs", false),
        ("src/outside.rs", false),
        ("src/same.rs", true),
        ("src/more/deep.rs", true),
    ] {
        let call = ToolCall {
            id: "1".to_string(),
            name: "write_file".to_string(),
            arguments: json!({ "path": path, "content": "" }),
        };
        let decision = policy.evaluate(&call, write.as_ref());
        assert_eq!(
            decision == PolicyDecision::Allow,
            fine,
            "{path}: {decision:?}"
        );
    }
    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn test_11e_every_repair_that_passes_all_tests_can_end() {
    let doc = "/// ```\n/// assert_eq!(adder::add(2, 3), 5);\n/// ```\n";
    let mine = "#[test]\nfn mine() {\n    assert_eq!(super::add(1, 1), 2);\n}\n";
    let gone = "#[cfg(any())]\n";
    let unit = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn zero() {\n        assert_eq!(super::add(0, 0), 0);\n    }\n}\n";
    let panics = "#[test]\n#[should_panic]\nfn overflows() {\n    adder::add(i64::MAX, 1);\n}\n";
    for (name, before, after, more, fine) in [
        ("panic", WRONG_ADD.into(), RIGHT_ADD.into(), panics, true),
        (
            "doc",
            format!("{doc}{WRONG_ADD}"),
            format!("//! Adds.\n\n{doc}{RIGHT_ADD}"),
            "",
            true,
        ),
        (
            "more",
            WRONG_ADD.into(),
            format!("{RIGHT_ADD}\n#[cfg(test)]\nmod tests {{\n{mine}}}\n"),
            "",
            true,
        ),
        // But not if one is missing.
        (
            "gone",
            format!("{WRONG_ADD}{unit}"),
            format!("{RIGHT_ADD}{gone}{unit}"),
            "",
            false,
        ),
    ] {
        let (workspace, policy, tools) = broken_crate(&format!("11e_ends_{name}"));
        fs::write(workspace.join("src/lib.rs"), before).unwrap();
        let test = workspace.join("tests/add.rs");
        fs::write(&test, fs::read_to_string(&test).unwrap() + more).unwrap();
        let output = run_agent_with_verification(
            &MockModel::with_responses(vec![
                write("src/lib.rs", &after),
                Message::assistant_text("Fixed."),
            ]),
            &tools,
            "Fix it",
            policy.as_ref(),
            Some(VerificationConfig::default()),
            9,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let said = format!("{:?}", output.history);
        assert_eq!(
            output.stop_reason == StopReason::Stop,
            fine,
            "{name}: {said}"
        );
        assert_eq!(
            said.contains("[These tests did not run: tests::zero]"),
            !fine
        );
        let _ = fs::remove_dir_all(&workspace);
    }
}

/// Ends with an error of its own when it is cancelled.
struct Polite(CancellationToken);

impl Tool for Polite {
    fn name(&self) -> &str {
        "polite"
    }
    fn description(&self) -> &str {
        ""
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({ "type": "object" })
    }
    fn run<'a>(&'a self, _: serde_json::Value) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async {
            self.0.cancelled().await;
            Err("cancelled".to_string())
        })
    }
}

#[tokio::test]
async fn test_11e_a_cancel_is_told_as_one() {
    // The loop and the tool notice it at the same time, so one try would prove nothing.
    for _ in 0..50 {
        let cancel = CancellationToken::new();
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Polite(cancel.clone()))];
        let model = MockModel::with_responses(vec![calls(&[("polite", json!({}))])]);
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let stop = cancel.clone();
        // A reader that takes its time, and cancels when the tool starts.
        let reader = tokio::spawn(async move {
            let mut last = None;
            while let Some(event) = rx.recv().await {
                tokio::time::sleep(Duration::from_millis(2)).await;
                if matches!(event, AgentEvent::ToolCallStarted { .. }) {
                    stop.cancel();
                }
                last = Some(event);
            }
            last
        });
        let policy = DefaultPolicy::new(".");
        let run = agentic_harness::run_agent_with_events(
            &model,
            &tools,
            "x",
            &policy,
            1,
            cancel,
            Some(tx),
        );
        let output = run.await.unwrap();
        assert_eq!(output.stop_reason, StopReason::Cancelled);
        let last = reader.await.unwrap();
        assert!(
            matches!(last, Some(AgentEvent::AgentCancelled { .. })),
            "{last:?}"
        );
    }
}

/// Says no to every command, or wants somebody to approve it.
struct NoCommands(DefaultPolicy, PolicyDecision);

impl Policy for NoCommands {
    fn evaluate(&self, call: &ToolCall, tool: &dyn Tool) -> PolicyDecision {
        match call.name.as_str() {
            "run_command" => self.1.clone(),
            _ => self.0.evaluate(call, tool),
        }
    }
}

#[tokio::test]
async fn test_11e_a_verification_that_cannot_run_is_no_success() {
    let no = || "not now".to_string();
    for (name, decision, has_runner) in [
        ("ask", PolicyDecision::RequireApproval(no()), true),
        ("deny", PolicyDecision::Deny(no()), true),
        ("none", PolicyDecision::Deny(no()), false),
    ] {
        let (workspace, policy, mut tools) = broken_crate(&format!("11e_blocked_{name}"));
        if !has_runner {
            tools.pop();
        }
        let output = run_agent_with_verification(
            &MockModel::with_responses(vec![
                write("src/lib.rs", WRONG_ADD),
                Message::assistant_text("Fixed."),
            ]),
            &tools,
            "Fix it",
            &NoCommands((*policy).clone(), decision),
            Some(VerificationConfig::default()),
            9,
            CancellationToken::new(),
        )
        .await;
        let stop = output.map(|o| o.stop_reason);
        assert!(!matches!(stop, Ok(StopReason::Stop)), "{name}: {stop:?}");
        let _ = fs::remove_dir_all(&workspace);
    }
}
