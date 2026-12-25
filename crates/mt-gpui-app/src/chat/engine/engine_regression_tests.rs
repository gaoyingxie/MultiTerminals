//! Regression tests for E1-E7 engine lifecycle, turn clocks, Codex compact,
//! steer rows, turn-metadata preservation, busy hints, and watermark loading.

use super::*;
use mt_gpui_chat::model::timeline::ChatToolState;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("mt-e-tests-{label}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn started_session(agent: AgentKind) -> ChatSessionState {
    let mut s = ChatSessionState::new(format!("test-{}", agent.command()), agent, "C:/work");
    s.set_started();
    s
}

fn assert_no_live_rows(s: &ChatSessionState) {
    for m in &s.messages {
        assert_ne!(m.status, MessageStatus::Streaming, "unexpected Streaming row: {m:?}");
        assert!(m.tool.as_ref().is_none_or(|t| !t.running), "unexpected running tool: {m:?}");
    }
}

// ---------------------------------------------------------------- E1

#[test]
fn e1_on_exit_settles_streaming_tools_reasoning_and_running_flags() {
    let mut s = started_session(AgentKind::Claude);
    s.echo_user("run tools");
    s.start_tool(Some("tool-a"), "Bash", None);
    s.push_reasoning_delta("thinking hard");
    s.push_assistant_delta("partial answer");
    // A tool row left in Streaming with running=false used to slip through settle_running.
    let mut stale_tool = ChatToolState::new("tool-stale", "Read");
    stale_tool.running = false;
    s.messages.push(
        ChatMessage::new(Role::Tool, "Tool: Read")
            .with_tool(stale_tool)
            .with_status(MessageStatus::Streaming)
            .with_timestamp_ms(100),
    );
    assert!(s.messages.iter().any(|m| m.status == MessageStatus::Streaming));

    s.on_exit(Some(1));
    assert!(!s.busy);
    assert_eq!(s.exited, Some(Some(1)));
    assert_no_live_rows(&s);
    assert!(s.live_turn_started_ms.is_none());
}

#[test]
fn e1_turn_end_and_history_loads_settle_leftover_running_state() {
    let mut on_idle = started_session(AgentKind::Claude);
    on_idle.echo_user("q");
    on_idle.start_tool(Some("t-1"), "Bash", None);
    on_idle.push_reasoning_delta("plan");
    on_idle.note_busy(false);
    assert!(!on_idle.busy);
    assert_no_live_rows(&on_idle);

    let mut on_error = started_session(AgentKind::Claude);
    on_error.push_assistant_delta("unfinished");
    on_error.on_open_error("spawn failed");
    assert!(!on_error.busy);
    assert_no_live_rows(&on_error);

    // Replayed history with an unfinished toolCall must not keep a dead clock spinning.
    let mut restored = started_session(AgentKind::Pi);
    let count = restored.restore_pi_messages(&[
        json!({"role": "user", "content": "earlier"}),
        json!({"role": "assistant", "content": [
            {"type": "text", "text": "running a command"},
            {"type": "toolCall", "id": "tc-1", "name": "bash", "arguments": {}}
        ]}),
    ]);
    assert_eq!(count, 3);
    assert!(restored.messages.iter().any(|m| m.role == Role::Tool));
    assert!(!restored.busy);
    assert_no_live_rows(&restored);

    let mut loaded = started_session(AgentKind::Pi);
    loaded.add_system("Connected");
    let n = loaded.apply_loaded_history(vec![
        ChatMessage::new(Role::User, "older question"),
        ChatMessage::new(Role::Tool, "Tool: bash")
            .with_tool(ChatToolState::new("t-old", "bash"))
            .with_status(MessageStatus::Streaming),
    ]);
    assert_eq!(n, 2);
    assert_no_live_rows(&loaded);
    assert!(loaded.messages.iter().any(|m| m.text == "Connected"));
}

// ---------------------------------------------------------------- E2

