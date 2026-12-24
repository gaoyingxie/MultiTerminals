//! Headless single-turn runner for Bot automations and background agent turns.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use mt_host::agent_wire::{
    decode_wire_record, NormalizedTurnEvent, TurnStopReason, WireApproval, WireApprovalKind,
};
use serde_json::{json, Value};

use crate::execution_policy::SessionExecutionPolicy;
use crate::host_spi::{
    ChatAgentKind, SingleTurnEvent, SingleTurnPhase, SingleTurnRequest, SingleTurnResult,
    SingleTurnRunner, SingleTurnSink,
};
use crate::launch_spec::{LaunchSpecInput, LaunchSurface, ValidatedLaunchSpec};
use crate::lock::LockOrRecover;

use super::spawn::{
    agent_guidance, prepare_session_mcp_runtime, spawn_agent_with_env, TempFileGuard,
};
use super::spec::{parse_agent, Agent};
use super::threads::emit_wire_usage_for_single_turn;
use super::wire::{
    codex_initialize, codex_thread_request_with_options, codex_turn_request, prompt_payload,
    CLAUDE_INITIALIZE, CODEX_INITIALIZED,
};

pub use self::run_single_turn_with_context as run_single_turn_resolved;

/// Register the production [`SingleTurnRunner`] with `host_spi`.
pub fn init_host_spi() {
    crate::host_spi::register_single_turn_runner(Arc::new(ChatSingleTurnRunner));
}

/// Production [`SingleTurnRunner`] backed by a single-turn headless Pi, Claude, or Codex process.
pub struct ChatSingleTurnRunner;

pub(super) const BOT_AUTOMATION_TIMEOUT: Duration = Duration::from_secs(300);
pub(super) const MAX_ACTIVITY_LINES: usize = 40;
pub(super) const MAX_ACTIVITY_LINE_CHARS: usize = 160;

pub(super) fn truncate_preview(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed.to_string();
    }
    let tail: String = trimmed.chars().skip(count - max_chars).collect();
    format!("…{tail}")
}

/// Append one line to a run's activity log, ignoring empty lines and the cap.
pub(super) fn note_activity(activity: &mut Vec<String>, line: Option<String>) {
    if activity.len() < MAX_ACTIVITY_LINES {
        if let Some(line) = line.filter(|text| !text.trim().is_empty()) {
            activity.push(line);
        }
    }
}

/// One activity line: `Tool: the argument that says which thing it touched`.
pub(super) fn activity_line(name: &str, args: Option<&Value>) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    match args.and_then(activity_argument) {
        Some(argument) => Some(clip_head(&format!("{name}: {argument}"))),
        None => Some(name.to_string()),
    }
}

fn activity_argument(args: &Value) -> Option<String> {
    let object = args.as_object()?;
    const KEYS: [&str; 10] = [
        "command", "file_path", "filePath", "path", "pattern", "query", "url", "description",
        "prompt", "cmd",
    ];
    for key in KEYS {
        let Some(value) = object.get(key) else { continue; };
        let text = match value {
            Value::String(text) => text.clone(),
            Value::Array(parts) => parts.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "),
            _ => continue,
        };
        let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !flat.is_empty() {
            return Some(flat);
        }
    }
    None
}

/// Codex reports tool calls as thread items, one `item/started` each.
pub(super) fn codex_activity(item: Option<&Value>) -> Option<String> {
    let item = item?;
    let line = match item.get("type").and_then(Value::as_str)? {
        "commandExecution" => format!("Bash: {}", item.get("command").and_then(command_text)?),
        "fileChange" => format!("Edit: {}", first_change_path(item.get("changes"))?),
        "mcpToolCall" => {
            let server = item.get("server").and_then(Value::as_str).unwrap_or("");
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("tool");
            if server.is_empty() { tool.to_string() } else { format!("{server}.{tool}") }
        }
        "webSearch" => format!("WebSearch: {}", item.get("query").and_then(Value::as_str).unwrap_or("")),
        "dynamicToolCall" => item.get("tool").and_then(Value::as_str).unwrap_or("tool").to_string(),
        _ => return None,
    };
    Some(clip_head(&line))
}

