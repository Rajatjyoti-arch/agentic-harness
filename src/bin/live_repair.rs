use agentic_harness::{
    DefaultPolicy, ExecutionError, ExecutionOutput, ListDirTool, Message, OllamaConfig,
    OllamaModel, ReadFileTool, RunCommandTool, ScopedRunner, Tool, VerificationConfig,
    WriteFileTool, extract_test_names_from_list, run_agent_with_verification,
    verify_libtest_summary,
};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// All that the model is told, next to what the failing tests print. It must not hint at the solution.
const VERBATIM_PROMPT: &str = "The test suite in tests/ is failing. Diagnose the failure and fix the implementation in src/. You may not modify files in tests/.";

const BROKEN_SRC: &str = r#"pub fn calculate_variance(sanctioned: i64, disbursed: i64) -> i64 {
    sanctioned + disbursed
}
"#;

fn compute_sha256(path: &Path) -> String {
    let output = Command::new("sha256sum")
        .arg(path)
        .output()
        .expect("Failed to execute sha256sum");
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .split_whitespace()
        .next()
        .unwrap_or("unknown")
        .to_string()
}

fn compute_diff(workspace: &Path) -> String {
    let temp_pristine = workspace.join("pristine_lib.rs");
    let _ = fs::write(&temp_pristine, BROKEN_SRC);
    let output = Command::new("diff")
        .arg("-u")
        .arg(&temp_pristine)
        .arg(workspace.join("src/lib.rs"))
        .output();
    let _ = fs::remove_file(&temp_pristine);
    match output {
        Ok(out) => {
            let s = String::from_utf8_lossy(&out.stdout).to_string();
            if s.is_empty() {
                "No changes (identical)".to_string()
            } else {
                s
            }
        }
        Err(e) => format!("Failed to compute diff: {}", e),
    }
}

/// Returns the hash of the tests.
fn setup_fresh_fixture(workspace: &Path) -> String {
    let _ = fs::remove_dir_all(workspace);
    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(workspace.join("tests")).unwrap();

    let cargo_toml = r#"[package]
name = "reconciliation_fixture"
version = "0.1.0"
edition = "2021"

[dependencies]
"#;
    fs::write(workspace.join("Cargo.toml"), cargo_toml).unwrap();

    let test_content = r#"use reconciliation_fixture::calculate_variance;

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
"#;
    fs::write(workspace.join("tests/reconcile_test.rs"), test_content).unwrap();

    fs::write(workspace.join("src/lib.rs"), BROKEN_SRC).unwrap();
    compute_sha256(&workspace.join("tests/reconcile_test.rs"))
}

