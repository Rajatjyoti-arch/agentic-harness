use crate::model::{Model, ModelError};
use crate::policy::{Policy, PolicyDecision};
use crate::tool::Tool;
use crate::types::{AgentEvent, Message, StopReason, ToolCall, ToolDefinition};
use serde_json::json;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::Sender;
use tokio_util::sync::CancellationToken;

/// Execution errors that occur during the agent loop.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("Model failure: {0}")]
    Model(#[from] ModelError),

    #[error("Baseline test compilation failed: {0}")]
    BaselineCompilationFailed(String),

    #[error("Baseline test suite is empty")]
    BaselineEmpty,
}

/// Configuration for the automated verification. It runs after each `write_file`, and again when the
/// model says that it is done and something may have changed since. So a run with verification only ends
/// as `StopReason::Stop` if the tests pass.
#[derive(Debug, Clone)]
pub struct VerificationConfig {
    pub enabled: bool,
    pub command: String,
    pub args: Vec<String>,
    pub max_repairs: usize,
}

impl Default for VerificationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            command: "cargo".to_string(),
            // Not `--quiet`: the verifier wants to see the name of every test.
            args: vec![
                "test".to_string(),
                "--offline".to_string(),
                "--locked".to_string(),
            ],
            max_repairs: 3,
        }
    }
}

/// The result returned after agent execution finishes.
#[derive(Debug, Clone)]
pub struct AgentOutput {
    /// Full transcript of messages exchanged during the run.
    pub history: Vec<Message>,
    /// The condition under which the run terminated.
    pub stop_reason: StopReason,
    /// Number of turns executed.
    pub turns_executed: usize,
}

/// Where the events go, and what doesn't wait for them.
type Events = Option<(Sender<AgentEvent>, CancellationToken)>;

/// A reader that has fallen behind holds up the run, but not a cancel: then it misses events. Only for the
/// last one it gets a little time.
async fn emit_event(events: &Events, event: AgentEvent) {
    let Some((sender, cancel_token)) = events else {
        return;
    };
    tokio::select! {
        biased;
        place = sender.reserve() => {
            if let Ok(place) = place {
                place.send(event);
            }
        }
        _ = cancel_token.cancelled() => {}
    }
}

/// Executes the agent loop with default settings.
pub async fn run(
    model: &dyn Model,
    tools: &[Box<dyn Tool>],
    task: &str,
    policy: &dyn Policy,
    max_turns: usize,
    cancel_token: CancellationToken,
) -> Result<AgentOutput, AgentError> {
    run_with_verification_and_events(
        model,
        tools,
        task,
        policy,
        None,
        max_turns,
        cancel_token,
        None,
    )
    .await
}

/// Executes the agent loop with an optional event channel for streaming lifecycle events.
pub async fn run_with_events(
    model: &dyn Model,
    tools: &[Box<dyn Tool>],
    task: &str,
    policy: &dyn Policy,
    max_turns: usize,
    cancel_token: CancellationToken,
    event_tx: Option<Sender<AgentEvent>>,
) -> Result<AgentOutput, AgentError> {
    run_with_verification_and_events(
        model,
        tools,
        task,
        policy,
        None,
        max_turns,
        cancel_token,
        event_tx,
    )
    .await
}

/// Executes the agent loop with policy-gated tool execution, length-truncation guards,
/// cooperative cancellation, and post-mutation self-repair verification cycles.
pub async fn run_with_verification(
    model: &dyn Model,
    tools: &[Box<dyn Tool>],
    task: &str,
    policy: &dyn Policy,
    verification: Option<VerificationConfig>,
    max_turns: usize,
    cancel_token: CancellationToken,
) -> Result<AgentOutput, AgentError> {
    run_with_verification_and_events(
        model,
        tools,
        task,
        policy,
        verification,
        max_turns,
        cancel_token,
        None,
    )
    .await
}

