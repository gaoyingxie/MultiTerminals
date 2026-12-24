//! Background reader, batcher, stderr collector, exit waiter and Codex/observer record tracking.

use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdout};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::lock::LockOrRecover;

use super::spec::Agent;
use super::{
    agent_kind, emit, ChatRpcEvent, Shared, Status, BATCH_MAX, BATCH_WINDOW, STDERR_KEEP,
    WAIT_POLL,
};

// --------------------------------------------------------------------- threads

/// Read stdout, parse one line at a time, and hand records to the batcher. A line that is not JSON becomes a `Bad` event rather than an error: one malformed frame must not end a conversation. Blank lines are skipped — Pi writes none, but a trailing newline at exit is normal.
pub(super) fn read_records(stdout: ChildStdout, shared: Arc<Shared>) {
    let (tx, rx) = mpsc::channel::<Value>();
    let batch_shared = Arc::clone(&shared);
    let batcher = thread::spawn(move || batch_loop(rx, batch_shared));

    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    continue;
                }
                match parse_record(trimmed) {
                    Ok(value) => {
                        let suppress = handle_record_observation(&shared, &value);
                        if !suppress && tx.send(value).is_err() {
                            break;
                        }
                    }
                    Err((line, error)) => emit(&shared, ChatRpcEvent::Bad { line, error }),
                }
            }
            Err(_) => break,
        }
    }
    // Dropping the sender ends the batcher; joining it flushes whatever it held before the process exit event can be seen by the renderer.
    drop(tx);
    let _ = batcher.join();
}

/// One stdout line as a record. Split out so the framing is testable without a child process: every Pi message is one JSON object per line, and nothing else.
pub(super) fn parse_record(line: &str) -> Result<Value, (String, String)> {
    match serde_json::from_str::<Value>(line) {
        Ok(value) if value.is_object() => Ok(value),
        Ok(_) => Err((line.to_string(), "not a JSON object".to_string())),
        Err(error) => Err((line.to_string(), error.to_string())),
    }
}

use mt_host::agent_wire::{decode_wire_record, NormalizedTurnEvent, WireUsage};

use super::observer::{apply_observation_to_status, observe_events, pi_ui_request_method, RecordObservation, TurnEndOutcome};

/// What an outstanding Codex request answers, for the requests whose answer moves [`Status`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CodexRequest {
    /// `thread/start`: an error is fatal because nothing falls back to a new thread.
    ThreadStart,
    /// `thread/resume`: a refused resume is retried by the surface with `thread/start`.
    ThreadResume,
    /// `turn/start`: an error answer means no turn will start, let alone end.
    Turn,
}

/// What a Codex record means for this process, before [`observe_record`] reads its turn signals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CodexRecord {
    Ours,
    /// About another thread in this process: a fork made for another tab, a sub-agent's. Its turns are not this tab's, so a finished sub-agent must not look like the worker finishing.
    Foreign,
    /// A `turn/start` that was refused: the turn it asked for never ran.
    TurnRefused(String),
    /// The request this process was waiting on got its answer.
    Resolved,
}

/// The bookkeeping Codex's records need and the shared observer cannot do: which thread this process is on, and what an answer means — a JSON-RPC answer does not say what was asked, so the answer is matched to the request `send` remembered.
#[cfg(test)]
pub(super) fn track_codex_record(status: &mut Status, record: &Value) -> CodexRecord {
    track_codex_record_for_surface(status, record, true)
}

