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


#[test]
fn pi_steer_after_tool_call_renders_user_bubble_in_order_without_duplicates() {
    let mut s = pi_session();
    let _ = s.send("帮我检查一下按钮");
    s.apply_record(&json!({
        "type": "response", "command": "prompt", "success": true,
        "data": { "disposition": "started" }
    }));
    s.apply_record(&json!({ "type": "agent_start" }));
    s.apply_record(&json!({ "type": "turn_start" }));
    // Normal initial prompt echo from Pi RPC must dedupe against the optimistic bubble.
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "user", "content": "帮我检查一下按钮" }
    }));
    s.apply_record(&json!({
        "type": "message_end",
        "message": { "role": "user", "content": "帮我检查一下按钮" }
    }));
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "assistant" }
    }));
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "我先用工具检查。" }
    }));
    s.apply_record(&json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "stopReason": "toolUse",
            "content": [{ "type": "text", "text": "我先用工具检查。" }]
        }
    }));
    s.apply_record(&json!({
        "type": "tool_execution_start",
        "toolCallId": "call-1",
        "toolName": "bash",
        "args": { "command": "echo check" }
    }));

    // User queues a message while the tool is running and clicks Steer.
    assert!(s.send("现在又可以点了").is_empty());
    assert_eq!(s.queue.len(), 1);
    let steer_effects = s.steer_queued(0);
    assert!(s.queue.is_empty());
    let steer_line = match steer_effects.as_slice() {
        [Effect::SendLine(line)] => line,
        other => panic!("expected one SendLine for Pi steer, got {other:?}"),
    };
    let steer_req: serde_json::Value = serde_json::from_str(steer_line).unwrap();
    assert_eq!(steer_req["type"], "prompt");
    assert_eq!(steer_req["streamingBehavior"], "steer");
    assert_eq!(steer_req["message"], "现在又可以点了");

    s.apply_record(&json!({
        "id": steer_req["id"],
        "type": "response",
        "command": "prompt",
        "success": true,
        "data": { "disposition": "queued" }
    }));
    s.apply_record(&json!({
        "type": "queue_update",
        "steering": ["现在又可以点了"],
        "followUp": []
    }));

    // Running tool completes, then Pi injects the steer user message before the next reply.
    s.apply_record(&json!({
        "type": "tool_execution_end",
        "toolCallId": "call-1",
        "toolName": "bash",
        "result": { "content": [{ "type": "text", "text": "ok" }] },
        "isError": false
    }));
    s.apply_record(&json!({ "type": "turn_end", "message": { "role": "assistant" }, "toolResults": [] }));
    s.apply_record(&json!({ "type": "turn_start" }));
    s.apply_record(&json!({ "type": "queue_update", "steering": [], "followUp": [] }));
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "user", "content": "现在又可以点了" }
    }));
    s.apply_record(&json!({
        "type": "message_end",
        "message": { "role": "user", "content": "现在又可以点了" }
    }));
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "assistant" }
    }));
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "收到，现在可以点了，我继续验证。" }
    }));
    s.apply_record(&json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "stopReason": "stop",
            "content": [{ "type": "text", "text": "收到，现在可以点了，我继续验证。" }]
        }
    }));
    s.apply_record(&json!({ "type": "agent_end" }));
    s.apply_record(&json!({ "type": "agent_settled" }));

    let roles_and_texts: Vec<(Role, &str)> = s
        .messages
        .iter()
        .map(|m| (m.role, m.text.as_str()))
        .collect();
    assert_eq!(roles_and_texts.len(), 5);
    assert_eq!(roles_and_texts[0], (Role::User, "帮我检查一下按钮"));
    assert_eq!(roles_and_texts[1], (Role::Assistant, "我先用工具检查。"));
    assert_eq!(roles_and_texts[2].0, Role::Tool);
    assert_eq!(roles_and_texts[3], (Role::User, "现在又可以点了"));
    assert_eq!(roles_and_texts[4], (Role::Assistant, "收到，现在可以点了，我继续验证。"));
}