#[test]
fn e2_compact_and_late_results_never_overwrite_previous_turn_duration() {
    let mut s = started_session(AgentKind::Claude);
    s.echo_user("first question");
    s.apply_record(&json!({
        "type": "result", "subtype": "success", "is_error": false, "duration_ms": 1000
    }));
    let first_idx = s.messages.iter().position(|m| m.role == Role::User).expect("user row");
    assert_eq!(s.messages[first_idx].duration_ms, Some(1000));
    assert!(s.live_turn_started_ms.is_none());

    // `/compact` does not push a user row and keeps live_turn_started_ms = None.
    let eff = s.run_own_command("/compact", true).expect("compact command");
    assert_eq!(eff.len(), 1);
    assert!(s.compacting && s.busy);
    assert!(s.live_turn_started_ms.is_none());
    s.apply_record(&json!({
        "type": "result", "subtype": "success", "is_error": false,
        "duration_ms": 20_000, "local_command": "compact", "result": "Context compacted"
    }));
    assert_eq!(s.messages[first_idx].duration_ms, Some(1000), "compact must not rewrite previous turn duration");
    assert!(s.messages.iter().all(|m| m.duration_ms != Some(20_000)));

    // Late stray result while idle is ignored too.
    s.apply_record(&json!({ "type": "result", "subtype": "success", "is_error": false, "duration_ms": 99_999 }));
    assert_eq!(s.messages[first_idx].duration_ms, Some(1000));

    // A subsequent real turn still records its own duration on its own opener.
    s.echo_user("second question");
    s.apply_record(&json!({ "type": "result", "subtype": "success", "is_error": false, "duration_ms": 2500 }));
    let users: Vec<&ChatMessage> = s.messages.iter().filter(|m| m.role == Role::User).collect();
    assert_eq!(users.len(), 2);
    assert_eq!(users[0].duration_ms, Some(1000));
    assert_eq!(users[1].duration_ms, Some(2500));
}

#[test]
fn e2_codex_compact_completed_duration_does_not_touch_previous_user_row() {
    let mut s = started_session(AgentKind::Codex);
    s.codex_thread_id = Some("th-dur".into());
    s.send("hello");
    s.apply_record(&json!({
        "method": "turn/completed",
        "params": { "threadId": "th-dur", "turn": { "id": "t1", "status": "completed", "durationMs": 1500 } }
    }));
    assert_eq!(s.messages[0].duration_ms, Some(1500));
    assert!(s.live_turn_started_ms.is_none());

    // Unprompted compact turn completion with durationMs must not overwrite turn 1.
    s.compacting = true;
    s.apply_record(&json!({
        "method": "turn/completed",
        "params": { "threadId": "th-dur", "turn": { "id": "t-compact", "status": "completed", "durationMs": 20000 } }
    }));
    assert_eq!(s.messages[0].duration_ms, Some(1500));
}

// ---------------------------------------------------------------- E3

fn sent_lines_containing(effects: &[Effect], needle: &str) -> Vec<Value> {
    effects.iter().filter_map(|e| match e {
        Effect::SendLine(line) if line.contains(needle) => serde_json::from_str::<Value>(line).ok(),
        _ => None,
    }).collect()
}

#[test]
fn e3_codex_pending_compact_cleared_on_thread_start_and_resume_failure() {
    // Case 1: pending compact -> thread/start fails -> new thread must not compact.
    let mut s = started_session(AgentKind::Codex);
    assert!(s.begin_compact_after_open(None).is_empty());
    assert!(s.pending_codex_compact);
    let start_req = s.next_codex_request("thread/start");
    s.apply_codex_response(&json!({ "id": start_req, "error": { "code": -32000, "message": "no threads" } }));
    assert!(!s.pending_codex_compact, "failed thread/start must clear pending compact");
    assert!(!s.compacting);

    let next_start = s.next_codex_request("thread/start");
    let effects = s.apply_codex_response(&json!({ "id": next_start, "result": { "thread": { "id": "th-fresh" } } }));
    assert!(sent_lines_containing(&effects, "thread/compact/start").is_empty(), "unrelated new thread must not receive compact: {effects:?}");

    // Case 2: thread/resume fails and falls back to thread/start on an unrelated thread.
    let mut resumed = started_session(AgentKind::Codex);
    resumed.conversation_id = Some("550e8400-e29b-41d4-a716-446655440000".into());
    assert!(resumed.begin_compact_after_open(None).is_empty());
    assert!(resumed.pending_codex_compact);
    let resume_req = resumed.next_codex_request("thread/resume");
    let fallback = resumed.apply_codex_response(&json!({
        "id": resume_req, "error": { "code": -32602, "message": "thread not found" }
    }));
    assert!(!resumed.pending_codex_compact);
    assert!(!resumed.compacting);
    let start_lines = sent_lines_containing(&fallback, "\"thread/start\"");
    assert_eq!(start_lines.len(), 1);
    let fallback_start_id = start_lines[0]["id"].as_u64().expect("rpc id");
    let after_new = resumed.apply_codex_response(&json!({
        "id": fallback_start_id, "result": { "thread": { "id": "th-after-resume-fail" } }
    }));
    assert!(sent_lines_containing(&after_new, "thread/compact/start").is_empty(), "fallback thread must not inherit old compact: {after_new:?}");
}