fn command_text(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        return Some(text.trim().to_string());
    }
    let argv: Vec<&str> = value.as_array()?.iter().filter_map(Value::as_str).collect();
    (!argv.is_empty()).then(|| argv.join(" "))
}

fn first_change_path(changes: Option<&Value>) -> Option<String> {
    let changes = changes?;
    if let Some(array) = changes.as_array() {
        return array.iter().find_map(|c| c.get("path").and_then(Value::as_str).map(str::to_string));
    }
    changes.as_object()?.keys().next().cloned()
}

/// Flatten whitespace and cap a line at [`MAX_ACTIVITY_LINE_CHARS`], keeping the head.
pub(super) fn clip_head(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= MAX_ACTIVITY_LINE_CHARS {
        return flat;
    }
    let head: String = flat.chars().take(MAX_ACTIVITY_LINE_CHARS.saturating_sub(1)).collect();
    format!("{head}…")
}

fn codex_decision_result(params: &Value, allow: bool) -> Value {
    let offered: Vec<&str> = params
        .get("availableDecisions")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let decision = if allow {
        "accept"
    } else if offered.is_empty() || offered.contains(&"decline") {
        "decline"
    } else {
        "cancel"
    };
    json!({ "decision": decision })
}

fn handle_codex_approval(
    stdin: &mut ChildStdin,
    approval: &WireApproval,
    policy: SessionExecutionPolicy,
    sink: &dyn SingleTurnSink,
) {
    let params = &approval.payload;
    let is_full = policy == SessionExecutionPolicy::Full;
    let (result_payload, denied): (Option<Value>, Option<(&str, &'static str)>) = match &approval.kind {
        WireApprovalKind::CommandExecution => {
            let cmd = params.get("command").and_then(command_text).unwrap_or_default();
            let allow = is_full
                || (policy == SessionExecutionPolicy::ReadOnly
                    && crate::execution_policy::command_allowed(&cmd));
            let denial = (!allow).then(|| match policy {
                SessionExecutionPolicy::ReadOnly => ("Bash", crate::execution_policy::LOOK_AROUND_REFUSAL),
                _ => ("Bash", crate::execution_policy::MEMORY_ONLY_REFUSAL),
            });
            (Some(codex_decision_result(params, allow)), denial)
        }
        WireApprovalKind::FileChange => (
            Some(codex_decision_result(params, is_full)),
            (!is_full).then(|| ("Edit", policy.refusal_message())),
        ),
        WireApprovalKind::Permissions => {
            let perms = if is_full {
                params.get("permissions").cloned().unwrap_or_else(|| json!({}))
            } else {
                json!({})
            };
            (
                Some(json!({ "permissions": perms, "scope": "turn" })),
                (!is_full).then(|| ("Permissions", policy.refusal_message())),
            )
        }
        WireApprovalKind::McpElicitation => (
            Some(json!({ "action": "decline", "content": Value::Null, "_meta": Value::Null })),
            (!is_full).then(|| ("MCP", policy.refusal_message())),
        ),
        WireApprovalKind::UserInput | WireApprovalKind::ToolUse | WireApprovalKind::Other(_) => (None, None),
    };
    if let Some((tool, reason)) = denied {
        sink.on_event(SingleTurnEvent::PolicyDenied { tool: tool.into(), reason: reason.into() });
    }
    let method = approval.tool_name.as_deref().unwrap_or("");
    let reply = match result_payload {
        Some(res) => json!({ "jsonrpc": "2.0", "id": approval.request_id, "result": res }),
        None => json!({
            "jsonrpc": "2.0",
            "id": approval.request_id,
            "error": { "code": -32601, "message": format!("unsupported server request in automation run: {method}") },
        }),
    };
    let _ = writeln!(stdin, "{reply}").and_then(|_| stdin.flush());
}

fn handle_claude_approval(
    stdin: &mut ChildStdin,
    approval: &WireApproval,
    policy: SessionExecutionPolicy,
    bot_home: &Path,
    sink: &dyn SingleTurnSink,
) {
    let request_id = approval.request_id.as_str().unwrap_or("").trim();
    if request_id.is_empty() {
        return;
    }
    let response = match &approval.kind {
        WireApprovalKind::ToolUse => {
            let tool_name = approval.tool_name.as_deref().unwrap_or("");
            let decision = match crate::execution_policy::claude_tool_allowed_in_home(
                policy,
                Some(bot_home),
                tool_name,
                &approval.payload,
            ) {
                Ok(()) => json!({ "behavior": "allow", "updatedInput": approval.payload }),
                Err(reason) => {
                    sink.on_event(SingleTurnEvent::PolicyDenied {
                        tool: tool_name.to_string(),
                        reason: reason.to_string(),
                    });
                    json!({ "behavior": "deny", "message": reason })
                }
            };
            json!({ "subtype": "success", "request_id": request_id, "response": decision })
        }
        WireApprovalKind::Other(subtype) => json!({
            "subtype": "error",
            "request_id": request_id,
            "error": format!("unsupported control request subtype: {subtype}"),
        }),
        _ => return,
    };
    let reply = json!({ "type": "control_response", "response": response });
    let _ = writeln!(stdin, "{reply}").and_then(|_| stdin.flush());
}

/// Session id passed to the CLI for a single-turn automation run (UUID for Claude).
pub(super) fn single_turn_cli_session_id(is_claude: bool, run_session_id: &str) -> String {
    if is_claude { crate::state::mint_uuid_v4() } else { run_session_id.to_string() }
}

pub(super) fn single_turn_spec(req: &SingleTurnRequest) -> Result<ValidatedLaunchSpec, String> {
    let (agent_str, is_claude) = match req.agent {
        ChatAgentKind::Pi => ("pi", false),
        ChatAgentKind::Claude => ("claude", true),
        ChatAgentKind::Codex => ("codex", false),
    };
    let run_session_id = if req.run_session_id.trim().is_empty() {
        crate::state::mint_id("bot-auto")
    } else {
        req.run_session_id.clone()
    };
    ValidatedLaunchSpec::build(LaunchSpecInput {
        tab_id: run_session_id.clone(),
        cwd: req.home_path.to_string_lossy().into_owned(),
        agent: Some(agent_str.to_string()),
        surface: LaunchSurface::Headless,
        permission: Some(req.permission.clone()),
        restricted: req.execution_policy != SessionExecutionPolicy::Full,
        session_file: None,
        session_id: Some(single_turn_cli_session_id(is_claude, &run_session_id)),
        fork_from: None,
        fresh: Some(true),
        provider: req.provider.clone(),
        model: req.model.clone(),
        split_pi_model_prefix: false,
        effort: req.effort.clone(),
        thinking_level: None,
        extra_args: Vec::new(),
        bot_id: Some(req.owner_id.clone()),
    })
}

fn send_initial_turn_frames(
    agent: Agent,
    stdin: &mut ChildStdin,
    spec: &super::ChatProcessSpec,
    guidance: Option<&str>,
    codex_mcp_config: &serde_json::Map<String, Value>,
    exec_policy: SessionExecutionPolicy,
    prompt: &str,
) -> Result<(), String> {
    if agent == Agent::Codex {
        let init = codex_initialize(1);
        let thread_req = codex_thread_request_with_options(2, spec, guidance, Some(codex_mcp_config), exec_policy);
        return writeln!(stdin, "{init}")
            .and_then(|_| writeln!(stdin, "{CODEX_INITIALIZED}"))
            .and_then(|_| writeln!(stdin, "{thread_req}"))
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("failed to initialize codex automation: {e}"));
    }
    if agent == Agent::Claude {
        writeln!(stdin, "{CLAUDE_INITIALIZE}")
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("failed to initialize claude automation: {e}"))?;
    }
    let payload = prompt_payload(agent, "bot-msg", prompt, &[]);
    writeln!(stdin, "{payload}")
        .and_then(|_| stdin.flush())
        .map_err(|e| format!("failed to send automation prompt: {e}"))
}