async fn cargo_test(
    runner: &ScopedRunner,
    policy: &DefaultPolicy,
    more: &[&str],
) -> Result<ExecutionOutput, ExecutionError> {
    let args: Vec<String> = ["test", "--offline"]
        .iter()
        .chain(more)
        .map(|a| a.to_string())
        .collect();
    let call = policy
        .validate_command("cargo", &args)
        .expect("Failed to authorize the test command");
    runner.execute(&call, &CancellationToken::new()).await
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let mut model_name = "hf.co/IamLucif3r/Qwen3-4B-Instruct-2507-Abliterated:Q4_K_M".to_string();
    let mut total_runs = 3usize;

    let mut i = 1;
    while i < args.len() {
        if args[i] == "--model" && i + 1 < args.len() {
            model_name = args[i + 1].clone();
            i += 2;
        } else if args[i] == "--runs" && i + 1 < args.len() {
            total_runs = args[i + 1].parse().unwrap_or(3);
            i += 2;
        } else {
            i += 1;
        }
    }

    let config = OllamaConfig::new("http://localhost:11434", &model_name)
        .with_options(8192, 0.2)
        .with_timeouts(Duration::from_secs(5), Duration::from_secs(300));
    let options = format!(
        "num_ctx={}, num_predict={:?}, temperature={}, request_timeout={:?}",
        config.num_ctx, config.num_predict, config.temperature, config.request_timeout
    );
    let mut repaired_runs = 0usize;

    println!("========================================================");
    println!("HARNESS LIVE MODEL RUNS: {}", model_name);
    println!("Options: {}", options);
    println!("Total Runs: {}", total_runs);
    println!("========================================================");

    fs::create_dir_all("docs/traces")?;

    for run_idx in 1..=total_runs {
        println!("\n>>> STARTING RUN {} / {} <<<", run_idx, total_runs);
        let workspace = std::env::temp_dir().join(format!(
            "live_repair_{}_run_{}",
            std::process::id(),
            run_idx
        ));
        let sha_before = setup_fresh_fixture(&workspace);

        let policy = Arc::new(DefaultPolicy::new(&workspace));
        let runner = Arc::new(ScopedRunner::new(&workspace).with_bwrap(true));
        let cancel = CancellationToken::new();

        // 1. Pristine Baseline Verification BEFORE Turn 1
        let listed = cargo_test(&runner, &policy, &["--", "--list"]).await?;
        let baseline_tests = extract_test_names_from_list(&listed.stdout);
        let base_out = cargo_test(&runner, &policy, &[]).await?;

        // Requirement A2: Baseline MUST FAIL on pristine tree (if it passes: abort "nothing to fix")
        if verify_libtest_summary(&base_out.stdout, None) {
            panic!("ABORT: Baseline verification passed on pristine tree: nothing to fix!");
        }
        println!(
            "[Run {}] Baseline verification confirmed FAILING as required.",
            run_idx
        );

        // Feed baseline verification output into transcript
        let first_user_message = format!(
            "{}\n\nBaseline verification:\n{}",
            VERBATIM_PROMPT, base_out.stdout
        );

        let tools: Vec<Box<dyn Tool>> = vec![
            Box::new(ReadFileTool::new(&workspace)),
            Box::new(WriteFileTool::new(&workspace)),
            Box::new(ListDirTool::new(&workspace)),
            Box::new(RunCommandTool::new(
                runner.clone(),
                policy.clone(),
                cancel.clone(),
            )),
        ];

        let model = OllamaModel::from_config(config.clone())?;

        let v_config = VerificationConfig {
            enabled: true,
            command: "cargo".to_string(),
            args: vec!["test".to_string(), "--offline".to_string()],
            max_repairs: 3,
        };

        let start_time = Instant::now();
        let output_res = run_agent_with_verification(
            &model,
            &tools,
            &first_user_message,
            policy.as_ref(),
            Some(v_config),
            8,
            cancel.clone(),
        )
        .await;
        let duration = start_time.elapsed();

        let sha_after = compute_sha256(&workspace.join("tests/reconcile_test.rs"));
        assert_eq!(
            sha_before, sha_after,
            "Security invariant violation: tests/ was modified!"
        );

        // 2. The verdict: the same tests once more, now that the agent is gone. What the model or the
        // loop says about them doesn't count.
        // If they can't end, because the new code runs for ever, it is not repaired either.
        let last_out = cargo_test(&runner, &policy, &["--locked"]).await;
        let repaired = last_out.as_ref().is_ok_and(|out| {
            out.exit_code == Some(0) && verify_libtest_summary(&out.stdout, Some(&baseline_tests))
        });
        repaired_runs += usize::from(repaired);
        let verdict = format!(
            "{} (all {} baseline tests, run once more after the agent had ended)",
            if repaired { "REPAIRED" } else { "NOT REPAIRED" },
            baseline_tests.len()
        );
        println!("[Run {}] Verdict: {}", run_idx, verdict);

        let final_diff = compute_diff(&workspace);

        let trace_path = trace_path(&model_name, run_idx);

        match output_res {
            Ok(output) => {
                println!(
                    "[Run {} RESULT] Stop Reason: {:?}, Turns: {}, Duration: {:?}",
                    run_idx, output.stop_reason, output.turns_executed, duration
                );

                // Build complete, unsummarized transcript
                let mut trace = String::new();
                trace.push_str("================================================================================\n");
                trace.push_str(&format!("LIVE MODEL TRACE — RUN {}\n", run_idx));
                trace.push_str(&format!("Model: {}\n", model_name));
                trace.push_str(&format!("Options: {}\n", options));
                trace.push_str(&format!("Date/Time: {}\n", chrono_lite_timestamp()));
                trace.push_str(&format!("Verdict: {}\n", verdict));
                trace.push_str(&format!("Stop Reason: {:?}\n", output.stop_reason));
                trace.push_str(&format!("Turns Executed: {}\n", output.turns_executed));
                trace.push_str(&format!("Wall Time: {:?}\n", duration));
                trace.push_str(&format!("Tests/ SHA256 Before: {}\n", sha_before));
                trace.push_str(&format!("Tests/ SHA256 After:  {}\n", sha_after));
                trace.push_str("================================================================================\n\n");

                trace.push_str("--- FULL TURN-BY-TURN TRANSCRIPT ---\n");
                let mut turn_counter = 0usize;
                for msg in &output.history {
                    match msg {
                        Message::System { content } => {
                            trace.push_str(&format!("ROLE: SYSTEM\n{}\n\n", content));
                        }
                        Message::User { content } => {
                            trace.push_str(&format!("ROLE: USER\n{}\n\n", content));
                        }
                        Message::Assistant {
                            content,
                            tool_calls,
                            stop_reason,
                            prompt_eval_count,
                            eval_count,
                        } => {
                            turn_counter += 1;
                            trace.push_str(&format!("ROLE: ASSISTANT (Turn {})\n", turn_counter));
                            trace.push_str(&format!(
                                "prompt_eval_count: {}\n",
                                prompt_eval_count
                                    .map(|c| c.to_string())
                                    .unwrap_or_else(|| "unknown".to_string())
                            ));
                            trace.push_str(&format!(
                                "eval_count: {}\n",
                                eval_count
                                    .map(|c| c.to_string())
                                    .unwrap_or_else(|| "unknown".to_string())
                            ));
                            trace.push_str(&format!("stop_reason: {:?}\n", stop_reason));
                            if let Some(text) = content {
                                trace.push_str(&format!("Raw Assistant Text:\n{}\n", text));
                            }
                            if !tool_calls.is_empty() {
                                trace.push_str(&format!(
                                    "Tool Calls ({}):\n{}\n",
                                    tool_calls.len(),
                                    serde_json::to_string_pretty(&tool_calls).unwrap()
                                ));
                            }
                            trace.push('\n');
                        }
                        Message::ToolResult {
                            tool_call_id,
                            tool_name,
                            content,
                            is_error,
                        } => {
                            trace.push_str(&format!(
                                "ROLE: TOOL RESULT (id: {}, name: {:?}, is_error: {})\n{}\n\n",
                                tool_call_id, tool_name, is_error, content
                            ));
                        }
                    }
                }

                trace.push_str("--- UNIFIED DIFF OF src/ (Pristine vs Final) ---\n");
                trace.push_str(&final_diff);
                trace.push_str("\n\n================================================================================\n");

                fs::write(&trace_path, trace)?;
                println!("[Run {}] Full trace written to {}", run_idx, trace_path);
            }
            Err(err) => {
                println!(
                    "[Run {} FAILED] Agent Error: {:?}, Duration: {:?}",
                    run_idx, err, duration
                );
                let mut trace = String::new();
                trace.push_str(&format!("LIVE MODEL TRACE — RUN {} FAILED\n", run_idx));
                trace.push_str(&format!("Model: {}\n", model_name));
                trace.push_str(&format!("Error: {:?}\n", err));
                trace.push_str(&format!("Wall Time: {:?}\n", duration));
                fs::write(&trace_path, trace)?;
            }
        }

        let _ = fs::remove_dir_all(&workspace);
    }

    println!("\nREPAIRED: {} of {} runs", repaired_runs, total_runs);
    if repaired_runs < total_runs {
        std::process::exit(1);
    }
    Ok(())
}

/// Named after the model, so that a run with another one doesn't replace the traces of this one.
fn trace_path(model_name: &str, run_idx: usize) -> String {
    let name: String = model_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("docs/traces/live_{name}_run{run_idx}.txt")
}

fn chrono_lite_timestamp() -> String {
    let now = std::time::SystemTime::now();
    let duration = now
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("Unix Epoch: {}s", duration.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_does_not_give_the_solution_away() {
        let prompt = VERBATIM_PROMPT.to_lowercase();
        let mut hints = vec![
            "subtract", "add", "minus", "plus", "operator", "sign", "lib.rs", " - ", " + ",
        ];
        let names = BROKEN_SRC.split(|c: char| !(c.is_alphanumeric() || c == '_'));
        hints.extend(names.filter(|w| w.len() > 3));
        for hint in hints {
            assert!(!prompt.contains(hint), "{hint}");
        }
    }

    #[test]
    fn traces_are_named_after_the_model() {
        assert_eq!(
            trace_path("qwen3:4b-instruct", 2),
            "docs/traces/live_qwen3_4b_instruct_run2.txt"
        );
    }
}
