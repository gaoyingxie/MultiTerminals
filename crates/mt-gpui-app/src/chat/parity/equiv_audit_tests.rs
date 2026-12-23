use super::*;
use mt_gpui_chat::model::delivery::AttemptState;
use mt_gpui_chat::model::task_dock::custom_todo_snapshot;
use mt_gpui_chat::model::types::ChatUsage;
use mt_gpui_chat::view::state::{ApprovalAction, ChatMessage, Role};
use serde_json::json;

fn live_session(agent: AgentKind) -> ChatSessionState {
    let mut s = ChatSessionState::new("tab-1", agent, "C:/work");
    s.set_started();
    s
}

fn send_lines(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::SendLine(l) => Some(l.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn p0_5_pi_turn_end_stays_busy_mid_tool_loop_until_agent_settled() {
    let mut s = live_session(AgentKind::Pi);
    let _ = s.send("initial");
    let _ = s.send("queued-follow-up");
    assert_eq!(s.queue.len(), 1);

    s.apply_record(&json!({ "type": "agent_start" }));
    let mid = s.apply_record(&json!({
        "type": "turn_end",
        "message": { "role": "assistant", "stopReason": "toolUse" }
    }));
    assert!(mid.is_empty(), "intermediate turn_end must not drain queue");
    assert!(s.busy, "intermediate turn_end must keep busy = true");
    assert_eq!(s.queue.len(), 1);

    let settled = s.apply_record(&json!({ "type": "agent_settled", "aborted": false }));
    assert_eq!(
        settled,
        vec![Effect::SendPrompt {
            agent: AgentKind::Pi,
            text: "queued-follow-up".into()
        }]
    );
}

#[test]
fn p0_6_pi_empty_queue_update_does_not_wipe_local_queue() {
    let mut s = live_session(AgentKind::Pi);
    s.busy = true;
    let _ = s.send("one");
    let _ = s.send("two");
    s.apply_record(&json!({
        "type": "queue_update",
        "steering": [],
        "followUp": []
    }));
    assert_eq!(s.queue.len(), 2);
    assert_eq!(s.queue[0].text, "one");
    assert_eq!(s.queue[1].text, "two");
}

#[test]
fn p0_8_failed_turns_hold_queue_and_held_actions_resume_send_one_discard() {
    // Claude failure holds queued prompts instead of auto-draining.
    let mut c = live_session(AgentKind::Claude);
    let _ = c.send("first");
    let _ = c.send("second");
    let _ = c.send("third");
    let drained = c.apply_record(&json!({
        "type": "result",
        "is_error": true,
        "result": "boom"
    }));
    assert!(drained.is_empty(), "failed Claude turn must not drain queue");
    assert!(c.queue.is_empty());
    assert_eq!(c.delivery.held().len(), 2);

    let one = c.take_held_one().expect("send one");
    assert_eq!(one.text, "second");
    assert_eq!(c.delivery.held().len(), 1);

    let rest = c.take_all_held();
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].text, "third");
    assert!(c.delivery.held().is_empty());
    assert!(!c.queue_paused);

    // Codex failure holds queue and discard_held announces discarded count.
    let mut x = live_session(AgentKind::Codex);
    x.codex_thread_id = Some("th-1".into());
    x.busy = true;
    let _ = x.send("queued-a");
    let _ = x.send("queued-b");
    let drained = x.apply_record(&json!({
        "method": "turn/completed",
        "params": { "threadId": "th-1", "turn": { "id": "t1", "status": "failed", "error": { "message": "oops" } } }
    }));
    assert!(drained.is_empty());
    assert_eq!(x.delivery.held().len(), 2);
    assert_eq!(x.discard_held(), 2);
    assert!(x.messages.iter().any(|m| m.text == "Discarded 2 held messages."));
}