pub(super) fn track_codex_record_for_surface(
    status: &mut Status,
    record: &Value,
    has_interactive_surface: bool,
) -> CodexRecord {
    let Some(method) = record.get("method").and_then(Value::as_str) else {
        return track_codex_answer(status, record, has_interactive_surface);
    };
    let params = record.get("params");
    if method == "thread/started" && status.codex_thread_id.is_none() {
        // The answer to `thread/start` names the same thread; this covers a thread opened by something other than `send`.
        status.codex_thread_id = params
            .and_then(|p| p.pointer("/thread/id"))
            .and_then(Value::as_str)
            .map(str::to_string);
    }
    if method == "serverRequest/resolved" {
        let asked = status
            .pending_control_request
            .as_ref()
            .and_then(|pending| pending.get("id"));
        if asked.is_some() && asked == params.and_then(|p| p.get("requestId")) {
            status.pending_control_request = None;
            return CodexRecord::Resolved;
        }
        return CodexRecord::Ours;
    }
    // A server request holds the turn whichever thread asked it, so it is always ours.
    if record.get("id").is_some() {
        return CodexRecord::Ours;
    }
    let thread = params.and_then(|p| p.get("threadId")).and_then(Value::as_str);
    match (thread, status.codex_thread_id.as_deref()) {
        (Some(thread), Some(ours)) if thread != ours => CodexRecord::Foreign,
        _ => CodexRecord::Ours,
    }
}

pub(super) fn track_codex_answer(
    status: &mut Status,
    record: &Value,
    has_interactive_surface: bool,
) -> CodexRecord {
    let Some(id) = record.get("id") else {
        return CodexRecord::Ours;
    };
    let Some(at) = status.codex_requests.iter().position(|(asked, _)| asked == id) else {
        return CodexRecord::Ours;
    };
    let (_, asked) = status.codex_requests.swap_remove(at);
    let error = record.get("error").map(|error| {
        error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Codex refused the request")
            .to_string()
    });
    match (asked, error) {
        (CodexRequest::ThreadStart | CodexRequest::ThreadResume, None) => {
            if let Some(thread) = record.pointer("/result/thread/id").and_then(Value::as_str) {
                status.codex_thread_id = Some(thread.to_string());
                status.codex_thread_error = None;
            }
            CodexRecord::Ours
        }
        (CodexRequest::ThreadStart, Some(message)) => {
            if status.codex_thread_id.is_none() {
                status.codex_thread_error = Some(message);
            }
            CodexRecord::Ours
        }
        (CodexRequest::ThreadResume, Some(message)) => {
            if has_interactive_surface {
                // An interactive surface answers a refused resume with thread/start. Keeping this non-fatal lets a prompt waiting for the thread continue on the new one instead of being dropped before the fallback finishes.
            } else if status.codex_thread_id.is_none() {
                // Headless workers and workflow steps have no UI surface to send thread/start; fail wait_for_codex_thread immediately with the real error.
                status.codex_thread_error = Some(message);
            }
            CodexRecord::Ours
        }
        (CodexRequest::Turn, Some(_)) if status.turn_active => CodexRecord::Ours,
        (CodexRequest::Turn, Some(message)) => CodexRecord::TurnRefused(message),
        (CodexRequest::Turn, None) => CodexRecord::Ours,
    }
}

/// The half of [`track_codex_record`] that sees requests going out.
pub(super) fn note_codex_request(status: &mut Status, request: &Value) {
    let kind = match request.get("method").and_then(Value::as_str) {
        Some("thread/start") => CodexRequest::ThreadStart,
        Some("thread/resume") => CodexRequest::ThreadResume,
        Some("turn/start") => {
            // The thread a surface starts a turn on is the tab's thread from then on: `/fork` moves the tab onto the copy without any `thread/start`.
            if let Some(thread) = request.pointer("/params/threadId").and_then(Value::as_str) {
                status.codex_thread_id = Some(thread.to_string());
            }
            CodexRequest::Turn
        }
        _ => return,
    };
    if let Some(id) = request.get("id") {
        status.codex_requests.push((id.clone(), kind));
    }
}

