use super::engine::{AgentKind, ChatSessionState, Effect};
use mt_gpui_chat::model::delivery::AttemptState;
use mt_gpui_chat::view::state::Role;
use serde_json::json;

fn pi_session() -> ChatSessionState {
    ChatSessionState::new("tab", AgentKind::Pi, "C:/work")
}

#[test]
fn pi_agent_end_does_not_drain_or_expire_in_flight_prompts() {
    let mut s = pi_session();
    let effects = s.send("first");
    assert!(matches!(effects.as_slice(), [Effect::SendPrompt { text, .. }] if text == "first"));
    // Pi 1.10 emits agent_end before agent_settled. It must not make the
    // in-flight prompt unconfirmed or drain the local queue early.
    s.apply_record(&json!({ "type": "agent_end" }));
    let open = s.delivery_status().open;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].state, AttemptState::Pending);
    s.apply_record(&json!({
        "type": "response", "command": "prompt", "success": true,
        "data": { "disposition": "started" }
    }));
    s.apply_record(&json!({ "type": "agent_start" }));
    assert!(s.send("second").is_empty());
    assert_eq!(s.queue.len(), 1);

    let effects = s.apply_record(&json!({ "type": "agent_end" }));
    assert!(effects.is_empty());
    assert_eq!(s.queue.len(), 1);
    assert!(s.busy);

    let effects = s.apply_record(&json!({ "type": "agent_settled" }));
    assert_eq!(
        effects,
        vec![Effect::SendPrompt {
            agent: AgentKind::Pi,
            text: "second".into(),
        }]
    );
    let open = s.delivery_status().open;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].text, "second");
    assert_eq!(open[0].state, AttemptState::Pending);
    s.apply_record(&json!({
        "type": "response", "command": "prompt", "success": true,
        "data": { "disposition": "started" }
    }));
    assert!(s.delivery_status().open.is_empty());
}

#[test]
fn pi_handled_prompt_response_settles_delivery() {
    let mut s = pi_session();
    s.send("extension command");
    s.apply_record(&json!({
        "type": "response", "command": "prompt", "success": true,
        "data": { "disposition": "handled" }
    }));
    assert!(s.delivery_status().open.is_empty());
    assert!(!s.busy);
}

#[test]
fn pi_auto_retry_recovery_does_not_hold_queue() {
    let mut s = pi_session();
    s.send("first");
    s.apply_record(&json!({
        "type": "response", "command": "prompt", "success": true,
        "data": { "disposition": "started" }
    }));
    s.apply_record(&json!({ "type": "agent_start" }));
    assert!(s.send("second").is_empty());
    s.apply_record(&json!({
        "type": "turn_end",
        "message": { "stopReason": "error", "errorMessage": "upstream_stream_incomplete" }
    }));
    assert!(s.pi_turn_failed);
    s.apply_record(&json!({
        "type": "message_start", "message": { "role": "assistant" }
    }));
    s.apply_record(&json!({
        "type": "message_end",
        "message": {
            "role": "assistant", "stopReason": "stop",
            "content": [{ "type": "text", "text": "Recovered" }]
        }
    }));
    s.apply_record(&json!({ "type": "auto_retry_end", "success": true }));
    let effects = s.apply_record(&json!({ "type": "agent_settled" }));
    assert!(matches!(
        effects.as_slice(),
        [Effect::SendPrompt { agent: AgentKind::Pi, text }] if text == "second"
    ));
    let status = s.delivery_status();
    assert!(status.pause.is_none());
    assert!(status.held.is_empty());
    assert_eq!(status.open.len(), 1);
    assert_eq!(status.open[0].text, "second");
}

#[test]
fn pi_failed_turn_without_recovery_still_holds_queue() {
    let mut s = pi_session();
    s.send("first");
    s.apply_record(&json!({
        "type": "response", "command": "prompt", "success": true,
        "data": { "disposition": "started" }
    }));
    s.apply_record(&json!({ "type": "agent_start" }));
    assert!(s.send("second").is_empty());
    s.apply_record(&json!({
        "type": "turn_end",
        "message": { "stopReason": "error", "errorMessage": "boom" }
    }));
    let effects = s.apply_record(&json!({ "type": "agent_settled" }));
    assert!(effects.is_empty());
    let status = s.delivery_status();
    assert!(status.pause.is_some());
    assert_eq!(status.held.len(), 1);
    assert_eq!(status.held[0].text, "second");
}

