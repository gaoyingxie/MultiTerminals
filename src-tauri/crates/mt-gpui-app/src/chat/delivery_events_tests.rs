use super::engine::{AgentKind, ChatSessionState, Effect};
use mt_gpui_chat::model::delivery::AttemptState;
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