impl SingleTurnRunner for ChatSingleTurnRunner {
    fn run_single_turn(
        &self,
        req: SingleTurnRequest,
        sink: &dyn SingleTurnSink,
    ) -> Result<SingleTurnResult, String> {
        let validated = single_turn_spec(&req)?;
        let spec = validated.spec();
        let agent = parse_agent(spec)?;
        let run_session_id = spec.tab_id.clone();
        let ctx = crate::orchestration::LaunchContext::coordinator(&run_session_id);
        let guidance = agent_guidance(
            agent,
            Some(&ctx),
            None,
            spec.bot_id.as_deref(),
            Some(spec.tab_id.as_str()),
        );
        let mcp_runtime = prepare_session_mcp_runtime(agent, spec.bot_id.as_deref());
        let _claude_mcp_guard = TempFileGuard(mcp_runtime.claude_mcp_config_path.clone());
        let extra_env = spec
            .bot_id
            .as_deref()
            .map(|bot_id| crate::host_spi::env_for_session(bot_id, &spec.tab_id))
            .unwrap_or_default();
        let clear_env_keys = crate::host_spi::cleared_env_keys();
        let context = crate::agent_host::SingleTurnRunContext::from_runtime(
            extra_env,
            clear_env_keys,
            guidance,
            mcp_runtime,
        );
        if crate::agent_host::launch_active() {
            return crate::agent_host::run_single_turn_on_host(
                &crate::paths::user_data_dir(),
                req,
                context,
                sink,
            );
        }
        run_single_turn_with_context(req, context, sink)
    }
}