/// Executes the agent loop with full verification and lifecycle event streaming.
#[allow(clippy::too_many_arguments)]
pub async fn run_with_verification_and_events(
    model: &dyn Model,
    tools: &[Box<dyn Tool>],
    task: &str,
    policy: &dyn Policy,
    verification: Option<VerificationConfig>,
    max_turns: usize,
    cancel_token: CancellationToken,
    event_tx: Option<Sender<AgentEvent>>,
) -> Result<AgentOutput, AgentError> {
    let event_tx = event_tx.map(|sender| (sender, cancel_token.clone()));
    let result = run_turns(
        model,
        tools,
        task,
        policy,
        verification,
        max_turns,
        cancel_token,
        event_tx.clone(),
    )
    .await;
    // However a run ends, this is where a reader of the events learns about it.
    let last = match &result {
        Ok(out) if out.stop_reason == StopReason::Cancelled => AgentEvent::AgentCancelled {
            turns_executed: out.turns_executed,
        },
        Ok(out) => AgentEvent::AgentCompleted {
            turns_executed: out.turns_executed,
            stop_reason: out.stop_reason,
        },
        Err(err) => AgentEvent::AgentFailed {
            error: err.to_string(),
        },
    };
    if let Some((sender, _)) = &event_tx {
        let _ = tokio::time::timeout(Duration::from_secs(1), sender.send(last)).await;
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_turns(
    model: &dyn Model,
    tools: &[Box<dyn Tool>],
    task: &str,
    policy: &dyn Policy,
    verification: Option<VerificationConfig>,
    max_turns: usize,
    cancel_token: CancellationToken,
    event_tx: Events,
) -> Result<AgentOutput, AgentError> {
    let mut history = vec![
        Message::system(
            "You are an autonomous engineering assistant operating within a sandboxed runtime. \
            Execute tool calls cleanly, inspect outputs, and respect security policy bounds. \
            If verification fails, inspect the diagnostics and issue a repair.",
        ),
        Message::user(task),
    ];

    let tool_definitions: Vec<ToolDefinition> = tools.iter().map(|t| t.definition()).collect();

    emit_event(
        &event_tx,
        AgentEvent::AgentStarted {
            task: task.to_string(),
        },
    )
    .await;

    println!(
        "[Agent Trace] Initializing agent loop for task: \"{}\"",
        task
    );
    let context_window = model.context_window();
    println!("[Agent Trace] Context window: {context_window} tokens");
    println!(
        "[Agent Trace] Registered tools: {:?}",
        tool_definitions.iter().map(|t| &t.name).collect::<Vec<_>>()
    );

    let mut repair_attempts = 0usize;
    // Whether the tests have passed, and nothing has run since that could have changed a file.
    let mut verified = false;
    let mut format_retry_count = 0usize;

    // Baseline Test Suite Collection (captured from pristine workspace before any model edits)
    let mut baseline_test_names = std::collections::HashSet::new();
    if let Some(v_config) = verification.as_ref().filter(|v| v.enabled)
        && v_config.command == "cargo"
        && let Some(run_tool) = tools.iter().find(|t| t.name() == "run_command")
    {
        let baseline_list_call = ToolCall {
            id: "baseline_list".to_string(),
            name: "run_command".to_string(),
            arguments: json!({
                "cmd": "cargo",
                "args": ["test", "--offline", "--locked", "--", "--list"]
            }),
        };
        if let PolicyDecision::AllowCommand(_) =
            policy.evaluate(&baseline_list_call, run_tool.as_ref())
        {
            let base_list_res = tokio::select! {
                biased;
                _ = cancel_token.cancelled() => {
                    return Ok(AgentOutput {
                        history,
                        stop_reason: StopReason::Cancelled,
                        turns_executed: 0,
                    });
                }
                res = run_tool.run_call(&baseline_list_call, &cancel_token) => res,
            };
            match base_list_res {
                Ok(base_list_out) => {
                    if (base_list_out.contains("Exit Code:")
                        && !base_list_out.contains("Exit Code: 0"))
                        || base_list_out.contains("error[E")
                        || base_list_out.contains("error: could not compile")
                    {
                        println!(
                            "[Agent Trace] Baseline compilation failed:\n{}",
                            base_list_out
                        );
                        return Err(AgentError::BaselineCompilationFailed(base_list_out));
                    }
                    baseline_test_names = extract_test_names_from_list(&base_list_out);
                    if baseline_test_names.is_empty() {
                        return Err(AgentError::BaselineEmpty);
                    }
                    println!(
                        "[Agent Trace] Pristine baseline test suite captured ({} tests: {:?})",
                        baseline_test_names.len(),
                        baseline_test_names
                    );
                }
                Err(err) => return Err(AgentError::BaselineCompilationFailed(err)),
            }
        }
    }

    for turn in 1..=max_turns {
        if cancel_token.is_cancelled() {
            println!("[Agent Trace] Run cancelled by token.");
            return Ok(AgentOutput {
                history,
                stop_reason: StopReason::Cancelled,
                turns_executed: turn - 1,
            });
        }

        println!("\n[Agent Trace] === Turn {} / {} ===", turn, max_turns);
        emit_event(&event_tx, AgentEvent::TurnStarted { turn, max_turns }).await;
        emit_event(&event_tx, AgentEvent::ModelRequestStarted { turn }).await;

        let model_res = tokio::select! {
            biased;
            _ = cancel_token.cancelled() => {
                println!("[Agent Trace] Turn {}: Cancelled mid-model call.", turn);
                return Ok(AgentOutput {
                    history,
                    stop_reason: StopReason::Cancelled,
                    turns_executed: turn,
                });
            }
            res = model.respond(&history, &tool_definitions) => res,
        };

        let mut assistant_msg = match model_res {
            Ok(msg) => msg,
            Err(ModelError::Transport(ref e)) if e.is_timeout() => {
                println!("[Agent Trace] Turn {}: Model provider timed out.", turn);
                return Ok(AgentOutput {
                    history,
                    stop_reason: StopReason::ProviderTimeout,
                    turns_executed: turn,
                });
            }
            Err(ModelError::Timeout(_)) => {
                println!("[Agent Trace] Turn {}: Model provider timed out.", turn);
                return Ok(AgentOutput {
                    history,
                    stop_reason: StopReason::ProviderTimeout,
                    turns_executed: turn,
                });
            }
            Err(err) => {
                return Err(AgentError::Model(err));
            }
        };

        // Enforce consistent per-turn unique tool call IDs: call_{turn}_{index}
        if let Message::Assistant {
            ref mut tool_calls, ..
        } = assistant_msg
        {
            for (idx, tc) in tool_calls.iter_mut().enumerate() {
                tc.id = format!("call_{turn}_{idx}");
            }
        }

        match &assistant_msg {
            Message::Assistant {
                content,
                tool_calls,
                stop_reason,
                prompt_eval_count,
                eval_count,
            } => {
                emit_event(
                    &event_tx,
                    AgentEvent::ModelResponseReceived {
                        turn,
                        content: content.clone(),
                        tool_calls: tool_calls.clone(),
                    },
                )
                .await;

                let p_str = prompt_eval_count
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "unknown".to_string());
                let e_str = eval_count
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "unknown".to_string());

                // Local estimate over messages + tool schemas
                let messages_json = serde_json::to_string(&history).unwrap_or_default();
                let tools_json = serde_json::to_string(&tool_definitions).unwrap_or_default();
                let thirds: usize = [messages_json, tools_json]
                    .iter()
                    .flat_map(|s| s.bytes())
                    .map(thirds_of_a_token)
                    .sum();
                let local_estimate = thirds / 3;

                let reported_total = match (prompt_eval_count, eval_count) {
                    (Some(p), Some(e)) => Some(p + e),
                    (Some(p), None) => Some(*p),
                    (None, Some(e)) => Some(*e),
                    (None, None) => None,
                };

                let effective_tokens = match reported_total {
                    Some(rep) => rep.max(local_estimate),
                    None => local_estimate,
                };

                println!(
                    "[Agent Trace] Turn {}: Token usage: prompt_eval_count={}, eval_count={}, local_estimate={}, effective_tokens={}",
                    turn, p_str, e_str, local_estimate, effective_tokens
                );

                if effective_tokens > context_window / 10 * 9 {
                    println!(
                        "[Agent Trace] Turn {turn}: ABORT: effective_tokens ({effective_tokens}) exceeded 90% of the context window ({context_window}). Stopping with ContextNearLimit."
                    );
                    history.push(assistant_msg.clone());
                    return Ok(AgentOutput {
                        history,
                        stop_reason: StopReason::ContextNearLimit,
                        turns_executed: turn,
                    });
                }

                if let Some(text) = content {
                    println!(
                        "[Agent Trace] Turn {}: Assistant thought/message:\n{}",
                        turn, text
                    );
                }

                // Guard: If model stopped due to length truncation, do NOT execute tool calls
                if *stop_reason == Some(StopReason::Length) {
                    println!(
                        "[Agent Trace] Turn {}: GUARD TRIGGERED: Model response truncated (StopReason::Length). \
                        Aborting tool execution to prevent executing partial/malformed payloads.",
                        turn
                    );
                    history.push(assistant_msg.clone());
                    return Ok(AgentOutput {
                        history,
                        stop_reason: StopReason::Length,
                        turns_executed: turn,
                    });
                }

                history.push(assistant_msg.clone());

                if tool_calls.is_empty() {
                    if let Some(text) = content
                        && crate::model::has_concatenated_objects(text)
                        && format_retry_count < 1
                    {
                        format_retry_count += 1;
                        println!(
                            "[Agent Trace] Turn {}: Concatenated JSON objects rejected. Triggering format repair retry 1/1.",
                            turn
                        );
                        history.push(Message::user(
                            "Formatting Error: Concatenated tool calls are rejected. Please emit only a single JSON tool call object per turn (Formatting Retry 1/1)."
                        ));
                        continue;
                    }

                    let mut stop_reason = StopReason::Stop;
                    if let Some(v_config) = verification.as_ref().filter(|v| v.enabled && !verified)
                    {
                        println!(
                            "[Agent Trace] Turn {turn}: The model is done, but the tests have not passed since the last change. Verifying."
                        );
                        let result = verify(
                            v_config,
                            format!("verify_end_{turn}"),
                            tools,
                            policy,
                            &baseline_test_names,
                            context_window,
                            &cancel_token,
                        )
                        .await;
                        match result {
                            Verification::Passed(_) => {}
                            Verification::Failed(why, report) => {
                                repair_attempts += 1;
                                history.push(Message::user(format!(
                                    "[AUTOMATED VERIFICATION FAILED - {why} (Attempt {repair_attempts}/{})]\n{report}",
                                    v_config.max_repairs
                                )));
                                if repair_attempts < v_config.max_repairs {
                                    continue;
                                }
                                stop_reason = StopReason::RepairExhausted;
                            }
                            Verification::Blocked(reason) => {
                                history.push(Message::user(format!(
                                    "[AUTOMATED VERIFICATION BLOCKED BY POLICY: {reason}]"
                                )));
                                stop_reason = StopReason::Error;
                            }
                            Verification::Cancelled => {
                                return Ok(AgentOutput {
                                    history,
                                    stop_reason: StopReason::Cancelled,
                                    turns_executed: turn,
                                });
                            }
                        }
                    }

                    println!(
                        "[Agent Trace] Turn {turn}: No tools requested. Run ends with {stop_reason:?}."
                    );
                    return Ok(AgentOutput {
                        history,
                        stop_reason,
                        turns_executed: turn,
                    });
                }

                for tool_call in tool_calls {
                    if cancel_token.is_cancelled() {
                        println!(
                            "[Agent Trace] Turn {}: Run cancelled before tool '{}' execution.",
                            turn, tool_call.name
                        );
                        return Ok(AgentOutput {
                            history,
                            stop_reason: StopReason::Cancelled,
                            turns_executed: turn,
                        });
                    }

                    println!(
                        "[Agent Trace] Turn {}: Model proposed tool '{}' (id: {}) with args: {}",
                        turn, tool_call.name, tool_call.id, tool_call.arguments
                    );
                    emit_event(
                        &event_tx,
                        AgentEvent::ToolCallStarted {
                            turn,
                            tool_call_id: tool_call.id.clone(),
                            tool_name: tool_call.name.clone(),
                            arguments: tool_call.arguments.clone(),
                        },
                    )
                    .await;

                    verified &= matches!(tool_call.name.as_str(), "read_file" | "list_dir");
                    let matching_tool = tools.iter().find(|t| t.name() == tool_call.name);

                    match matching_tool {
                        Some(tool) => {
                            // Evaluate Policy BEFORE execution
                            let decision = policy.evaluate(tool_call, tool.as_ref());
                            match decision {
                                PolicyDecision::Deny(reason) => {
                                    println!(
                                        "[Agent Trace] Turn {}: POLICY DECISION: DENY -> {}",
                                        turn, reason
                                    );
                                    let err_out = format!("Policy violation: {}", reason);
                                    history.push(Message::tool_result_full(
                                        &tool_call.id,
                                        Some(tool_call.name.clone()),
                                        err_out.clone(),
                                        true,
                                    ));
                                    emit_event(
                                        &event_tx,
                                        AgentEvent::ToolCallCompleted {
                                            turn,
                                            tool_call_id: tool_call.id.clone(),
                                            tool_name: tool_call.name.clone(),
                                            is_error: true,
                                            output: err_out,
                                        },
                                    )
                                    .await;
                                }
                                PolicyDecision::RequireApproval(reason) => {
                                    println!(
                                        "[Agent Trace] Turn {}: POLICY DECISION: REQUIRE APPROVAL -> {}",
                                        turn, reason
                                    );
                                    let err_out =
                                        format!("Policy requires human approval: {}", reason);
                                    history.push(Message::tool_result_full(
                                        &tool_call.id,
                                        Some(tool_call.name.clone()),
                                        err_out.clone(),
                                        true,
                                    ));
                                    emit_event(
                                        &event_tx,
                                        AgentEvent::ToolCallCompleted {
                                            turn,
                                            tool_call_id: tool_call.id.clone(),
                                            tool_name: tool_call.name.clone(),
                                            is_error: true,
                                            output: err_out,
                                        },
                                    )
                                    .await;
                                }
                                PolicyDecision::AllowCommand(ref auth) => {
                                    if tool_call.name != "run_command" {
                                        let err_msg = format!(
                                            "Security invariant violation: tool '{}' cannot be authorized with AllowCommand",
                                            tool_call.name
                                        );
                                        println!(
                                            "[Agent Trace] Turn {}: POLICY HARD REJECTION: {}",
                                            turn, err_msg
                                        );
                                        history.push(Message::tool_result_full(
                                            &tool_call.id,
                                            Some(tool_call.name.clone()),
                                            err_msg.clone(),
                                            true,
                                        ));
                                        emit_event(
                                            &event_tx,
                                            AgentEvent::ToolCallCompleted {
                                                turn,
                                                tool_call_id: tool_call.id.clone(),
                                                tool_name: tool_call.name.clone(),
                                                is_error: true,
                                                output: err_msg,
                                            },
                                        )
                                        .await;
                                        continue;
                                    }
                                    println!(
                                        "[Agent Trace] Turn {}: POLICY DECISION: ALLOW COMMAND ({})",
                                        turn,
                                        auth.exe()
                                    );
                                    let start = Instant::now();
                                    let tool_res = tokio::select! {
                                        res = tool.run_call(tool_call, &cancel_token) => Some(res),
                                        _ = cancel_token.cancelled() => None,
                                    };

                                    let out_res = match tool_res {
                                        Some(r) => r,
                                        None => {
                                            println!(
                                                "[Agent Trace] Turn {}: Tool '{}' cancelled mid-execution.",
                                                turn, tool_call.name
                                            );
                                            return Ok(AgentOutput {
                                                history,
                                                stop_reason: StopReason::Cancelled,
                                                turns_executed: turn,
                                            });
                                        }
                                    };

                                    match out_res {
                                        Ok(out) => {
                                            format_retry_count = 0;
                                            let duration = start.elapsed();
                                            println!(
                                                "[Agent Trace] Turn {}: Tool '{}' executed successfully in {:?} ({} bytes output)",
                                                turn,
                                                tool_call.name,
                                                duration,
                                                out.len()
                                            );
                                            let out = shorten(out, context_window);
                                            history.push(Message::tool_result_full(
                                                &tool_call.id,
                                                Some(tool_call.name.clone()),
                                                out.clone(),
                                                false,
                                            ));
                                            emit_event(
                                                &event_tx,
                                                AgentEvent::ToolCallCompleted {
                                                    turn,
                                                    tool_call_id: tool_call.id.clone(),
                                                    tool_name: tool_call.name.clone(),
                                                    is_error: false,
                                                    output: out,
                                                },
                                            )
                                            .await;
                                        }
                                        Err(err) => {
                                            println!(
                                                "[Agent Trace] Turn {}: Tool '{}' failed: {}",
                                                turn, tool_call.name, err
                                            );
                                            let is_format_err = err.contains("Invalid arguments")
                                                || err.contains("missing field")
                                                || err.contains("unknown field");
                                            let feedback = if is_format_err
                                                && format_retry_count < 1
                                            {
                                                format_retry_count += 1;
                                                format!(
                                                    "Argument Formatting Error: {}. Tool '{}' parameter schema: {}. Please retry with corrected JSON arguments (Formatting Retry 1/1).",
                                                    err,
                                                    tool.name(),
                                                    tool.parameters_schema()
                                                )
                                            } else {
                                                format!("Tool execution error: {}", err)
                                            };
                                            history.push(Message::tool_result_full(
                                                &tool_call.id,
                                                Some(tool_call.name.clone()),
                                                feedback.clone(),
                                                true,
                                            ));
                                            emit_event(
                                                &event_tx,
                                                AgentEvent::ToolCallCompleted {
                                                    turn,
                                                    tool_call_id: tool_call.id.clone(),
                                                    tool_name: tool_call.name.clone(),
                                                    is_error: true,
                                                    output: feedback,
                                                },
                                            )
                                            .await;
                                        }
                                    }
                                }
                                PolicyDecision::Allow => {
                                    if tool_call.name == "run_command" {
                                        let err_msg = "Security invariant violation: 'run_command' cannot be authorized with PolicyDecision::Allow (requires AllowCommand with AuthorizedCall)".to_string();
                                        println!(
                                            "[Agent Trace] Turn {}: POLICY HARD REJECTION: {}",
                                            turn, err_msg
                                        );
                                        history.push(Message::tool_result_full(
                                            &tool_call.id,
                                            Some(tool_call.name.clone()),
                                            err_msg.clone(),
                                            true,
                                        ));
                                        emit_event(
                                            &event_tx,
                                            AgentEvent::ToolCallCompleted {
                                                turn,
                                                tool_call_id: tool_call.id.clone(),
                                                tool_name: tool_call.name.clone(),
                                                is_error: true,
                                                output: err_msg,
                                            },
                                        )
                                        .await;
                                        continue;
                                    }
                                    println!("[Agent Trace] Turn {}: POLICY DECISION: ALLOW", turn);
                                    let start = Instant::now();
                                    let tool_res = tokio::select! {
                                        res = tool.run_call(tool_call, &cancel_token) => Some(res),
                                        _ = cancel_token.cancelled() => None,
                                    };

                                    let tool_res = match tool_res {
                                        Some(r) => r,
                                        None => {
                                            println!(
                                                "[Agent Trace] Turn {}: Tool '{}' cancelled mid-execution.",
                                                turn, tool_call.name
                                            );
                                            return Ok(AgentOutput {
                                                history,
                                                stop_reason: StopReason::Cancelled,
                                                turns_executed: turn,
                                            });
                                        }
                                    };

                                    match tool_res {
                                        Ok(mut out) => {
                                            let duration = start.elapsed();
                                            println!(
                                                "[Agent Trace] Turn {}: Tool '{}' executed successfully in {:?} ({} bytes output)",
                                                turn,
                                                tool_call.name,
                                                duration,
                                                out.len()
                                            );

                                            // Self-repair verification trigger after mutating actions
                                            let mut verification_failed = false;
                                            if let Some(v_config) =
                                                verification.as_ref().filter(|v| {
                                                    v.enabled && tool.name() == "write_file"
                                                })
                                            {
                                                println!(
                                                    "[Agent Trace] Turn {}: Mutating action detected. Triggering automated verification: '{} {:?}'",
                                                    turn, v_config.command, v_config.args
                                                );
                                                let result = verify(
                                                    v_config,
                                                    format!("verify_{}", tool_call.id),
                                                    tools,
                                                    policy,
                                                    &baseline_test_names,
                                                    context_window,
                                                    &cancel_token,
                                                )
                                                .await;
                                                let report = match result {
                                                    Verification::Passed(report) => {
                                                        verified = true;
                                                        format!(
                                                            "[AUTOMATED VERIFICATION PASSED {report}"
                                                        )
                                                    }
                                                    Verification::Failed(why, report) => {
                                                        repair_attempts += 1;
                                                        verification_failed = true;
                                                        format!(
                                                            "[AUTOMATED VERIFICATION FAILED - {why} (Attempt {repair_attempts}/{})]\n{report}",
                                                            v_config.max_repairs
                                                        )
                                                    }
                                                    Verification::Blocked(reason) => format!(
                                                        "[AUTOMATED VERIFICATION BLOCKED BY POLICY: {reason}]"
                                                    ),
                                                    Verification::Cancelled => {
                                                        println!(
                                                            "[Agent Trace] Turn {}: Verification command cancelled mid-execution.",
                                                            turn
                                                        );
                                                        return Ok(AgentOutput {
                                                            history,
                                                            stop_reason: StopReason::Cancelled,
                                                            turns_executed: turn,
                                                        });
                                                    }
                                                };
                                                println!(
                                                    "[Agent Trace] Turn {}: {}",
                                                    turn,
                                                    report.lines().next().unwrap_or_default()
                                                );
                                                out.push_str(&format!("\n\n{report}"));
                                            }

                                            history.push(Message::tool_result_full(
                                                &tool_call.id,
                                                Some(tool_call.name.clone()),
                                                out.clone(),
                                                verification_failed,
                                            ));
                                            emit_event(
                                                &event_tx,
                                                AgentEvent::ToolCallCompleted {
                                                    turn,
                                                    tool_call_id: tool_call.id.clone(),
                                                    tool_name: tool_call.name.clone(),
                                                    is_error: verification_failed,
                                                    output: out,
                                                },
                                            )
                                            .await;

                                            if let Some(v_config) =
                                                verification.as_ref().filter(|v| {
                                                    verification_failed
                                                        && repair_attempts >= v.max_repairs
                                                })
                                            {
                                                println!(
                                                    "[Agent Trace] Turn {}: Maximum verification repair attempts ({}) exhausted. Terminating.",
                                                    turn, v_config.max_repairs
                                                );
                                                return Ok(AgentOutput {
                                                    history,
                                                    stop_reason: StopReason::RepairExhausted,
                                                    turns_executed: turn,
                                                });
                                            }
                                        }
                                        Err(err) => {
                                            println!(
                                                "[Agent Trace] Turn {}: Tool '{}' failed: {}",
                                                turn, tool_call.name, err
                                            );
                                            let is_format_err = err.contains("Invalid arguments")
                                                || err.contains("missing field")
                                                || err.contains("unknown field");
                                            let feedback = if is_format_err
                                                && format_retry_count < 1
                                            {
                                                format_retry_count += 1;
                                                format!(
                                                    "Argument Formatting Error: {}. Tool '{}' parameter schema: {}. Please retry with corrected JSON arguments (Formatting Retry 1/1).",
                                                    err,
                                                    tool.name(),
                                                    tool.parameters_schema()
                                                )
                                            } else {
                                                format!("Tool execution error: {}", err)
                                            };
                                            history.push(Message::tool_result_full(
                                                &tool_call.id,
                                                Some(tool_call.name.clone()),
                                                feedback.clone(),
                                                true,
                                            ));
                                            emit_event(
                                                &event_tx,
                                                AgentEvent::ToolCallCompleted {
                                                    turn,
                                                    tool_call_id: tool_call.id.clone(),
                                                    tool_name: tool_call.name.clone(),
                                                    is_error: true,
                                                    output: feedback,
                                                },
                                            )
                                            .await;
                                        }
                                    }
                                }
                            }
                        }
                        None => {
                            let msg = format!("Error: tool '{}' not found", tool_call.name);
                            println!("[Agent Trace] Turn {}: {}", turn, msg);
                            history.push(Message::tool_result_full(
                                &tool_call.id,
                                Some(tool_call.name.clone()),
                                msg.clone(),
                                true,
                            ));
                            emit_event(
                                &event_tx,
                                AgentEvent::ToolCallCompleted {
                                    turn,
                                    tool_call_id: tool_call.id.clone(),
                                    tool_name: tool_call.name.clone(),
                                    is_error: true,
                                    output: msg,
                                },
                            )
                            .await;
                        }
                    }
                }
            }
            _ => {
                return Ok(AgentOutput {
                    history,
                    stop_reason: StopReason::Error,
                    turns_executed: turn,
                });
            }
        }
    }

    // A tool may have noticed a cancel before the loop did.
    if cancel_token.is_cancelled() {
        return Ok(AgentOutput {
            history,
            stop_reason: StopReason::Cancelled,
            turns_executed: max_turns,
        });
    }
    println!(
        "[Agent Trace] Reached maximum allowed turns ({}) without final completion.",
        max_turns
    );
    Ok(AgentOutput {
        history,
        stop_reason: StopReason::MaxTurns,
        turns_executed: max_turns,
    })
}