#[test]
fn pi_steer_mid_stream_does_not_split_active_assistant_reply() {
    let mut s = pi_session();
    let _ = s.send("分析架构");
    s.apply_record(&json!({ "type": "agent_start" }));
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "user", "content": "分析架构" }
    }));
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "assistant" }
    }));
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "第一部分，" }
    }));

    // User clicks Steer while assistant is still streaming.
    let _ = s.steer("只看 chat 模块");

    // Remaining deltas for the active assistant turn stay on the first assistant row.
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "第二部分。" }
    }));
    s.apply_record(&json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "stopReason": "stop",
            "content": [{ "type": "text", "text": "第一部分，第二部分。" }]
        }
    }));

    // Pi delivers the steer on the next turn.
    s.apply_record(&json!({ "type": "turn_start" }));
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "user", "content": "只看 chat 模块" }
    }));
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "assistant" }
    }));
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "好的，只看 chat 模块。" }
    }));
    s.apply_record(&json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "stopReason": "stop",
            "content": [{ "type": "text", "text": "好的，只看 chat 模块。" }]
        }
    }));
    s.apply_record(&json!({ "type": "agent_settled" }));

    let summary: Vec<(Role, &str)> = s.messages.iter().map(|m| (m.role, m.text.as_str())).collect();
    assert_eq!(
        summary,
        vec![
            (Role::User, "分析架构"),
            (Role::Assistant, "第一部分，第二部分。"),
            (Role::User, "只看 chat 模块"),
            (Role::Assistant, "好的，只看 chat 模块。"),
        ]
    );
}

#[test]
fn pi_steer_preserves_images_handles_same_text_and_ignores_failed_steer_without_clearing_busy() {
    use mt_gpui_chat::model::types::ChatImage;

    let mut s = pi_session();
    let _ = s.send("继续");
    s.apply_record(&json!({ "type": "agent_start" }));
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "assistant" }
    }));
    s.apply_record(&json!({
        "type": "message_end",
        "message": { "role": "assistant", "content": [{ "type": "text", "text": "step 1" }] }
    }));

    // 1) Steer with an image-only queued entry preserves the image on the wire and in the rendered bubble.
    let img = ChatImage::new("QUJD", "image/png");
    assert!(s.send_with_images("", std::slice::from_ref(&img)).is_empty());
    let effects = s.steer_queued(0);
    let line = match effects.as_slice() {
        [Effect::SendLine(line)] => line,
        other => panic!("expected SendLine for image-only steer, got {other:?}"),
    };
    let req: serde_json::Value = serde_json::from_str(line).unwrap();
    assert_eq!(req["streamingBehavior"], "steer");
    assert_eq!(req["images"][0]["data"], "QUJD");
    assert_eq!(req["images"][0]["mimeType"], "image/png");

    s.apply_record(&json!({
        "type": "message_start",
        "message": {
            "role": "user",
            "content": [{ "type": "image", "data": "QUJD", "mimeType": "image/png" }]
        }
    }));
    let img_row = s.messages.last().expect("image steer row");
    assert_eq!(img_row.role, Role::User);
    assert_eq!(img_row.images, vec![img]);

    // 2) Steering with the same text as the initial prompt still renders a second user bubble.
    let _ = s.steer("继续");
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "user", "content": "继续" }
    }));
    assert_eq!(s.messages.iter().filter(|m| m.role == Role::User && m.text == "继续").count(), 2);

    // 3) A rejected steer must not mark the active turn idle or pop an existing user bubble.
    let failed_effects = s.steer("bad steer");
    let failed_line = match failed_effects.as_slice() {
        [Effect::SendLine(line)] => line,
        other => panic!("expected SendLine, got {other:?}"),
    };
    let failed_req: serde_json::Value = serde_json::from_str(failed_line).unwrap();
    let user_count_before = s.messages.iter().filter(|m| m.role == Role::User).count();
    s.apply_record(&json!({
        "id": failed_req["id"],
        "type": "response",
        "command": "prompt",
        "success": false,
        "error": "No API key found for provider"
    }));
    assert!(s.busy, "failed mid-turn steer must not clear busy for the running turn");
    assert_eq!(s.messages.iter().filter(|m| m.role == Role::User).count(), user_count_before);
}