#[test]
fn e3_codex_clear_resets_pending_compact_before_new_thread() {
    let mut s = started_session(AgentKind::Codex);
    s.codex_thread_id = Some("th-old".into());
    s.conversation_id = Some("th-old".into());
    // Simulate a leftover pending compact intent while idle so `/clear` is permitted.
    s.pending_codex_compact = true;
    s.busy = false;
    let clear_effects = s.run_own_command("/clear", true).expect("clear command");
    assert!(!s.pending_codex_compact, "/clear reset must clear pending_codex_compact");
    assert!(sent_lines_containing(&clear_effects, "\"thread/start\"").len() == 1);

    // Simulate the thread/start issued by `/clear` succeeding.
    let start_id = clear_effects.iter().find_map(|e| match e {
        Effect::SendLine(l) => serde_json::from_str::<Value>(l.as_str()).ok().and_then(|v| {
            (v["method"] == "thread/start").then(|| v["id"].as_u64()).flatten()
        }),
        _ => None,
    }).expect("thread/start request id");
    let after = s.apply_codex_response(&json!({ "id": start_id, "result": { "thread": { "id": "th-after-clear" } } }));
    assert!(sent_lines_containing(&after, "thread/compact/start").is_empty(), "/clear then new thread must not send compact: {after:?}");
}

#[test]
fn e3_pending_user_turn_survives_compact_and_flushes_on_completion_or_error() {
    // Path A: pending user prompt + compact requested before thread id arrives.
    let mut s = started_session(AgentKind::Codex);
    assert!(s.send("hello pending").is_empty(), "prompt waits for thread id");
    assert!(s.pending_codex_turn.is_some());

    let _ = s.begin_compact_after_open(None);
    assert!(s.pending_codex_compact);

    let start_req = s.next_codex_request("thread/start");
    let flush_effects = s.apply_codex_response(&json!({ "id": start_req, "result": { "thread": { "id": "th-live" } } }));
    assert_eq!(sent_lines_containing(&flush_effects, "thread/compact/start").len(), 1);
    assert!(s.pending_codex_turn.is_some(), "compact must not discard pending user turn");
    assert!(s.pending_codex_turn.as_ref().is_some_and(|p| p.text == "hello pending"));

    // While compacting, explicit flush must not race a user turn onto the thread.
    assert!(s.flush_pending_codex_turn().is_empty());

    s.apply_record(&json!({ "method": "turn/started", "params": { "threadId": "th-live", "turn": { "id": "turn-compact" } } }));
    s.apply_record(&json!({
        "method": "item/started",
        "params": { "threadId": "th-live", "item": { "id": "c1", "type": "contextCompaction" } }
    }));
    s.apply_record(&json!({
        "method": "item/completed",
        "params": { "threadId": "th-live", "item": { "id": "c1", "type": "contextCompaction" } }
    }));
    let done_effects = s.apply_record(&json!({
        "method": "turn/completed",
        "params": { "threadId": "th-live", "turn": { "id": "turn-compact", "status": "completed", "durationMs": 500 } }
    }));
    assert!(s.pending_codex_turn.is_none(), "pending turn must be sent once compact settles");
    let turn_starts = sent_lines_containing(&done_effects, "\"turn/start\"");
    assert_eq!(turn_starts.len(), 1, "expected one deferred turn/start: {done_effects:?}");
    assert!(turn_starts[0].to_string().contains("hello pending"), "{turn_starts:?}");

    // Path B: thread/compact/start RPC itself fails -> pending user turn still flushes.
    let mut failed = started_session(AgentKind::Codex);
    failed.codex_thread_id = Some("th-err".into());
    failed.pending_codex_turn = Some(PendingCodexTurn { text: "do not lose me".into(), images: Vec::new(), send_id: "send-1".into() });
    failed.compacting = true;
    failed.busy = true;
    let compact_req = failed.next_codex_request("thread/compact/start");
    let err_effects = failed.apply_codex_response(&json!({ "id": compact_req, "error": { "message": "busy" } }));
    let starts = sent_lines_containing(&err_effects, "\"turn/start\"");
    assert_eq!(starts.len(), 1, "compact RPC error must not strand pending user turn: {err_effects:?}");
    assert!(starts[0].to_string().contains("do not lose me"));
    assert!(failed.pending_codex_turn.is_none());
}