/// What the automated verification has shown.
enum Verification {
    /// How long it took, and the output.
    Passed(String),
    /// What kind of failure, and the output.
    Failed(&'static str, String),
    /// It could not run, so nothing is known.
    Blocked(String),
    Cancelled,
}

/// Runs the verification command through the same policy gate as any other command.
async fn verify(
    config: &VerificationConfig,
    id: String,
    tools: &[Box<dyn Tool>],
    policy: &dyn Policy,
    baseline: &std::collections::HashSet<String>,
    context_window: usize,
    cancel_token: &CancellationToken,
) -> Verification {
    let Some(run_tool) = tools.iter().find(|t| t.name() == "run_command") else {
        return Verification::Blocked("there is no run_command tool".to_string());
    };
    let call = ToolCall {
        id,
        name: "run_command".to_string(),
        arguments: json!({ "cmd": config.command, "args": config.args }),
    };
    match policy.evaluate(&call, run_tool.as_ref()) {
        PolicyDecision::AllowCommand(_) => {}
        PolicyDecision::Deny(reason) | PolicyDecision::RequireApproval(reason) => {
            return Verification::Blocked(reason);
        }
        PolicyDecision::Allow => {
            return Verification::Blocked("a command needs AllowCommand".to_string());
        }
    }
    let start = Instant::now();
    let result = tokio::select! {
        res = run_tool.run_call(&call, cancel_token) => res,
        _ = cancel_token.cancelled() => return Verification::Cancelled,
    };
    match result {
        // The command notices it too, and may have been first.
        _ if cancel_token.is_cancelled() => Verification::Cancelled,
        Ok(out) if verify_libtest_summary(&out, Some(baseline)) => {
            let time = start.elapsed();
            Verification::Passed(format!("in {time:?}]\n{}", shorten(out, context_window)))
        }
        Ok(out) => {
            // If all that ran has passed, nothing else in the report says what is wrong.
            let missing = match out.contains("Exit Code: 0") {
                true => missing_tests(baseline, &passed_tests(&out)),
                false => Vec::new(),
            };
            let mut report = shorten(out, context_window);
            if !missing.is_empty() {
                report.push_str(&format!(
                    "\n[These tests did not run: {}]",
                    missing.join(", ")
                ));
            }
            Verification::Failed("REPAIR REQUIRED", report)
        }
        Err(err) => Verification::Failed("EXECUTION ERROR", err),
    }
}

/// Models read every digit as a token of its own. Of everything else, three bytes count as one: that is
/// more than they really take, for code about 4.3.
fn thirds_of_a_token(byte: u8) -> usize {
    if byte.is_ascii_digit() { 3 } else { 1 }
}

/// Leaves out the middle of a long report, or a few of them would fill the context window. Compilers say
/// the most important thing first, tests say it last.
// shortcut: one cut for the whole report. If many warnings push out how the tests went, stdout and
// stderr need a cut each.
fn shorten(report: String, context_window: usize) -> String {
    // Up to a quarter of the window, half of it from each end.
    let half = context_window / 8 * 3;
    let fits = |bytes: &mut dyn Iterator<Item = u8>| {
        let mut used = 0;
        bytes
            .take_while(|b| {
                used += thirds_of_a_token(*b);
                used <= half
            })
            .count()
    };
    let (first, last) = (
        report.floor_char_boundary(fits(&mut report.bytes())),
        report.ceil_char_boundary(report.len() - fits(&mut report.bytes().rev())),
    );
    if first >= last {
        return report;
    }
    format!(
        "{}\n[... {} bytes left out ...]\n{}",
        &report[..first],
        last - first,
        &report[last..]
    )
}

/// Extracts all test names from test output lines matching `test <name> ... <status>`.
pub fn extract_test_names(output: &str) -> std::collections::HashSet<String> {
    let mut names = std::collections::HashSet::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("test ")
            && let Some(idx) = rest.find(" ... ")
        {
            let name = rest[..idx].trim();
            if !name.is_empty() {
                names.insert(name.to_string());
            }
        }
    }
    names
}