#[test]
fn pi_expanded_idle_prompt_and_follow_up_drain_do_not_duplicate_user_bubbles() {
    let mut s = pi_session();
    let _ = s.send("/skill:demo arg");
    s.apply_record(&json!({ "type": "agent_start" }));
    // Pi expands skill commands before emitting message_start(role="user").
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "user", "content": "<skill name=\"demo\">body</skill>\narg" }
    }));
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "assistant" }
    }));
    s.apply_record(&json!({
        "type": "message_end",
        "message": { "role": "assistant", "content": [{ "type": "text", "text": "done 1" }] }
    }));

    // Queue a follow-up while busy; when turn settles, local drain sends it once and wire echo dedupes.
    assert!(s.send("follow up").is_empty());
    let effects = s.apply_record(&json!({ "type": "agent_settled" }));
    assert!(matches!(effects.as_slice(), [Effect::SendPrompt { text, .. }] if text == "follow up"));
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "user", "content": "follow up" }
    }));
    s.apply_record(&json!({
        "type": "message_end",
        "message": { "role": "user", "content": "follow up" }
    }));
    s.apply_record(&json!({ "type": "agent_settled" }));

    let users: Vec<&str> = s.messages.iter().filter(|m| m.role == Role::User).map(|m| m.text.as_str()).collect();
    assert_eq!(users, vec!["/skill:demo arg", "follow up"]);
}

#[test]
fn pi_transcript_replay_matches_live_steer_order_and_resets_dedupe() {
    let mut s = pi_session();
    let count = s.restore_pi_messages(&[
        json!({ "role": "user", "content": "first" }),
        json!({ "role": "assistant", "content": [{ "type": "text", "text": "checking" }] }),
        json!({ "role": "user", "content": "steer msg" }),
        json!({ "role": "assistant", "content": [{ "type": "text", "text": "got steer" }] }),
    ]);
    assert_eq!(count, 4);
    let summary: Vec<(Role, &str)> = s.messages.iter().map(|m| (m.role, m.text.as_str())).collect();
    assert_eq!(
        summary,
        vec![
            (Role::User, "first"),
            (Role::Assistant, "checking"),
            (Role::User, "steer msg"),
            (Role::Assistant, "got steer"),
        ]
    );
}

#[test]
fn claude_steer_renders_user_bubble_with_images_before_post_steer_reply() {
    use mt_gpui_chat::model::types::ChatImage;

    let mut s = ChatSessionState::new("claude", AgentKind::Claude, "C:/work");
    s.set_started();
    let _ = s.send("initial");
    s.apply_record(&json!({
        "type": "stream_event",
        "event": { "type": "message_start", "message": { "id": "m1" } }
    }));
    s.apply_record(&json!({
        "type": "stream_event",
        "event": { "type": "content_block_delta", "delta": { "type": "text_delta", "text": "partial" } }
    }));

    let img = ChatImage::new("QUJD", "image/png");
    assert!(s.send_with_images("pivot now", std::slice::from_ref(&img)).is_empty());
    let effects = s.steer_queued(0);
    assert_eq!(effects.len(), 2);
    let user_line = match &effects[1] {
        Effect::SendLine(line) => line,
        other => panic!("expected Claude SendLine, got {other:?}"),
    };
    let user_payload: serde_json::Value = serde_json::from_str(user_line).unwrap();
    assert_eq!(user_payload["type"], "user");
    assert_eq!(user_payload["message"]["content"][1]["source"]["data"], "QUJD");

    s.apply_record(&json!({
        "type": "stream_event",
        "event": { "type": "message_start", "message": { "id": "m2" } }
    }));
    s.apply_record(&json!({
        "type": "stream_event",
        "event": { "type": "content_block_delta", "delta": { "type": "text_delta", "text": "pivoted" } }
    }));
    s.apply_record(&json!({
        "type": "result", "subtype": "success", "is_error": false, "result": "pivoted"
    }));

    let summary: Vec<(Role, &str)> = s.messages.iter().map(|m| (m.role, m.text.as_str())).collect();
    assert_eq!(
        summary,
        vec![
            (Role::User, "initial"),
            (Role::Assistant, "partial"),
            (Role::User, "pivot now"),
            (Role::Assistant, "pivoted"),
        ]
    );
    assert_eq!(s.messages[2].images, vec![img]);
}