// ---------------------------------------------------------------- E4

#[test]
fn e4_pi_steer_row_is_marked_and_duration_belongs_to_turn_opener() {
    let mut s = started_session(AgentKind::Pi);
    s.send("original question");
    let opener_ts = s.messages[0].timestamp_ms.expect("opener stamp");
    s.apply_record(&json!({ "type": "message_start", "message": { "role": "assistant" } }));
    s.apply_record(&json!({ "type": "message_update", "assistantMessageEvent": { "type": "text_delta", "delta": "partial" } }));

    let effects = s.steer("mid turn steer");
    assert_eq!(effects.len(), 1);
    // Pi steers echo on the wire user message event.
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "user", "content": [{ "type": "text", "text": "mid turn steer" }] }
    }));
    let steer_index = s.messages.iter().position(|m| m.role == Role::User && m.text == "mid turn steer").expect("steer row pushed");
    assert!(s.messages[steer_index].steer, "Pi mid-turn user message must be marked steer");
    assert!(!s.messages[0].steer);
    assert_eq!(s.live_turn_started_ms, Some(opener_ts), "steer must not restart the turn clock");

    s.apply_record(&json!({ "type": "message_update", "assistantMessageEvent": { "type": "text_delta", "delta": " and more" } }));
    assert!(s.busy);
    s.apply_record(&json!({ "type": "agent_settled", "aborted": false }));
    assert!(!s.busy);
    assert!(s.messages[0].duration_ms.is_some(), "opener gets turn duration: {:?}", s.messages[0]);
    assert_eq!(s.messages[steer_index].duration_ms, None, "steer row must not carry turn duration");
}

#[test]
fn e4_claude_and_codex_steer_rows_keep_duration_on_opener() {
    // Claude steer echo.
    let mut claude = started_session(AgentKind::Claude);
    claude.send("first prompt");
    claude.push_assistant_delta("partial");
    let effects = claude.steer("claude steer");
    assert_eq!(effects.len(), 2);
    let steer_row = claude.messages.iter().find(|m| m.text == "claude steer").expect("claude steer row");
    assert!(steer_row.steer);
    claude.apply_record(&json!({ "type": "result", "subtype": "success", "is_error": false, "duration_ms": 3200 }));
    assert_eq!(claude.messages[0].duration_ms, Some(3200));
    let steer_after = claude.messages.iter().find(|m| m.text == "claude steer").expect("steer row");
    assert_eq!(steer_after.duration_ms, None);

    // Codex steer echoed via RPC ack flush before the next assistant item.
    let mut codex = started_session(AgentKind::Codex);
    codex.codex_thread_id = Some("th-steer".into());
    codex.send("codex initial");
    codex.apply_record(&json!({ "method": "turn/started", "params": { "threadId": "th-steer", "turn": { "id": "t-1" } } }));
    codex.apply_record(&json!({ "method": "item/agentMessage/delta", "params": { "threadId": "th-steer", "itemId": "a1", "delta": "working" } }));
    let steer_effects = codex.steer("codex steer");
    let steer_rpc: Value = match &steer_effects[0] { Effect::SendLine(l) => serde_json::from_str(l).unwrap(), other => panic!("unexpected {other:?}") };
    codex.apply_record(&json!({ "id": steer_rpc["id"], "result": { "turnId": "t-1" } }));
    codex.apply_record(&json!({ "method": "item/agentMessage/delta", "params": { "threadId": "th-steer", "itemId": "a2", "delta": "after steer" } }));
    let codex_steer = codex.messages.iter().find(|m| m.role == Role::User && m.text == "codex steer").expect("codex steer row");
    assert!(codex_steer.steer, "flushed codex steer must be marked steer");
    codex.apply_record(&json!({
        "method": "turn/completed",
        "params": { "threadId": "th-steer", "turn": { "id": "t-1", "status": "completed", "durationMs": 4500 } }
    }));
    assert_eq!(codex.messages[0].duration_ms, Some(4500), "duration must land on turn opener, not steer row");
    assert!(codex.messages.iter().filter(|m| m.role == Role::User && m.steer).all(|m| m.duration_ms.is_none()));
}