/// The names of all tests that have passed.
fn passed_tests(output: &str) -> std::collections::HashSet<String> {
    let passed = |l: &str| {
        l.trim()
            .strip_prefix("test ")?
            .strip_suffix(" ... ok")
            .map(str::to_string)
    };
    output.lines().filter_map(passed).collect()
}

/// Extracts all test names from `cargo test -- --list` output.
///
/// Parses lines ending with `: test` (e.g. `test_foo: test` or `tests::test_foo: test`).
pub fn extract_test_names_from_list(output: &str) -> std::collections::HashSet<String> {
    let mut names = std::collections::HashSet::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(name) = trimmed.strip_suffix(": test") {
            let test_name = name.trim();
            if !test_name.is_empty() {
                names.insert(test_name.to_string());
            }
        }
    }
    names
}

/// Parses the libtest summary across all test suites in verification output.
///
/// Validates:
/// 1. Command exit code is 0 (if reported in output).
/// 2. For each test suite reported in stdout:
///    - Sums passed, failed, ignored, and filtered out counts across all `test result:` lines.
///    - Requires exactly 0 failed, 0 ignored, and 0 filtered out.
///    - Validates that each individual test `test <name> ... ok` appears exactly once with unique names.
/// 3. If a pristine baseline test suite was captured:
///    - Every baseline test must be among the passed ones. More tests may pass than that.
///    - Any deleted test or #[ignore] test causes verification to FAIL.
pub fn verify_libtest_summary(
    output: &str,
    baseline: Option<&std::collections::HashSet<String>>,
) -> bool {
    // If output contains an exit code marker, ensure it is 0
    if output.contains("Exit Code:") && !output.contains("Exit Code: 0") {
        return false;
    }

    let mut passed_names = std::collections::HashSet::new();
    let mut total_passed = 0usize;
    let mut total_failed = 0usize;
    let mut total_ignored = 0usize;
    let mut total_filtered_out = 0usize;
    let mut summary_lines_count = 0usize;

    for line in output.lines() {
        let trimmed = line.trim();

        // Track passed test names: "test <name> ... ok"
        if let Some(rest) = trimmed.strip_prefix("test ")
            && let Some(name) = rest.strip_suffix(" ... ok")
        {
            let test_name = name.trim();
            if !test_name.is_empty() && !passed_names.insert(test_name.to_string()) {
                return false; // Duplicate test name execution record
            }
        }

        // Sum across ALL "test result:" summary lines
        if let Some(rest) = trimmed.strip_prefix("test result:") {
            summary_lines_count += 1;
            let parts: Vec<&str> = rest.split(';').collect();
            if parts.len() >= 5 {
                let passed = parts[0]
                    .split_whitespace()
                    .filter_map(|w| w.parse::<usize>().ok())
                    .next_back()
                    .unwrap_or(0);
                let failed = parts[1]
                    .split_whitespace()
                    .filter_map(|w| w.parse::<usize>().ok())
                    .next_back()
                    .unwrap_or(0);
                let ignored = parts[2]
                    .split_whitespace()
                    .filter_map(|w| w.parse::<usize>().ok())
                    .next_back()
                    .unwrap_or(0);
                let filtered = parts[4]
                    .split_whitespace()
                    .filter_map(|w| w.parse::<usize>().ok())
                    .next_back()
                    .unwrap_or(0);

                total_passed += passed;
                total_failed += failed;
                total_ignored += ignored;
                total_filtered_out += filtered;
            } else {
                return false;
            }
        }
    }

    // Strict verifier requirements:
    // 1. At least one summary line parsed and at least 1 test passed
    // 2. Exactly 0 failed
    // 3. Exactly 0 ignored
    // 4. Exactly 0 filtered out
    // 5. Total passed count equals unique test names recorded
    if summary_lines_count == 0
        || total_passed == 0
        || total_failed != 0
        || total_ignored != 0
        || total_filtered_out != 0
        || passed_names.len() != total_passed
    {
        return false;
    }

    // 6. If baseline test suite was captured, require EVERY baseline test. The model may add more.
    baseline.is_none_or(|expected| missing_tests(expected, &passed_names).is_empty())
}

/// The tests of `expected` that are not in `passed`.
fn missing_tests(
    expected: &std::collections::HashSet<String>,
    passed: &std::collections::HashSet<String>,
) -> Vec<String> {
    // A run adds "should panic" to a name that `--list` has without it, and the name of a documentation
    // test contains its line, which changes with every line that is added above it.
    let plain = |name: &String| {
        let name = [" - should panic", " - compile fail", " - compile"]
            .iter()
            .find_map(|end| name.strip_suffix(end))
            .unwrap_or(name);
        match name.rsplit_once(" (line ") {
            Some((item, line)) if line.ends_with(')') => item.to_string(),
            _ => name.to_string(),
        }
    };
    let mut there: Vec<String> = passed.iter().map(plain).collect();
    let mut missing: Vec<String> = expected
        .iter()
        .filter(|name| match there.iter().position(|p| *p == plain(name)) {
            // Each one stands for one test only.
            Some(i) => {
                there.swap_remove(i);
                false
            }
            None => true,
        })
        .cloned()
        .collect();
    missing.sort();
    missing
}