#[test]
fn p0_9_codex_abort_sends_turn_interrupt_and_defers_before_turn_started() {
    let mut s = live_session(AgentKind::Codex);
    s.codex_thread_id = Some("th-1".into());
    s.apply_record(&json!({
        "method": "turn/started",
        "params": { "threadId": "th-1", "turn": { "id": "turn-42" } }
    }));
    let effects = s.abort();
    let lines = send_lines(&effects);
    assert_eq!(lines.len(), 1);
    let req: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(req["method"], "turn/interrupt");
    assert_eq!(req["params"]["threadId"], "th-1");
    assert_eq!(req["params"]["turnId"], "turn-42");

    // Abort before turn/started defers until turn/started arrives.
    let mut s2 = live_session(AgentKind::Codex);
    s2.codex_thread_id = Some("th-2".into());
    assert!(s2.abort().is_empty());
    assert!(s2.codex_interrupt_requested);
    let deferred = s2.apply_record(&json!({
        "method": "turn/started",
        "params": { "threadId": "th-2", "turn": { "id": "turn-99" } }
    }));
    let req2: Value = serde_json::from_str(&send_lines(&deferred)[0]).unwrap();
    assert_eq!(req2["method"], "turn/interrupt");
    assert_eq!(req2["params"]["turnId"], "turn-99");
}

#[test]
fn p0_10_claude_ask_user_question_and_codex_request_user_input_collect_real_answers() {
    // Claude AskUserQuestion with 2 questions.
    let mut c = live_session(AgentKind::Claude);
    c.apply_record(&json!({
        "type": "control_request",
        "request_id": "req-q1",
        "request": {
            "subtype": "can_use_tool",
            "tool_name": "AskUserQuestion",
            "input": {
                "questions": [
                    {
                        "header": "DB",
                        "question": "Which database?",
                        "options": [
                            { "label": "SQLite" },
                            { "label": "Postgres" }
                        ]
                    },
                    {
                        "question": "Schema name?",
                        "options": [{ "label": "public" }]
                    }
                ]
            }
        }
    }));
    assert_eq!(c.approval.as_ref().unwrap().prompt.options[1].label, "Postgres");
    assert_eq!(c.approval.as_ref().unwrap().prompt.title, "(1/2) DB: Which database?");
    assert_ne!(c.approval.as_ref().unwrap().prompt.title, "Permission required");
    let step1 = c
        .resolve_approval(&ApprovalAction::Choose { index: 1, keys: String::new() })
        .unwrap();
    assert!(step1.is_empty(), "first question advances to second without sending yet");
    assert!(c.approval.is_some());
    assert_eq!(c.approval.as_ref().unwrap().prompt.title, "(2/2) Schema name?");
    let step2 = c
        .resolve_approval(&ApprovalAction::Custom("custom_schema".into()))
        .unwrap();
    let reply: Value = serde_json::from_str(&send_lines(&step2)[0]).unwrap();
    assert_eq!(reply["response"]["response"]["behavior"], "allow");
    assert_eq!(
        reply["response"]["response"]["updatedInput"]["answers"]["Which database?"],
        "Postgres"
    );
    assert_eq!(
        reply["response"]["response"]["updatedInput"]["answers"]["Schema name?"],
        "custom_schema"
    );

    // Codex item/tool/requestUserInput with 2 questions.
    let mut x = live_session(AgentKind::Codex);
    x.apply_record(&json!({
        "jsonrpc": "2.0",
        "id": 77,
        "method": "item/tool/requestUserInput",
        "params": {
            "questions": [
                { "id": "q1", "question": "Pick mode", "options": [{ "label": "Fast" }, { "label": "Thorough" }] },
                { "id": "q2", "question": "Extra note", "options": [{ "label": "None" }] }
            ]
        }
    }));
    assert_eq!(x.approval.as_ref().unwrap().prompt.options[1].label, "Thorough");
    assert_eq!(x.approval.as_ref().unwrap().prompt.title, "(1/2) Pick mode");
    assert_ne!(x.approval.as_ref().unwrap().prompt.title, "Permission required");
    let _ = x
        .resolve_approval(&ApprovalAction::Choose { index: 1, keys: String::new() })
        .unwrap();
    assert_eq!(x.approval.as_ref().unwrap().prompt.title, "(2/2) Extra note");
    let done = x
        .resolve_approval(&ApprovalAction::Custom("check edge cases".into()))
        .unwrap();
    let xreply: Value = serde_json::from_str(&send_lines(&done)[0]).unwrap();
    assert_eq!(xreply["id"], 77);
    assert_eq!(xreply["result"]["answers"]["q1"]["answers"][0], "Thorough");
    assert_eq!(xreply["result"]["answers"]["q2"]["answers"][0], "check edge cases");
}