// ---------------------------------------------------------------- E5

#[test]
fn e5_preserve_turn_metadata_matches_repeated_text_monotonically_not_by_index() {
    use mt_gpui_chat::view::ChatMessage as Msg;
    // Middle insertion shifts every later index by +1: positional matching misses rows[3].
    let existing = vec![
        Msg::new(Role::User, "继续").with_timestamp_ms(1_000).with_duration_ms(120),
        Msg::new(Role::Assistant, "unique reply A").with_timestamp_ms(1_500),
        Msg::new(Role::User, "继续").with_timestamp_ms(9_000).with_duration_ms(340),
        Msg::new(Role::Assistant, "unique reply B").with_timestamp_ms(9_500),
    ];
    let mut rows = vec![
        Msg::new(Role::User, "继续"),
        Msg::new(Role::Assistant, "unique reply A"),
        Msg::new(Role::System, "Context compacted (manual): summary."),
        Msg::new(Role::User, "继续"),
        Msg::new(Role::Assistant, "unique reply B"),
    ];
    preserve_turn_metadata(&mut rows, &existing);
    assert_eq!((rows[0].timestamp_ms, rows[0].duration_ms), (Some(1_000), Some(120)));
    assert_eq!(rows[1].timestamp_ms, Some(1_500), "unique anchor aligns to its own row");
    assert_eq!(rows[3].timestamp_ms, Some(9_000), "second 继续 must get its own clock despite shift");
    assert_eq!(rows[3].duration_ms, Some(340));
    assert_eq!(rows[4].timestamp_ms, Some(9_500));
    assert_eq!(rows[2].timestamp_ms, None);

    // Two adjacent identical prompts with a user row inserted between them: naive index
    // alignment matches rows[0] to existing[0] and leaves rows[2] out of bounds.
    let adjacent_existing = vec![
        Msg::new(Role::User, "继续").with_timestamp_ms(1_000).with_duration_ms(120),
        Msg::new(Role::User, "继续").with_timestamp_ms(9_000).with_duration_ms(340),
    ];
    let mut adjacent_rows = vec![
        Msg::new(Role::User, "继续"),
        Msg::new(Role::User, "compact summary prompt").with_timestamp_ms(4_000),
        Msg::new(Role::User, "继续"),
    ];
    preserve_turn_metadata(&mut adjacent_rows, &adjacent_existing);
    assert_eq!((adjacent_rows[0].timestamp_ms, adjacent_rows[0].duration_ms), (Some(1_000), Some(120)));
    assert_eq!(adjacent_rows[1].timestamp_ms, Some(4_000), "inserted row keeps its own stamp");
    assert_eq!(adjacent_rows[1].duration_ms, None, "inserted row must not inherit 继续 duration");
    assert_eq!((adjacent_rows[2].timestamp_ms, adjacent_rows[2].duration_ms), (Some(9_000), Some(340)), "second 继续 must not lose its clock or inherit the first one's");
}

#[test]
fn e5_preserve_turn_metadata_prefers_stable_ids_and_keeps_existing_values() {
    use mt_gpui_chat::view::ChatMessage as Msg;
    let existing = vec![
        Msg::new(Role::User, "same").with_id("m-b").with_timestamp_ms(2_000).with_duration_ms(200),
        Msg::new(Role::User, "same").with_id("m-a").with_timestamp_ms(1_000).with_duration_ms(100),
        Msg::new(Role::Assistant, "reply").with_id("a-1").with_timestamp_ms(2_500).with_duration_ms(50),
    ];
    // Reordered by an insert in front and shifted indices: id lookup must find the exact row.
    let mut rows = vec![
        Msg::new(Role::System, "notice"),
        Msg::new(Role::User, "same").with_id("m-a"),
        Msg::new(Role::Assistant, "reply").with_id("a-1").with_timestamp_ms(99_999),
        Msg::new(Role::User, "same").with_id("m-b"),
    ];
    preserve_turn_metadata(&mut rows, &existing);
    assert_eq!((rows[1].timestamp_ms, rows[1].duration_ms), (Some(1_000), Some(100)));
    assert_eq!(rows[2].timestamp_ms, Some(99_999), "must never overwrite a value the new row already has");
    assert_eq!(rows[2].duration_ms, Some(50));
    assert_eq!((rows[3].timestamp_ms, rows[3].duration_ms), (Some(2_000), Some(200)));
}