pub fn run_single_turn_with_context(
    req: SingleTurnRequest,
    context: crate::agent_host::SingleTurnRunContext,
    sink: &dyn SingleTurnSink,
) -> Result<SingleTurnResult, String> {
    let validated = single_turn_spec(&req)?;
    let spec = validated.spec();
    let agent = parse_agent(spec)?;
    let exec_policy = req.execution_policy;
    let run_session_id = spec.tab_id.clone();
    let bot_home = req.home_path.clone();
    let ctx = crate::orchestration::LaunchContext::coordinator(&run_session_id);
    let guidance = context.guidance.clone();
    let mcp_runtime = context.mcp_config();
    let extra_env: Vec<(String, String)> = context
        .extra_env
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let mut child = spawn_agent_with_env(
        spec,
        Some(&ctx),
        None,
        guidance.as_deref(),
        exec_policy,
        &mcp_runtime,
        Some(&extra_env),
        Some(&context.clear_env_keys),
    )?;
        let job = crate::job::join(child.id()).ok();
        let cleanup = |child: &mut Child| {
            if let Some(j) = job.as_ref() {
                j.terminate();
            }
            let _ = child.kill();
            let _ = child.wait();
        };

        let Some(mut stdin) = child.stdin.take() else {
            cleanup(&mut child);
            return Err("automation child missing stdin".into());
        };
        let Some(stdout) = child.stdout.take() else {
            cleanup(&mut child);
            return Err("automation child missing stdout".into());
        };

        let stderr_tail = Arc::new(Mutex::new(String::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail_buf = Arc::clone(&stderr_tail);
            thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let mut guard = tail_buf.lock_or_recover();
                    if !guard.is_empty() {
                        guard.push('\n');
                    }
                    guard.push_str(&line);
                    if guard.len() > 2048 {
                        let cut = guard.ceil_char_boundary(guard.len() - 2048);
                        guard.drain(..cut);
                    }
                }
            });
        }

        let (tx, rx) = mpsc::channel::<String>();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });

        if let Err(err) = send_initial_turn_frames(
            agent,
            &mut stdin,
            spec,
            guidance.as_deref(),
            &mcp_runtime.codex_mcp_config,
            exec_policy,
            &req.prompt,
        ) {
            cleanup(&mut child);
            return Err(err);
        }

        let deadline = Instant::now() + BOT_AUTOMATION_TIMEOUT;
        let mut codex_turn_sent = false;
        let mut codex_thread_id: Option<String> = None;
        let mut last_assistant_text = String::new();
        let mut stream_delta_buf = String::new();
        let mut finished = false;
        let mut run_err: Option<String> = None;
        let mut activity = Vec::new();
        let mut last_progress_emit = Instant::now() - Duration::from_secs(1);
        let progress_interval = Duration::from_millis(250);
        let mut emit_throttled_progress = |status: &str, text: &str| {
            if last_progress_emit.elapsed() >= progress_interval {
                last_progress_emit = Instant::now();
                sink.on_event(SingleTurnEvent::Progress {
                    phase: SingleTurnPhase::Streaming,
                    status_line: Some(status.to_string()),
                    text_preview: Some(truncate_preview(text, 220)),
                });
            }
        };

        'turn: while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let line = match rx.recv_timeout(remaining.min(Duration::from_millis(250))) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => {
                    if let Ok(Some(_)) = child.try_wait() {
                        break;
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(trimmed) else { continue; };

            for event in decode_wire_record(agent, &val) {
                match event {
                    NormalizedTurnEvent::SessionDiscovered { session_id, request_id }
                        if agent == Agent::Codex && !codex_turn_sent =>
                    {
                        if request_id.is_some() && request_id.as_ref().and_then(Value::as_u64) != Some(2) {
                            continue;
                        }
                        codex_thread_id = Some(session_id.clone());
                        let turn_req = codex_turn_request(&crate::state::mint_id("bot-turn"), &session_id, &req.prompt);
                        if let Err(e) = writeln!(stdin, "{turn_req}").and_then(|_| stdin.flush()) {
                            run_err = Some(format!("failed to send codex turn: {e}"));
                            finished = true;
                            break 'turn;
                        }
                        codex_turn_sent = true;
                        sink.on_event(SingleTurnEvent::Progress {
                            phase: SingleTurnPhase::Streaming,
                            status_line: Some("Codex thread started…".to_string()),
                            text_preview: None,
                        });
                    }
                    NormalizedTurnEvent::ApprovalRequested(approval) => match agent {
                        Agent::Codex => handle_codex_approval(&mut stdin, &approval, exec_policy, sink),
                        Agent::Claude => handle_claude_approval(&mut stdin, &approval, exec_policy, &bot_home, sink),
                        Agent::Pi => {}
                    },
                    NormalizedTurnEvent::TextDelta(delta) => {
                        stream_delta_buf.push_str(&delta);
                        emit_throttled_progress("Generating response…", &stream_delta_buf);
                    }
                    NormalizedTurnEvent::AssistantMessage { text, .. } => {
                        if !text.trim().is_empty() {
                            last_assistant_text = text.clone();
                        } else if agent == Agent::Pi && !stream_delta_buf.trim().is_empty() {
                            last_assistant_text = std::mem::take(&mut stream_delta_buf);
                        }
                        if agent == Agent::Codex || !last_assistant_text.trim().is_empty() {
                            let emitted = if agent == Agent::Codex { text } else { last_assistant_text.clone() };
                            sink.on_event(SingleTurnEvent::AssistantText { text: emitted });
                        }
                        if agent == Agent::Claude && !last_assistant_text.trim().is_empty() {
                            emit_throttled_progress("Claude responding…", &last_assistant_text);
                        }
                    }
                    NormalizedTurnEvent::ToolStarted { name, args, item_kind, .. } => {
                        let line = if item_kind.is_some() {
                            codex_activity(Some(&args))
                        } else {
                            activity_line(&name, (!args.is_null()).then_some(&args))
                        };
                        note_activity(&mut activity, line);
                        sink.on_event(SingleTurnEvent::ToolCall {
                            tool: name,
                            input: (!args.is_null()).then(|| args.to_string()),
                        });
                    }
                    NormalizedTurnEvent::ToolFinished { name, output, is_error: true, .. }
                        if agent == Agent::Pi =>
                    {
                        let tool = name.unwrap_or_else(|| "tool".to_string());
                        let detail = output
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| if output.is_null() { String::new() } else { output.to_string() });
                        let lower = detail.to_ascii_lowercase();
                        if lower.contains("read-only") || lower.contains("memory-only") || lower.contains("blocked by") {
                            sink.on_event(SingleTurnEvent::PolicyDenied { tool, reason: detail });
                        } else if !detail.trim().is_empty() {
                            sink.on_event(SingleTurnEvent::Error { message: format!("{tool}: {detail}") });
                        }
                    }
                    NormalizedTurnEvent::UsageObserved { usage, .. } => {
                        let emit = match agent {
                            Agent::Claude => usage.is_total_cost,
                            Agent::Pi | Agent::Codex => !usage.is_total_cost,
                        };
                        if emit {
                            emit_wire_usage_for_single_turn(&usage, sink);
                        }
                    }
                    NormalizedTurnEvent::ControlReply { ok: false, error, .. } if agent == Agent::Codex => {
                        run_err = Some(error.unwrap_or_else(|| "codex JSON-RPC error".to_string()));
                        finished = true;
                        break 'turn;
                    }
                    NormalizedTurnEvent::TurnError { message, fatal: true, .. } => {
                        run_err = Some(message);
                        finished = true;
                        break 'turn;
                    }
                    NormalizedTurnEvent::TurnEnded { will_retry: true, .. } => {}
                    NormalizedTurnEvent::TurnEnded { stop_reason, result_text, error, will_retry: false } => {
                        if stop_reason != TurnStopReason::Completed {
                            let default_msg = if agent == Agent::Codex {
                                "codex automation turn failed"
                            } else {
                                "automation execution returned an error"
                            };
                            run_err = Some(error.or(result_text).unwrap_or_else(|| default_msg.to_string()));
                        } else if let Some(res) = result_text.filter(|r| agent == Agent::Claude && !r.trim().is_empty()) {
                            last_assistant_text = res;
                        } else if last_assistant_text.trim().is_empty() && !stream_delta_buf.trim().is_empty() {
                            last_assistant_text = std::mem::take(&mut stream_delta_buf);
                        }
                        finished = true;
                        break 'turn;
                    }
                    _ => {}
                }
            }
        }

        drop(stdin);
        cleanup(&mut child);

        let stderr_note = stderr_tail.lock_or_recover().trim().to_string();
        if let Some(err) = run_err {
            sink.on_event(SingleTurnEvent::Error { message: err.clone() });
            if !stderr_note.is_empty() && !err.contains(&stderr_note) {
                return Err(format!("{err} | stderr: {}", truncate_preview(&stderr_note, 300)));
            }
            return Err(err);
        }
        if !finished && last_assistant_text.trim().is_empty() {
            let base = if Instant::now() >= deadline {
                "automation timed out without a final reply".to_string()
            } else {
                "automation exited without a final reply".to_string()
            };
            if !stderr_note.is_empty() {
                return Err(format!("{base} | stderr: {}", truncate_preview(&stderr_note, 300)));
            }
            return Err(base);
        }
        Ok(SingleTurnResult {
            reply_text: last_assistant_text,
            session_id: codex_thread_id.or(Some(run_session_id)),
            activity,
        })
    }