pub(super) fn extract_worker_usage_from_events(
    events: &[NormalizedTurnEvent],
) -> (Option<crate::orchestration::WorkerUsage>, Option<f64>) {
    for event in events {
        let NormalizedTurnEvent::UsageObserved { usage, .. } = event else {
            continue;
        };
        if usage.is_total_cost {
            return (None, usage.cost_usd.filter(|c| c.is_finite() && *c > 0.0));
        }
        let cost = usage.cost_usd.filter(|c| c.is_finite() && *c > 0.0).unwrap_or(0.0);
        if usage.has_tokens() || cost > 0.0 {
            return (
                Some(crate::orchestration::WorkerUsage {
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                    cache_read_tokens: usage.cache_read_tokens,
                    cache_write_tokens: usage.cache_write_tokens,
                    total_cost_usd: cost,
                }),
                None,
            );
        }
    }
    (None, None)
}

pub(super) fn emit_wire_usage_for_single_turn(
    usage: &WireUsage,
    sink: &dyn crate::host_spi::SingleTurnSink,
) {
    let cost_usd = usage.cost_usd.filter(|c| c.is_finite() && (*c > 0.0 || usage.is_total_cost));
    if !usage.has_tokens() && cost_usd.is_none() {
        return;
    }
    sink.on_event(crate::host_spi::SingleTurnEvent::Usage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_tokens: usage.cache_tokens(),
        cost_usd,
    });
}

#[cfg(test)]
pub(super) fn emit_worker_usage_for_single_turn(
    agent: Agent,
    record: &Value,
    sink: &dyn crate::host_spi::SingleTurnSink,
) {
    for event in decode_wire_record(agent, record) {
        if let NormalizedTurnEvent::UsageObserved { usage, .. } = event {
            emit_wire_usage_for_single_turn(&usage, sink);
            break;
        }
    }
}

pub(super) fn handle_record_observation(shared: &Shared, record: &Value) -> bool {
    let events = decode_wire_record(shared.agent, record);
    if shared.agent == Agent::Claude {
        for event in &events {
            if let NormalizedTurnEvent::ControlReply {
                request_id: Some(req_id),
                ok: true,
                payload,
                ..
            } = event
            {
                if req_id.as_str() == Some("initialize") {
                    if let Some(models) = payload.get("models").and_then(Value::as_array) {
                        crate::orchestration::cache_claude_models(models.clone());
                    }
                }
            }
        }
    }
    let has_interactive_surface = !shared.is_worker
        && !shared.is_workflow_step
        && shared.events.lock_or_recover().is_some();
    let codex = (shared.agent == Agent::Codex).then(|| {
        track_codex_record_for_surface(
            &mut shared.status.lock_or_recover(),
            record,
            has_interactive_surface,
        )
    });
    if shared.is_worker {
        let (usage_delta, total_cost_usd) = extract_worker_usage_from_events(&events);
        crate::orchestration::on_worker_activity(&shared.tab_id, usage_delta, total_cost_usd);
    } else if shared.is_workflow_step {
        let (usage_delta, total_cost_usd) = extract_worker_usage_from_events(&events);
        let mapped = usage_delta.map(|u| crate::host_spi::HostStepUsage {
            input_tokens: u.input_tokens,
            output_tokens: u.output_tokens,
            cache_read_tokens: u.cache_read_tokens,
            cache_write_tokens: u.cache_write_tokens,
            total_tokens: u
                .input_tokens
                .saturating_add(u.output_tokens)
                .saturating_add(u.cache_read_tokens)
                .saturating_add(u.cache_write_tokens),
        });
        crate::host_spi::on_step_activity(&shared.tab_id, mapped, total_cost_usd);
    }
    let agent_k = agent_kind(shared.agent);
    if crate::host_spi::on_stdout_json(
        agent_k,
        shared.usage_limit_target_id(),
        shared.bot_id.as_deref(),
        record,
    ) {
        shared.status.lock_or_recover().usage_limit_hit_in_turn = true;
    }
    let observation = match codex {
        // A sub-agent's turn costs this worker tokens, but is not its turn.
        Some(CodexRecord::Foreign) => return false,
        Some(CodexRecord::Resolved) => {
            shared.notify_approval_changed(false, None);
            return false;
        }
        Some(CodexRecord::TurnRefused(message)) => RecordObservation::TurnEnded {
            is_error: true,
            result_text: Some(message),
        },
        Some(CodexRecord::Ours) | None => {
            if shared.agent == Agent::Pi {
                if let Some(method) = pi_ui_request_method(record) {
                    RecordObservation::ApprovalRequested(Some(method.to_string()))
                } else {
                    observe_events(&events)
                }
            } else {
                observe_events(&events)
            }
        }
    };
    let turn_ended = match &observation {
        RecordObservation::ApprovalRequested(tool) => {
            shared.status.lock_or_recover().pending_control_request = Some(record.clone());
            shared.notify_approval_changed(true, tool.clone());
            None
        }
        RecordObservation::TurnStarted | RecordObservation::AssistantText(_) => {
            apply_observation_to_status(&mut shared.status.lock_or_recover(), observation);
            shared.notify_approval_changed(false, None);
            None
        }
        _ => apply_observation_to_status(&mut shared.status.lock_or_recover(), observation),
    };
    if let Some(TurnEndOutcome {
        is_error,
        final_text,
        hit_limit_in_turn,
    }) = turn_ended
    {
        let hit_limit = if hit_limit_in_turn {
            true
        } else if is_error {
            crate::host_spi::on_output_text(
                agent_k,
                shared.usage_limit_target_id(),
                shared.bot_id.as_deref(),
                &final_text,
            )
        } else {
            false
        };
        if !is_error && !hit_limit {
            crate::host_spi::on_turn_success(shared.usage_limit_target_id());
        }
        if shared.is_worker {
            shared.notify_approval_changed(false, None);
            crate::orchestration::on_worker_turn_end_with_limit(
                &shared.tab_id,
                &final_text,
                is_error,
                hit_limit,
            );
        } else if shared.is_workflow_step {
            shared.notify_approval_changed(false, None);
            crate::host_spi::on_step_turn_end(
                &shared.tab_id,
                &final_text,
                is_error,
                hit_limit,
            );
        } else {
            crate::orchestration::on_session_idle(&shared.orch_session_id);
            crate::host_spi::on_turn_end(&shared.orch_session_id);
        }
    }
    false
}