// ---------------------------------------------------------------- E6

#[test]
fn e6_busy_switch_hint_clears_when_turn_finishes() {
    let mut s = started_session(AgentKind::Claude);
    s.busy = true;
    assert!(s.change_model(None, "sonnet").is_empty());
    let hint = s.hint_bar.as_ref().expect("busy hint");
    assert!(hint.text.starts_with("Wait for this turn to finish before switching "));
    assert!(hint.action_label.is_none() && hint.action_id.is_none());

    s.note_busy(false);
    assert!(s.hint_bar.is_none(), "busy switch hint must clear once turn finishes");
}

#[test]
fn e6_wait_busy_preserves_actionable_hint_and_idle_keeps_it() {
    let mut s = started_session(AgentKind::Claude);
    s.permission = ChatPermission::Auto;
    s.apply_record(&json!({
        "type": "assistant",
        "message": { "content": [{ "type": "tool_use", "id": "t1", "name": "Bash", "input": {} }] }
    }));
    s.apply_record(&json!({
        "type": "user",
        "message": { "content": [{ "type": "tool_result", "tool_use_id": "t1", "is_error": true, "content": "Claude requested permissions, but you haven't granted it yet." }] }
    }));
    let permission_hint = s.hint_bar.clone().expect("permission action hint raised");
    assert!(permission_hint.action_id.is_some() && permission_hint.action_label.is_some());
    assert!(s.busy, "tool turn still busy right after tool_result");

    // Trying to switch permission/model while busy must not clobber the permission action hint.
    assert!(s.change_model(None, "opus").is_empty());
    assert_eq!(s.hint_bar.as_ref(), Some(&permission_hint));
    assert!(s.change_permission(ChatPermission::AcceptEdits).is_empty());
    assert_eq!(s.hint_bar.as_ref(), Some(&permission_hint));

    // Ending the turn must only clear busy-switch hints, not actionable ones.
    s.note_busy(false);
    assert!(!s.busy);
    assert_eq!(s.hint_bar.as_ref(), Some(&permission_hint));

    // Plain non-action hints (e.g. sign-in notice) are also preserved on note_busy(false).
    s.hint_bar = Some(mt_gpui_chat::view::ChatHintBar {
        text: "Not sent to the agent: sign in first".into(),
        action_label: None,
        action_id: None,
    });
    s.note_busy(false);
    assert!(s.hint_bar.is_some());
}

// ---------------------------------------------------------------- E7

fn write_pi_session_fixture(dir: &std::path::Path, name: &str, lines: &[String]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, lines.join("\n") + "\n").expect("write pi session fixture");
    path
}

#[test]
fn e7_load_history_before_watermark_loads_pi_prefix_and_respects_entries_cap() {
    let dir = TempDir::new("pi-prefix");
    let conv = "019c1234-5678-7123-8abc-0123456789ab";
    let lines = vec![
        json!({"type": "session", "version": 3, "id": conv, "cwd": "C:/work"}).to_string(),
        json!({"type": "message", "id": "e1", "parentId": null, "timestamp": "2026-11-25T01:00:00.000Z", "message": {"role": "user", "content": "水位前的问题"}}).to_string(),
        json!({"type": "message", "id": "e2", "parentId": "e1", "timestamp": "2026-11-25T01:00:05.000Z", "message": {"role": "assistant", "content": [{"type": "text", "text": "水位前的回答"}]}}).to_string(),
        json!({"type": "message", "id": "e3", "parentId": "e2", "timestamp": "2026-11-25T01:00:10.000Z", "message": {"role": "user", "content": "水位后新问题"}}).to_string(),
    ];
    let prefix_bytes: u64 = lines[..3].iter().map(|l| l.len() as u64 + 1).sum();
    let path = write_pi_session_fixture(&dir.0, &format!("1700000000000_{conv}.jsonl"), &lines);
    let wm = mt_core::agent_host::PreSpawnWatermark {
        path: Some(path.to_string_lossy().into_owned()),
        bytes: prefix_bytes,
        entries: Some(3),
    };
    let loaded = load_history_before_watermark(AgentKind::Pi, conv, Some(&wm));
    let texts: Vec<&str> = loaded.messages.iter().map(|m| m.text.as_str()).collect();
    assert!(texts.iter().any(|t| *t == "水位前的问题"), "Pi watermark must load user history: {texts:?}");
    assert!(texts.iter().any(|t| *t == "水位前的回答"), "Pi watermark must load assistant history: {texts:?}");
    assert!(texts.iter().all(|t| !t.contains("水位后新问题")), "must not read past watermark: {texts:?}");
    assert!(loaded.messages.iter().all(|m| m.timestamp_ms.is_some()));

    // `entries` line cap also bounds lines even when `bytes` covers more.
    let wm_capped = mt_core::agent_host::PreSpawnWatermark {
        path: wm.path.clone(),
        bytes: std::fs::metadata(&path).expect("meta").len(),
        entries: Some(2),
    };
    let capped = load_history_before_watermark(AgentKind::Pi, conv, Some(&wm_capped));
    let capped_texts: Vec<&str> = capped.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(capped_texts, vec!["水位前的问题"], "entries cap (header + 1 message) limits Pi lines: {capped_texts:?}");
}