#[test]
fn pi_follow_up_queue_update_does_not_replay_a_sent_prompt() {
    let mut s = pi_session();
    let msg = "对了，我觉得我的workflow也挺帅的，也加到readme里去宣传";
    let effects = s.send(msg);
    assert!(matches!(effects.as_slice(), [Effect::SendPrompt { agent: AgentKind::Pi, text }] if text == msg));
    s.apply_record(&json!({
        "type": "response", "command": "prompt", "success": true,
        "data": { "disposition": "queued" }
    }));
    s.apply_record(&json!({ "type": "agent_start" }));
    s.apply_record(&json!({
        "type": "queue_update", "steering": [],
        "followUp": [{ "text": msg }]
    }));
    assert!(s.queue.is_empty(), "Pi server follow-up queue must not be mirrored into the local queue");
    s.apply_record(&json!({
        "type": "message_end",
        "message": { "role": "assistant", "content": [{ "type": "text", "text": "wake reply" }] }
    }));
    s.apply_record(&json!({ "type": "agent_end" }));
    s.apply_record(&json!({ "type": "queue_update", "steering": [], "followUp": [] }));
    let effects = s.apply_record(&json!({ "type": "agent_settled" }));
    assert!(effects.is_empty(), "settled turn must not resend a server-queued follow-up: {effects:?}");
    assert_eq!(s.messages.iter().filter(|m| m.role == Role::User).count(), 1);
    assert_eq!(s.messages.iter().filter(|m| m.role == Role::User && m.text == msg).count(), 1);
}

#[test]
fn busy_submission_is_delivered_once_for_every_agent() {
    let user_count = |s: &ChatSessionState, text: &str| {
        s.messages.iter().filter(|m| m.role == Role::User && m.text == text).count()
    };

    let mut pi = pi_session();
    pi.apply_record(&json!({ "type": "agent_start" }));
    assert!(pi.send("queued-pi").is_empty());
    assert_eq!(pi.queue.len(), 1);
    let effects = pi.apply_record(&json!({ "type": "agent_settled" }));
    assert_eq!(effects, vec![Effect::SendPrompt { agent: AgentKind::Pi, text: "queued-pi".into() }]);
    assert!(pi.queue.is_empty());
    assert_eq!(user_count(&pi, "queued-pi"), 1);
    assert!(pi.apply_record(&json!({ "type": "agent_settled" })).is_empty());
    assert_eq!(user_count(&pi, "queued-pi"), 1);

    let mut claude = ChatSessionState::new("claude", AgentKind::Claude, "C:/work");
    claude.set_started();
    let first = claude.send("first");
    assert_eq!(first.iter().filter(|e| matches!(e, Effect::SendPrompt { .. })).count(), 1);
    assert!(claude.send("queued-claude").is_empty());
    let effects = claude.apply_record(&json!({
        "type": "result", "subtype": "success", "is_error": false, "result": "done"
    }));
    assert!(matches!(
        effects.as_slice(),
        [Effect::SendPrompt { agent: AgentKind::Claude, text }] if text == "queued-claude"
    ));
    assert!(claude.queue.is_empty());
    assert_eq!(user_count(&claude, "queued-claude"), 1);
    assert_eq!(user_count(&claude, "first"), 1);

    let mut codex = ChatSessionState::new("codex", AgentKind::Codex, "C:/work");
    codex.set_started();
    codex.codex_thread_id = Some("th-1".into());
    let first = codex.send("first");
    assert_eq!(first.iter().filter(|e| matches!(e, Effect::SendLine(l) if l.contains("turn/start"))).count(), 1);
    assert!(codex.send("queued-codex").is_empty());
    let effects = codex.apply_record(&json!({
        "method": "turn/completed",
        "params": { "threadId": "th-1", "turn": { "id": "t1", "status": "completed" } }
    }));
    assert_eq!(effects.iter().filter(|e| matches!(e, Effect::SendLine(l) if l.contains("turn/start"))).count(), 1);
    assert!(matches!(
        effects.as_slice(),
        [Effect::SendLine(line)] if line.contains("queued-codex")
    ));
    assert!(codex.queue.is_empty());
    assert_eq!(user_count(&codex, "queued-codex"), 1);
    assert_eq!(user_count(&codex, "first"), 1);
}