#[test]
fn p0_11_claude_parent_tool_use_id_routes_to_subagent_trace_not_main_timeline() {
    let mut c = live_session(AgentKind::Claude);
    c.apply_record(&json!({
        "type": "assistant",
        "message": {
            "content": [{
                "type": "tool_use",
                "id": "sub-1",
                "name": "Agent",
                "input": { "description": "Inspect auth", "prompt": "check auth" }
            }]
        }
    }));
    assert_eq!(c.messages.len(), 1);
    c.apply_record(&json!({
        "type": "assistant",
        "parent_tool_use_id": "sub-1",
        "message": {
            "content": [
                { "type": "text", "text": "Checking files..." },
                { "type": "tool_use", "id": "child-tool-1", "name": "Read", "input": { "path": "a.rs" } }
            ]
        }
    }));
    c.apply_record(&json!({
        "type": "user",
        "parent_tool_use_id": "sub-1",
        "message": {
            "content": [{
                "type": "tool_result",
                "tool_use_id": "child-tool-1",
                "content": "fn main() {}"
            }]
        }
    }));
    assert_eq!(c.messages.len(), 1, "subagent child frames must not leak into main timeline");
    let tool = c.messages[0].tool.as_ref().unwrap();
    assert_eq!(tool.trace.len(), 2);
    assert_eq!(tool.trace[1].output.as_deref(), Some("fn main() {}"));
}

#[test]
fn p0_12_pi_new_session_does_not_print_rewound_and_requests_get_state() {
    let mut p = live_session(AgentKind::Pi);
    let cmd_effects = p.run_own_command("/new", true).unwrap();
    let req: Value = serde_json::from_str(&send_lines(&cmd_effects)[0]).unwrap();
    let id = req["id"].as_str().unwrap();
    let after = p.apply_record(&json!({
        "type": "response",
        "id": id,
        "command": "new_session",
        "success": true,
        "data": {}
    }));
    assert!(!p.messages.iter().any(|m| m.text.contains("Rewound")));
    let lines = send_lines(&after);
    assert!(lines.iter().any(|l| l.contains("\"get_state\"")));
    assert!(lines.iter().any(|l| l.contains("\"get_session_stats\"")));
}

#[test]
fn p0_13_codex_turn_start_carries_full_interactive_params_and_handles_error() {
    let mut x = live_session(AgentKind::Codex);
    x.codex_thread_id = Some("th-live".into());
    x.permission = ChatPermission::Manual;
    x.model = Some("gpt-5".into());
    x.effort = Some("high".into());
    let effects = x.send("run tests");
    let lines = send_lines(&effects);
    assert_eq!(lines.len(), 1);
    let req: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(req["method"], "turn/start");
    assert_eq!(req["params"]["threadId"], "th-live");
    assert_eq!(req["params"]["model"], "gpt-5");
    assert_eq!(req["params"]["effort"], "high");
    assert!(req["params"]["approvalPolicy"].is_string());
    assert!(req["params"]["sandboxPolicy"].is_object());
    assert_eq!(
        req["params"]["clientUserMessageId"].as_str(),
        x.pending_send.as_deref()
    );

    // Refusal clears busy and marks delivery Failed.
    let req_id = req["id"].as_u64().unwrap();
    x.apply_codex_response(&json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "error": { "message": "quota exceeded" }
    }));
    assert!(!x.busy);
    assert_eq!(x.delivery.open()[0].state, AttemptState::Failed);
}

#[test]
fn p0_14_on_send_failed_clears_busy_and_marks_delivery_failed() {
    let mut s = live_session(AgentKind::Pi);
    let _ = s.send("hello");
    assert!(s.busy);
    s.on_send_failed("broken pipe");
    assert!(!s.busy);
    assert_eq!(s.delivery.open()[0].state, AttemptState::Failed);
    assert!(s.messages.iter().any(|m| m.text.contains("Sending failed: broken pipe")));
}