#[test]
fn e7_watermark_byte_cut_inside_utf8_char_never_emits_replacement_or_panics() {
    let dir = TempDir::new("utf8-cut");
    let line = json!({"type": "user", "uuid": "u-1", "message": {"role": "user", "content": "完整第一行"}}).to_string();
    let mut bytes = line.into_bytes();
    bytes.push(b'\n');
    // Second line gets sliced right after the 2nd byte of the 3-byte char "中".
    let second_prefix = "{\"type\":\"message\",\"id\":\"e2\",\"message\":{\"role\":\"user\",\"content\":\"";
    bytes.extend_from_slice(second_prefix.as_bytes());
    bytes.extend_from_slice(&"中".as_bytes()[..2]);
    let cut_at = bytes.len() as u64;
    bytes.extend_from_slice(&"文\"}}}\n".as_bytes()[..]);

    let path = dir.0.join("cut-transcript.jsonl");
    std::fs::write(&path, &bytes).expect("write cut fixture");
    let wm = mt_core::agent_host::PreSpawnWatermark {
        path: Some(path.to_string_lossy().into_owned()),
        bytes: cut_at,
        entries: None,
    };
    let loaded = load_history_before_watermark(AgentKind::Claude, "conv-cut", Some(&wm));
    assert!(loaded.messages.iter().any(|m| m.text.contains("完整第一行")), "complete line before cut survives: {:?}", loaded.messages);
    assert_eq!(loaded.messages.len(), 1, "only the complete line survives, half line dropped: {:?}", loaded.messages);
    for m in &loaded.messages {
        assert!(!m.text.contains('\u{FFFD}'), "must never contain U+FFFD replacement character: {m:?}");
    }

    // No complete newline at all -> empty result, no panic.
    let wm_none = mt_core::agent_host::PreSpawnWatermark { bytes: 12, path: wm.path.clone(), entries: None };
    let none_loaded = load_history_before_watermark(AgentKind::Pi, "conv-cut", Some(&wm_none));
    assert!(none_loaded.messages.is_empty());
}

#[test]
fn e7_watermark_path_naming_a_different_session_uuid_is_rejected() {
    let dir = TempDir::new("foreign-path");
    let other_id = "550e8400-e29b-41d4-a716-446655440000";
    let lines = vec![
        json!({"type": "user", "message": { "role": "user", "content": "other conversation secret" }}).to_string(),
    ];
    let path = write_pi_session_fixture(&dir.0, &format!("{other_id}.jsonl"), &lines);
    let wm = mt_core::agent_host::PreSpawnWatermark {
        path: Some(path.to_string_lossy().into_owned()),
        bytes: std::fs::metadata(&path).unwrap().len(),
        entries: None,
    };
    // The watermark path belongs to `other_id`, not `conv-ours` (and standard lookup finds nothing for "conv-ours").
    let loaded = load_history_before_watermark(AgentKind::Claude, "conv-ours", Some(&wm));
    assert!(loaded.messages.is_empty(), "must not read a transcript file named for another session id");
}