pub(super) fn batch_loop(rx: Receiver<Value>, shared: Arc<Shared>) {
    let mut batch: Vec<Value> = Vec::with_capacity(BATCH_MAX);
    loop {
        match rx.recv() {
            Ok(value) => batch.push(value),
            Err(_) => return,
        }
        // Fill for at most one window, so a single record still leaves promptly.
        while batch.len() < BATCH_MAX {
            match rx.recv_timeout(BATCH_WINDOW) {
                Ok(value) => batch.push(value),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        emit(
            &shared,
            ChatRpcEvent::Batch {
                records: std::mem::take(&mut batch),
            },
        );
    }
}

pub(super) fn read_stderr(stderr: std::process::ChildStderr, shared: Arc<Shared>) {
    let mut reader = BufReader::new(stderr);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
                if trimmed.is_empty() {
                    continue;
                }
                {
                    let mut status = shared.status.lock_or_recover();
                    if status.stderr.len() >= STDERR_KEEP {
                        status.stderr.remove(0);
                    }
                    status.stderr.push(trimmed.clone());
                }
                emit(&shared, ChatRpcEvent::Stderr { line: trimmed });
            }
            Err(_) => break,
        }
    }
}

/// Own the `Child` so `kill` and `wait` cannot race, record the code, tell the surface once, and take the whole tree down on the way out (the job, see job.rs).
pub(super) fn wait_for_exit(
    mut child: Child,
    kill_rx: Receiver<()>,
    shared: Arc<Shared>,
    tab: String,
    job: Option<crate::job::Job>,
    stdout_handle: thread::JoinHandle<()>,
    stderr_handle: thread::JoinHandle<()>,
) {
    // The job is terminated before the shim is killed, and confirmed empty after: `child.kill` alone ends the shim and leaves the agent (job.rs), and this is the thread that has to notice, because nothing else is watching the tree.
    let end_tree = |child: &mut Child| {
        if let Some(job) = job.as_ref() {
            job.terminate();
        }
        let _ = child.kill();
    };
    // Who ended the process, not just that it ended: "asked" is our own close, "dropped" means the registry entry vanished while the child lived (a re-open that found a dying entry), and "self" is the agent exiting on its own. On Windows a kill surfaces as code 1, which reads like a crash.
    let (reason, code) = loop {
        match kill_rx.recv_timeout(WAIT_POLL) {
            Ok(()) => {
                end_tree(&mut child);
                break ("asked", child.wait().ok().and_then(|status| status.code()));
            }
            Err(RecvTimeoutError::Timeout) => match child.try_wait() {
                Ok(Some(status)) => break ("self", status.code()),
                Ok(None) => {}
                Err(_) => break ("self", None),
            },
            Err(RecvTimeoutError::Disconnected) => {
                end_tree(&mut child);
                break ("dropped", child.wait().ok().and_then(|status| status.code()));
            }
        }
    };

    // A shim that exited says nothing about what it started: the job was created to take the tree, so the tree has to be empty before the next surface may start an agent on this session. A job that did not empty is worth a line rather than a silent assumption.
    let mut tree_empty = true;
    if let Some(job) = job.as_ref() {
        if !job.wait_empty(Duration::from_secs(3)) {
            tree_empty = false;
            crate::log::log(
                "chat",
                "closed a chat process but its job did not empty",
                Some(&format!(
                    "tab={tab} reason={reason} left={}",
                    job.count().map_or(-1, i64::from)
                )),
            );
        }
    }

    // Flush the stdout batcher and final stderr lines before emitting `Exit`, unless a descendant escaped the job and is still holding the pipe open.
    if tree_empty {
        let _ = stdout_handle.join();
        let _ = stderr_handle.join();
    }

    // The agent's last words on stderr are usually the only explanation the CLI left behind, so the exit line carries them rather than just the code.
    let tail = {
        let status = shared.status.lock_or_recover();
        status
            .stderr
            .iter()
            .rev()
            .take(3)
            .rev()
            .cloned()
            .collect::<Vec<String>>()
            .join(" | ")
    };
    crate::log::log(
        "chat",
        "the chat process exited",
        Some(&format!(
            "tab={tab} reason={reason} code={code:?} stderr={}",
            if tail.is_empty() { "-" } else { &tail }
        )),
    );

    let (last_assistant_text, last_turn_error, hit_limit_in_turn) = {
        let mut status = shared.status.lock_or_recover();
        status.running = false;
        status.working = false;
        status.code = code;
        (
            status.last_assistant_text.clone(),
            status.last_turn_error.take(),
            std::mem::replace(&mut status.usage_limit_hit_in_turn, false),
        )
    };
    emit(&shared, ChatRpcEvent::Exit { code });
    if let Some(mcp_path) = shared.claude_mcp_config_path.lock_or_recover().take() {
        let _ = std::fs::remove_file(mcp_path);
    }
    if code != Some(0) && !tail.is_empty() {
        let _ = crate::host_spi::on_output_text(
            agent_kind(shared.agent),
            shared.usage_limit_target_id(),
            shared.bot_id.as_deref(),
            &tail,
        );
    }
    let user_ended = matches!(reason, "asked" | "stopped" | "cancelled");
    if shared.is_worker {
        if !user_ended {
            if let Some(err) = last_turn_error {
                crate::orchestration::on_worker_turn_end_with_limit(
                    &tab,
                    &err,
                    true,
                    hit_limit_in_turn,
                );
            }
        }
        crate::orchestration::on_worker_exit(&tab, code, &tail, reason, &last_assistant_text);
    } else if shared.is_workflow_step {
        if !user_ended {
            if let Some(err) = last_turn_error {
                crate::host_spi::on_step_turn_end(&tab, &err, true, hit_limit_in_turn);
            }
        }
        crate::host_spi::on_step_exit(&tab, code, &tail, reason, &last_assistant_text);
    } else {
        crate::orchestration::on_parent_exit(&shared.orch_session_id);
    }
}