#[test]
fn p1_3_claude_allow_always_auto_allows_subsequent_calls() {
    let mut c = live_session(AgentKind::Claude);
    c.apply_record(&json!({
        "type": "control_request",
        "request_id": "r1",
        "request": { "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "ls" } }
    }));
    let _ = c
        .resolve_approval(&ApprovalAction::Choose { index: 1, keys: String::new() })
        .unwrap();
    assert!(c.claude_allow_always.contains("Bash"));

    let auto = c.apply_record(&json!({
        "type": "control_request",
        "request_id": "r2",
        "request": { "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "pwd" } }
    }));
    assert!(c.approval.is_none());
    let reply: Value = serde_json::from_str(&send_lines(&auto)[0]).unwrap();
    assert_eq!(reply["response"]["request_id"], "r2");
    assert_eq!(reply["response"]["response"]["behavior"], "allow");
}

#[test]
fn p1_4_codex_thread_filter_resolved_request_id_and_multi_assistant_rows() {
    let mut x = live_session(AgentKind::Codex);
    x.codex_thread_id = Some("th-mine".into());

    // Foreign thread notification is ignored.
    x.apply_record(&json!({
        "method": "turn/started",
        "params": { "threadId": "th-other", "turn": { "id": "t-other" } }
    }));
    assert!(!x.busy);

    // serverRequest/resolved clears approval using params.requestId.
    x.apply_record(&json!({
        "jsonrpc": "2.0",
        "id": 55,
        "method": "item/commandExecution/requestApproval",
        "params": { "command": "echo hi" }
    }));
    assert!(x.approval.is_some());
    x.apply_record(&json!({
        "method": "serverRequest/resolved",
        "params": { "requestId": 55 }
    }));
    assert!(x.approval.is_none());

    // Two non-streamed agentMessage completions stay separate rows.
    x.apply_record(&json!({
        "method": "item/completed",
        "params": { "threadId": "th-mine", "item": { "id": "a1", "type": "agentMessage", "text": "First reply" } }
    }));
    x.apply_record(&json!({
        "method": "item/completed",
        "params": { "threadId": "th-mine", "item": { "id": "a2", "type": "agentMessage", "text": "Second reply" } }
    }));
    let assistants: Vec<&str> = x
        .messages
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .map(|m| m.text.as_str())
        .collect();
    assert_eq!(assistants, vec!["First reply", "Second reply"]);
}

#[test]
fn p1_9_unowned_slash_commands_are_not_swallowed() {
    let mut claude = live_session(AgentKind::Claude);
    assert_eq!(
        claude.run_own_command("/compact", true),
        Some(vec![Effect::SendPrompt { agent: AgentKind::Claude, text: "/compact".into() }])
    );
    assert!(claude.run_own_command("/review", true).is_none());
    assert!(claude.run_own_command("/fork", true).is_none());
    assert!(claude.run_own_command("/thinking high", true).is_none());
    assert!(claude.run_own_command("/model", true).is_none());

    let mut pi = live_session(AgentKind::Pi);
    assert!(pi.run_own_command("/review", true).is_none());
    assert!(pi.run_own_command("/fork", true).is_none());
}

#[test]
fn p1_10_claude_missing_protocol_handlers_and_permission_hint() {
    let mut c = live_session(AgentKind::Claude);
    c.permission = ChatPermission::Manual;
    let _ = c.send("hello");
    c.apply_record(&json!({
        "type": "command_lifecycle",
        "state": "started"
    }));
    assert!(c.delivery.open().is_empty());

    // Permission-denied tool_result raises hint_bar with Switch to Auto action.
    c.apply_record(&json!({
        "type": "assistant",
        "message": { "content": [{ "type": "tool_use", "id": "t1", "name": "Bash", "input": {} }] }
    }));
    c.apply_record(&json!({
        "type": "user",
        "message": {
            "content": [{
                "type": "tool_result",
                "tool_use_id": "t1",
                "is_error": true,
                "content": "Claude requested permissions to use Bash, but you haven't granted it yet."
            }]
        }
    }));
    let hint = c.hint_bar.as_ref().expect("permission hint bar");
    assert_eq!(hint.action_id.as_deref(), Some("permission:auto"));

    // Interrupted result with is_error=true does NOT mark error.
    c.apply_record(&json!({
        "type": "result",
        "is_error": true,
        "terminal_reason": "aborted_streaming"
    }));
    assert!(c.error.is_none());

    // Non-success subtype without is_error=true DOES mark error.
    c.apply_record(&json!({
        "type": "result",
        "is_error": false,
        "subtype": "error_max_turns"
    }));
    assert!(c.error.is_some());

    // conversation_reset clears messages & hint_bar.
    c.apply_record(&json!({ "type": "system", "subtype": "conversation_reset" }));
    assert!(c.messages.is_empty());
    assert!(c.hint_bar.is_none());
}

#[test]
fn p1_11_codex_notifications_and_will_retry_error() {
    let mut x = live_session(AgentKind::Codex);
    x.codex_thread_id = Some("th-1".into());
    x.apply_record(&json!({
        "method": "thread/tokenUsage/updated",
        "params": {
            "threadId": "th-1",
            "tokenUsage": {
                "modelContextWindow": 200000,
                "last": { "inputTokens": 1000, "outputTokens": 500, "cachedInputTokens": 200, "totalTokens": 1500 }
            }
        }
    }));
    assert!(x.usage.is_some());

    x.apply_record(&json!({
        "method": "turn/plan/updated",
        "params": {
            "threadId": "th-1",
            "plan": [{ "step": "Run unit tests", "status": "in_progress" }]
        }
    }));
    assert_eq!(x.task_dock.current().unwrap().tasks[0].label, "Run unit tests");

    x.apply_record(&json!({
        "method": "thread/name/updated",
        "params": { "threadId": "th-1", "threadName": "Fix auth bug" }
    }));
    assert_eq!(x.title, "Fix auth bug");

    x.apply_record(&json!({
        "method": "warning",
        "params": { "threadId": "th-1", "message": "MCP slow" }
    }));
    assert!(x.messages.iter().any(|m| m.text == "MCP slow"));

    x.apply_record(&json!({
        "method": "error",
        "params": { "threadId": "th-1", "willRetry": true, "error": { "message": "transient 502" } }
    }));
    assert!(x.error.is_none(), "willRetry error must not mark session failed");
    assert!(x.messages.iter().any(|m| m.text == "Retrying: transient 502"));
}

#[test]
fn p1_14_steer_emits_agent_specific_wire_frames() {
    let mut p = live_session(AgentKind::Pi);
    p.busy = true;
    let pe = p.steer("focus on tests");
    let pv: Value = serde_json::from_str(&send_lines(&pe)[0]).unwrap();
    assert_eq!(pv["type"], "prompt");
    assert_eq!(pv["streamingBehavior"], "steer");

    let mut x = live_session(AgentKind::Codex);
    x.codex_thread_id = Some("th-1".into());
    x.current_codex_turn_id = Some("t-1".into());
    x.busy = true;
    let xe = x.steer("stop and check");
    let xv: Value = serde_json::from_str(&send_lines(&xe)[0]).unwrap();
    assert_eq!(xv["method"], "turn/steer");
    assert_eq!(xv["params"]["expectedTurnId"], "t-1");
}

#[test]
fn p2_5_and_p2_7_codex_dev_instructions_stderr_and_pi_thinking_set_status() {
    let mut x = live_session(AgentKind::Codex);
    x.codex_thread_id = Some("th-1".into());
    x.codex_developer_instructions = Some("custom dev guide".into());
    let new_eff = x.run_own_command("/new", true).unwrap();
    let req: Value = serde_json::from_str(&send_lines(&new_eff)[0]).unwrap();
    assert_eq!(req["params"]["developerInstructions"], "custom dev guide");

    let fork_eff = x.start_codex_fork("t1", "branch");
    let freq: Value = serde_json::from_str(&send_lines(&fork_eff)[0]).unwrap();
    assert_eq!(freq["params"]["developerInstructions"], "custom dev guide");

    x.status = "Idle".into();
    x.on_stderr("MCP server noisy log");
    assert_eq!(x.status, "Idle");

    let mut p = live_session(AgentKind::Pi);
    p.apply_record(&json!({ "type": "thinking_level_changed", "level": "medium" }));
    assert_eq!(p.thinking_level.as_deref(), Some("medium"));
    p.apply_record(&json!({
        "type": "extension_ui_request",
        "method": "setStatus",
        "statusKey": "custom",
        "statusText": "Working on index"
    }));
    assert_eq!(p.status, "Working on index");
    p.apply_record(&json!({
        "type": "extension_ui_request",
        "method": "setStatus",
        "statusKey": "custom",
        "statusText": ""
    }));
    assert_eq!(p.status, "Idle");
}
#[test]
fn p0_13_fresh_codex_buffers_first_turn_until_thread_id_then_flushes_full_params() {
    let mut x = live_session(AgentKind::Codex);
    x.permission = ChatPermission::Manual;
    x.model = Some("gpt-5".into());
    x.effort = Some("high".into());
    let effects = x.send("run tests");
    assert!(send_lines(&effects).is_empty(), "no turn before the thread exists");
    assert!(x.pending_codex_turn.is_some());
    assert!(x.busy);
    let send_id = x.pending_send.clone().expect("outbound send id");

    x.codex_requests.push((4242, "thread/start".into()));
    let effects = x.apply_codex_response(&json!({
        "jsonrpc": "2.0",
        "id": 4242,
        "result": { "thread": { "id": "th-new" } }
    }));
    let lines = send_lines(&effects);
    assert_eq!(lines.len(), 1);
    let req: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(req["method"], "turn/start");
    assert_eq!(req["params"]["threadId"], "th-new");
    assert_eq!(req["params"]["model"], "gpt-5");
    assert_eq!(req["params"]["effort"], "high");
    assert!(req["params"]["approvalPolicy"].is_string());
    assert!(req["params"]["sandboxPolicy"].is_object());
    assert_eq!(req["params"]["input"][0]["text"], "run tests");
    assert_eq!(req["params"]["clientUserMessageId"].as_str(), Some(send_id.as_str()));
    assert!(x.pending_codex_turn.is_none());

    // The thread/started notification can also confirm the id and release the turn.
    let mut y = live_session(AgentKind::Codex);
    let _ = y.send("hello");
    assert!(y.pending_codex_turn.is_some());
    let effects = y.apply_record(&json!({
        "method": "thread/started",
        "params": { "thread": { "id": "th-evt" } }
    }));
    let lines = send_lines(&effects);
    assert_eq!(lines.len(), 1);
    let req: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(req["method"], "turn/start");
    assert_eq!(req["params"]["threadId"], "th-evt");
    assert!(y.pending_codex_turn.is_none());
}

#[test]
fn p0_13_fresh_codex_thread_start_error_fails_the_buffered_turn() {
    let mut x = live_session(AgentKind::Codex);
    let _ = x.send("hello");
    x.codex_requests.push((77, "thread/start".into()));
    let effects = x.apply_codex_response(&json!({
        "jsonrpc": "2.0",
        "id": 77,
        "error": { "message": "denied" }
    }));
    assert!(send_lines(&effects).is_empty());
    assert!(!x.busy);
    assert!(x.pending_codex_turn.is_none());
    assert!(x.error.as_deref().is_some_and(|e| e.contains("denied")));
}

#[test]
fn codex_initialize_error_fails_the_buffered_turn() {
    let mut x = live_session(AgentKind::Codex);
    let _ = x.send("hello");
    x.codex_requests.push((78, "initialize".into()));
    let effects = x.apply_codex_response(&json!({
        "jsonrpc": "2.0",
        "id": 78,
        "error": { "message": "initialize denied" }
    }));
    assert!(send_lines(&effects).is_empty());
    assert!(!x.busy);
    assert!(x.pending_codex_turn.is_none());
    assert!(x
        .error
        .as_deref()
        .is_some_and(|e| e.contains("initialize denied")));
}

#[test]
fn async_loaded_history_restores_usage_and_pi_tasks_without_overwriting_live_turns() {
    let tasks = custom_todo_snapshot(&json!([
        { "subject": "Run tests", "status": "pending" }
    ]))
    .expect("todo snapshot");
    let usage = ChatUsage {
        context: 12.0,
        window: 200.0,
        percent: 6.0,
        input: 10.0,
        output: 2.0,
        cache_read: 0.0,
        cache_write: 0.0,
        tps: None,
        cache_hit_rate: None,
        estimated: None,
    };
    let mut s = live_session(AgentKind::Pi);
    let count = s.apply_loaded_history_data(LoadedHistory {
        messages: vec![ChatMessage::new(Role::User, "earlier prompt")],
        usage: Some(usage.clone()),
        tasks: Some(tasks.clone()),
    });
    assert_eq!(count, 1);
    assert_eq!(s.usage, Some(usage.clone()));
    assert_eq!(
        s.task_dock.current().unwrap().tasks[0].label,
        "Run tests"
    );

    let mut live = live_session(AgentKind::Pi);
    live.messages = vec![ChatMessage::new(Role::User, "live turn")];
    let count = live.apply_loaded_history_data(LoadedHistory {
        messages: vec![ChatMessage::new(Role::User, "stale")],
        usage: Some(usage),
        tasks: Some(tasks),
    });
    assert_eq!(count, 0);
    assert!(live.usage.is_none());
    assert!(live.task_dock.current().is_none());
    assert_eq!(live.messages[0].text, "live turn");
}