#[test]
fn codex_steer_renders_user_bubble_via_wire_item_and_rpc_ack_without_duplicates() {
    use mt_gpui_chat::model::types::ChatImage;

    // Path 1: Codex emits item/started + item/completed for userMessage (normal app-server).
    let mut s = ChatSessionState::new("codex", AgentKind::Codex, "C:/work");
    s.set_started();
    s.codex_thread_id = Some("th-1".into());
    let _ = s.send("initial");
    s.apply_record(&json!({
        "method": "turn/started",
        "params": { "threadId": "th-1", "turn": { "id": "t-1" } }
    }));
    // Initial userMessage echo must dedupe against optimistic send.
    s.apply_record(&json!({
        "method": "item/started",
        "params": { "threadId": "th-1", "item": { "id": "u-1", "type": "userMessage", "content": [{ "type": "text", "text": "initial" }] } }
    }));
    s.apply_record(&json!({
        "method": "item/completed",
        "params": { "threadId": "th-1", "item": { "id": "u-1", "type": "userMessage", "content": [{ "type": "text", "text": "initial" }] } }
    }));
    s.apply_record(&json!({
        "method": "item/started",
        "params": { "threadId": "th-1", "item": { "id": "c-1", "type": "commandExecution", "command": ["echo", "hi"] } }
    }));

    let img = ChatImage::new("QUJD", "image/png");
    assert!(s.send_with_images("steer codex", std::slice::from_ref(&img)).is_empty());
    let effects = s.steer_queued(0);
    let line = match effects.as_slice() {
        [Effect::SendLine(line)] => line,
        other => panic!("expected Codex SendLine, got {other:?}"),
    };
    let req: serde_json::Value = serde_json::from_str(line).unwrap();
    assert_eq!(req["method"], "turn/steer");
    assert_eq!(req["params"]["input"][1]["type"], "image");

    s.apply_record(&json!({ "id": req["id"], "result": { "turnId": "t-1" } }));
    s.apply_record(&json!({
        "method": "item/completed",
        "params": { "threadId": "th-1", "item": { "id": "c-1", "type": "commandExecution", "status": "completed", "aggregatedOutput": "hi" } }
    }));
    s.apply_record(&json!({
        "method": "item/started",
        "params": {
            "threadId": "th-1",
            "item": {
                "id": "u-2",
                "type": "userMessage",
                "content": [
                    { "type": "text", "text": "steer codex" },
                    { "type": "image", "url": "data:image/png;base64,QUJD" }
                ]
            }
        }
    }));
    s.apply_record(&json!({
        "method": "item/completed",
        "params": {
            "threadId": "th-1",
            "item": {
                "id": "u-2",
                "type": "userMessage",
                "content": [
                    { "type": "text", "text": "steer codex" },
                    { "type": "image", "url": "data:image/png;base64,QUJD" }
                ]
            }
        }
    }));
    s.apply_record(&json!({
        "method": "item/agentMessage/delta",
        "params": { "threadId": "th-1", "itemId": "a-2", "delta": "steered reply" }
    }));
    s.apply_record(&json!({
        "method": "item/completed",
        "params": { "threadId": "th-1", "item": { "id": "a-2", "type": "agentMessage", "text": "steered reply" } }
    }));
    s.apply_record(&json!({
        "method": "turn/completed",
        "params": { "threadId": "th-1", "turn": { "id": "t-1", "status": "completed" } }
    }));

    assert_eq!(s.messages.len(), 4);
    assert_eq!((s.messages[0].role, s.messages[0].text.as_str()), (Role::User, "initial"));
    assert_eq!(s.messages[1].role, Role::Tool);
    assert_eq!((s.messages[2].role, s.messages[2].text.as_str()), (Role::User, "steer codex"));
    assert_eq!(s.messages[2].images, vec![img]);
    assert_eq!((s.messages[3].role, s.messages[3].text.as_str()), (Role::Assistant, "steered reply"));

    // Path 2: RPC ack without wire userMessage item still flushes before the next agentMessage;
    // RPC error drops the steer without leaving a ghost user bubble.
    let mut s2 = ChatSessionState::new("codex-2", AgentKind::Codex, "C:/work");
    s2.set_started();
    s2.codex_thread_id = Some("th-2".into());
    let _ = s2.send("first");
    s2.apply_record(&json!({
        "method": "turn/started",
        "params": { "threadId": "th-2", "turn": { "id": "t-2" } }
    }));
    s2.apply_record(&json!({
        "method": "item/agentMessage/delta",
        "params": { "threadId": "th-2", "itemId": "a-1", "delta": "working" }
    }));
    let ok_eff = s2.steer("accepted steer");
    let ok_req: serde_json::Value = match ok_eff.as_slice() {
        [Effect::SendLine(l)] => serde_json::from_str(l).unwrap(),
        other => panic!("expected SendLine, got {other:?}"),
    };
    let err_eff = s2.steer("rejected steer");
    let err_req: serde_json::Value = match err_eff.as_slice() {
        [Effect::SendLine(l)] => serde_json::from_str(l).unwrap(),
        other => panic!("expected SendLine, got {other:?}"),
    };
    s2.apply_record(&json!({ "id": ok_req["id"], "result": { "turnId": "t-2" } }));
    s2.apply_record(&json!({ "id": err_req["id"], "error": { "message": "turn busy" } }));
    // Old assistant item completes without splitting.
    s2.apply_record(&json!({
        "method": "item/agentMessage/delta",
        "params": { "threadId": "th-2", "itemId": "a-1", "delta": " still" }
    }));
    s2.apply_record(&json!({
        "method": "item/completed",
        "params": { "threadId": "th-2", "item": { "id": "a-1", "type": "agentMessage", "text": "working still" } }
    }));
    // New assistant item triggers flush of accepted steer right before it.
    s2.apply_record(&json!({
        "method": "item/agentMessage/delta",
        "params": { "threadId": "th-2", "itemId": "a-2", "delta": "after steer" }
    }));
    s2.apply_record(&json!({
        "method": "turn/completed",
        "params": { "threadId": "th-2", "turn": { "id": "t-2", "status": "completed" } }
    }));

    let user_texts: Vec<&str> = s2.messages.iter().filter(|m| m.role == Role::User).map(|m| m.text.as_str()).collect();
    assert_eq!(user_texts, vec!["first", "accepted steer"]);
    let steer_pos = s2.messages.iter().position(|m| m.role == Role::User && m.text == "accepted steer").unwrap();
    let old_asst_pos = s2.messages.iter().position(|m| m.role == Role::Assistant && m.text == "working still").unwrap();
    let new_asst_pos = s2.messages.iter().position(|m| m.role == Role::Assistant && m.text == "after steer").unwrap();
    assert!(old_asst_pos < steer_pos && steer_pos < new_asst_pos);
}
