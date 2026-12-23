use super::*;
use crate::chat::engine::{side_spec, side_tab_id};
use mt_gpui_chat::model::claude::claude_history_records;
use mt_gpui_chat::model::codex::codex_history_records;
use mt_gpui_chat::model::reply::{make_reply_ref, ChatReplyRole};
use mt_gpui_chat::model::reply::decode_reply;
use mt_gpui_chat::model::task_dock::{task_snapshot, TaskSource};
use mt_gpui_chat::view::state::Role;

fn session(agent: AgentKind) -> ChatSessionState {
    let mut s = ChatSessionState::new("tab1", agent, "C:/work");
    s.set_started();
    s
}

fn send_lines(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::SendLine(line) => Some(line.clone()),
            _ => None,
        })
        .collect()
}

fn pi_auth(exists: bool, readable: bool, providers: Vec<&str>) -> mt_core::pi_auth::PiAuth {
    mt_core::pi_auth::PiAuth {
        path: r"C:\Users\me\.pi\agent\auth.json".into(),
        agent_dir: r"C:\Users\me\.pi\agent".into(),
        exists,
        readable,
        providers: providers.into_iter().map(String::from).collect(),
        error: None,
    }
}

// --------------------------------------------------------- Priority 1: signin app contract

#[test]
fn pi_login_hint_must_not_raise_proactive_warning_for_empty_missing_or_unreadable_auth() {
    // Oracle chat-signin.ts: "`auth.json` is a fact, never a trigger — an empty provider
    // list must never raise a warning on its own. It only ever enriches a sentence pi
    // already earned."
    let missing = pi_auth(false, false, vec![]);
    let unreadable = pi_auth(true, false, vec![]);
    let empty = pi_auth(true, true, vec![]);
    let populated = pi_auth(true, true, vec!["anthropic"]);

    assert_eq!(
        AgentKind::Pi.login_hint(Some(&empty)),
        None,
        "empty auth.json must NOT trigger a proactive login banner"
    );
    assert_eq!(
        AgentKind::Pi.login_hint(Some(&missing)),
        None,
        "missing auth.json must NOT trigger a proactive login banner"
    );
    assert_eq!(
        AgentKind::Pi.login_hint(Some(&unreadable)),
        None,
        "unreadable auth.json must NOT trigger a proactive login banner"
    );
    assert_eq!(AgentKind::Pi.login_hint(Some(&populated)), None);
}

#[test]
fn pi_open_and_prompt_failures_set_signin_notice_only_on_real_refusal_or_unreachable() {
    let mut s = session(AgentKind::Pi);
    s.note_open_failure("pi did not answer within 15s");
    assert_eq!(s.signin_notice, None);

    s.note_open_failure(
        "pi did not answer within 15s (pi said: No models available. Use /login to log into a provider.)",
    );
    assert_eq!(
        s.signin_notice.as_deref(),
        Some("pi has no model it can sign in to.")
    );

    let mut s2 = session(AgentKind::Pi);
    let no_model = s2.note_pi_prompt_failure(
        "No model selected.\n\nUse /login to log into a provider.",
    );
    assert!(!no_model.sign_in_required);
    assert_eq!(s2.signin_notice, None);

    let overloaded = s2.note_pi_prompt_failure("The model is overloaded, try again later");
    assert!(!overloaded.sign_in_required);
    assert_eq!(s2.signin_notice, None);
}

// --------------------------------------------------------- Priority 3: task dock cross-turn

#[test]
fn finished_todo_list_from_prior_turn_clears_when_next_prompt_starts() {
    // Oracle test-chat-tasks.ts:316-320:
    //   expect('a finished list from the last turn docks nothing',
    //     dockedTaskList([plan('t7', { content: 'Done', status: 'completed' }), said('u2')]) === null)
    let mut s = session(AgentKind::Claude);
    let done = task_snapshot(
        "TodoWrite",
        Some(&json!({ "todos": [{ "content": "Done", "status": "completed" }] })),
        None,
    )
    .unwrap();
    s.task_dock.observe(done);
    assert!(s.task_dock.current().is_some());

    // Starting a new user prompt opens the next turn.
    let _ = s.send("next turn prompt");
    assert_eq!(
        s.task_dock.current(),
        None,
        "a completed todo list from the previous turn must not linger after a new user prompt"
    );
}

#[test]
fn half_finished_todo_list_carries_only_open_steps_across_turn() {
    // Oracle test-chat-tasks.ts:357-366:
    //   carried = dockedTaskList([plan(Done completed, Open in_progress), said('u3')])
    //   carried.tasks.length === 1 && carried.tasks[0].label === 'Open' && progress == (0, 1)
    let mut s = session(AgentKind::Claude);
    let half = task_snapshot(
        "TodoWrite",
        Some(&json!({
            "todos": [
                { "content": "Done", "status": "completed" },
                { "content": "Open", "status": "in_progress" }
            ]
        })),
        None,
    )
    .unwrap();
    s.task_dock.observe(half);

    let _ = s.send("next turn prompt");
    let carried = s
        .task_dock
        .current()
        .expect("half-finished list should remain open across turns");
    assert_eq!(
        carried.tasks.len(),
        1,
        "completed steps from prior turn must be stripped; got {:?}",
        carried.tasks
    );
    assert_eq!(carried.tasks[0].label, "Open");
    assert_eq!(carried.progress(), (0, 1));
}

#[test]
fn failed_goal_tool_result_does_not_update_task_dock() {
    // Oracle test-chat-tasks.ts:242-245: a failed goal call must not draw a card or hijack dock.
    let mut s = session(AgentKind::Pi);
    s.apply_record(&json!({
        "type": "tool_execution_start",
        "toolCallId": "g-bad",
        "toolName": "update_goal_task",
        "args": {}
    }));
    s.apply_record(&json!({
        "type": "tool_execution_end",
        "toolCallId": "g-bad",
        "toolName": "update_goal_task",
        "isError": true,
        "result": {
            "content": [{ "type": "text", "text": "goal rejected" }],
            "details": {
                "goal": {
                    "objective": "should not dock",
                    "status": "active",
                    "taskList": { "tasks": [{ "id": "a", "title": "A", "status": "pending" }] }
                }
            }
        }
    }));
    assert_eq!(
        s.task_dock.current(),
        None,
        "a failed goal tool execution (isError: true) must not update task_dock"
    );
}

// --------------------------------------------------------- Priority 9: side-spec

#[test]
fn side_tab_id_sanitizes_truncates_and_handles_illegal_only_ids() {
    let valid_chars = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    };

    let sanitized = side_tab_id("tab 1/../x#y", 3);
    assert!(valid_chars(&sanitized), "{sanitized}");
    assert!(sanitized.len() <= 128);
    assert!(sanitized.ends_with("-side-3"));

    let long = side_tab_id(&"x".repeat(400), 12);
    assert!(valid_chars(&long), "{long}");
    assert_eq!(long.len(), 128);
    assert!(long.ends_with("-side-12"));

    let slashes = side_tab_id("///", 1);
    assert!(valid_chars(&slashes), "{slashes}");
}

#[test]
fn side_spec_inheritance_rules_for_pi_claude_and_codex() {
    // Pi: fresh, new session id, strips permission & bot_id & session_file & fork_from.
    let pi_base = mt_core::chat_process::ChatProcessSpec {
        tab_id: "tab-1".into(),
        cwd: r"C:\work".into(),
        agent: Some("pi".into()),
        permission: Some("bypassPermissions".into()),
        session_file: Some(r"C:\work\old.jsonl".into()),
        session_id: Some("old-session".into()),
        fork_from: Some("parent".into()),
        fresh: Some(false),
        provider: Some("anthropic".into()),
        model: Some("sonnet".into()),
        extra_args: vec!["--verbose".into()],
        bot_id: Some("bot-3".into()),
    };
    let pi_side = side_spec(&pi_base, 1, "11111111-1111-4111-8111-111111111111");
    assert_eq!(pi_side.agent.as_deref(), Some("pi"));
    assert_eq!(
        pi_side.session_id.as_deref(),
        Some("11111111-1111-4111-8111-111111111111")
    );
    assert_eq!(pi_side.fresh, Some(true));
    assert_eq!(pi_side.session_file, None);
    assert_eq!(pi_side.fork_from, None);
    assert_eq!(pi_side.permission, None);
    assert_eq!(pi_side.provider.as_deref(), Some("anthropic"));
    assert_eq!(pi_side.model.as_deref(), Some("sonnet"));
    assert_eq!(pi_side.bot_id, None);
    assert_eq!(pi_side.extra_args, vec!["--verbose".to_string()]);

    // Claude: fresh, new session id, keeps permission & model, drops provider & session_file.
    let claude_base = mt_core::chat_process::ChatProcessSpec {
        tab_id: "tab-1".into(),
        cwd: r"C:\work".into(),
        agent: Some("claude".into()),
        permission: Some("acceptEdits".into()),
        session_file: Some(r"C:\work\.claude.jsonl".into()),
        session_id: Some("conv-7".into()),
        fork_from: None,
        fresh: None,
        provider: Some("anthropic".into()),
        model: Some("sonnet".into()),
        extra_args: vec!["--verbose".into()],
        bot_id: None,
    };
    let claude_side = side_spec(&claude_base, 1, "22222222-2222-4222-8222-222222222222");
    assert_eq!(claude_side.agent.as_deref(), Some("claude"));
    assert_ne!(claude_side.session_id, claude_base.session_id);
    assert_eq!(claude_side.fresh, Some(true));
    assert_eq!(claude_side.session_file, None);
    assert_eq!(claude_side.permission.as_deref(), Some("acceptEdits"));
    assert_eq!(claude_side.model.as_deref(), Some("sonnet"));
    assert_eq!(claude_side.provider, None);

    // Codex: session_id = None, fresh = true, keeps permission & model, drops provider.
    let codex_base = mt_core::chat_process::ChatProcessSpec {
        tab_id: "tab-1".into(),
        cwd: r"C:\work".into(),
        agent: Some("codex".into()),
        permission: Some("auto".into()),
        session_file: None,
        session_id: Some("thread-9".into()),
        fork_from: None,
        fresh: None,
        provider: Some("openai".into()),
        model: Some("gpt-5".into()),
        extra_args: Vec::new(),
        bot_id: None,
    };
    let codex_side = side_spec(&codex_base, 1, "33333333-3333-4333-8333-333333333333");
    assert_eq!(codex_side.agent.as_deref(), Some("codex"));
    assert_eq!(codex_side.session_id, None);
    assert_eq!(codex_side.fresh, Some(true));
    assert_eq!(codex_side.permission.as_deref(), Some("auto"));
    assert_eq!(codex_side.model.as_deref(), Some("gpt-5"));
    assert_eq!(codex_side.provider, None);
}

#[test]
fn side_spec_drops_provider_without_model_and_drops_empty_model() {
    // Oracle test-chat-side-spec.ts:132-147:
    // - Pi with provider but no model must drop provider.
    // - Empty model string "" must be dropped to None.
    let no_model = mt_core::chat_process::ChatProcessSpec {
        tab_id: "tab-1".into(),
        cwd: r"C:\work".into(),
        agent: Some("pi".into()),
        permission: None,
        session_file: None,
        session_id: None,
        fork_from: None,
        fresh: None,
        provider: Some("anthropic".into()),
        model: None,
        extra_args: Vec::new(),
        bot_id: None,
    };
    let s1 = side_spec(&no_model, 1, "11111111-1111-4111-8111-111111111111");
    assert_eq!(
        s1.provider, None,
        "provider without model must be dropped"
    );

    let empty_model = mt_core::chat_process::ChatProcessSpec {
        model: Some(String::new()),
        ..no_model
    };
    let s2 = side_spec(&empty_model, 1, "22222222-2222-4222-8222-222222222222");
    assert_eq!(s2.model, None, "empty model string must be dropped to None");
    assert_eq!(
        s2.provider, None,
        "provider with empty model must also be dropped"
    );
}

// --------------------------------------------------------- Priority 9: reply-wire

#[test]
fn reply_wire_claude_and_codex_reopen_preserve_quotes_and_strip_preamble() {
    let at = 1_795_770_843_000i64;
    let reference = make_reply_ref(
        ChatReplyRole::Assistant,
        "The build fails on Windows.",
        Some(at),
    )
    .unwrap();
    let prompt = with_reply("Why?", Some(&reference));

    // Claude JSONL reopen with truncated 40-line quote.
    let long = (0..40)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let cut = make_reply_ref(ChatReplyRole::Assistant, &long, Some(at)).unwrap();
    let cut_prompt = with_reply("Why?", Some(&cut));
    let claude_jsonl = format!(
        "{}\n{}\n",
        json!({
            "type": "user",
            "uuid": "u1",
            "timestamp": "2026-11-10T07:00:00.000Z",
            "message": { "role": "user", "content": [{ "type": "text", "text": prompt }] }
        }),
        json!({
            "type": "user",
            "uuid": "u2",
            "timestamp": "2026-11-10T07:00:01.000Z",
            "message": { "role": "user", "content": [{ "type": "text", "text": cut_prompt }] }
        })
    );
    let claude_records = claude_history_records(&claude_jsonl);
    assert_eq!(claude_records.len(), 2);
    let extract_msg_text = |rec: &mt_gpui_chat::model::types::JournalRecord| -> String {
        if let Some(content) = rec.fields.get("message").and_then(|m| m.get("content")) {
            if let Some(s) = content.as_str() {
                return s.to_string();
            }
            if let Some(arr) = content.as_array() {
                return arr
                    .iter()
                    .filter_map(|b| b.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("");
            }
        }
        rec.fields
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };

    let first_text = extract_msg_text(&claude_records[0]);
    let decoded_first = decode_reply(&first_text);
    assert_eq!(decoded_first.text, "Why?");
    assert_eq!(decoded_first.reply.as_ref(), Some(&reference));

    let second_text = extract_msg_text(&claude_records[1]);
    let decoded_cut = decode_reply(&second_text);
    assert_eq!(decoded_cut.text, "Why?");
    let cut_reply = decoded_cut.reply.expect("truncated reply survives reopen");
    assert!(cut_reply.truncated);
    assert!(cut_reply.text.ends_with('…'));
    assert_eq!(cut_reply.text, cut.text);

    // Codex resumed thread with <environment_context> preamble + quote.
    let codex_turns = vec![json!({
        "startedAt": 1_700_000_000,
        "completedAt": 1_700_000_001,
        "items": [{
            "type": "userMessage",
            "id": "i1",
            "clientId": "c1",
            "content": [
                { "type": "text", "text": "<environment_context>\n  <cwd>/tmp</cwd>\n</environment_context>" },
                { "type": "text", "text": prompt, "text_elements": [] }
            ]
        }]
    })];
    let codex_records = codex_history_records(&codex_turns);
    let user_rec = codex_records
        .iter()
        .find(|r| r.kind == "message" || r.kind == "input")
        .expect("user record from codex history");
    let codex_text = extract_msg_text(user_rec);
    let codex_decoded = decode_reply(&codex_text);
    assert_eq!(codex_decoded.text, "Why?");
    assert_eq!(codex_decoded.reply.as_ref(), Some(&reference));
}

// --------------------------------------------------------- Priority 5/9: rewind/fork/queue-hold

#[test]
fn codex_revert_falls_back_to_rollback_on_jsonrpc_error_code_minus_32601() {
    // Oracle: JSON-RPC method-not-found is error.code === -32601, even when error.message
    // does not literally contain "-32601" or "method not found".
    let mut s = session(AgentKind::Codex);
    s.codex_thread_id = Some("t1".into());
    let effects = s.rewind_codex("turn-2", 1, "redo");
    let req: Value = serde_json::from_str(&send_lines(&effects)[0]).unwrap();
    let id = req["id"].as_u64().unwrap();

    let fallback = s.apply_codex_response(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": -32601, "message": "not supported on this server" }
    }));
    let lines = send_lines(&fallback);
    assert!(
        !lines.is_empty(),
        "JSON-RPC error.code == -32601 must trigger thread/rollback fallback"
    );
    let fb_req: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(fb_req["method"], "thread/rollback");
}

#[test]
fn codex_rewind_prunes_stale_codex_turns() {
    // Oracle: rewinding before turn-2 must remove turn-2 from tracked codex turns.
    let mut s = session(AgentKind::Codex);
    s.codex_thread_id = Some("t1".into());
    s.codex_turns = vec!["turn-1".into(), "turn-2".into()];
    let effects = s.rewind_codex("turn-2", 1, "redo");
    let req: Value = serde_json::from_str(&send_lines(&effects)[0]).unwrap();
    let id = req["id"].as_u64().unwrap();

    s.apply_codex_response(&json!({ "jsonrpc": "2.0", "id": id, "result": {} }));
    assert_eq!(
        s.codex_turns,
        vec!["turn-1".to_string()],
        "codex_turns must prune rewound turn IDs instead of keeping stale turns"
    );
}

#[test]
fn codex_fork_unsubscribes_forked_thread_from_current_process() {
    // Oracle test-chat-codex.ts:1152-1154:
    //   check('a fork is unsubscribed from this process', () => {
    //     assert.deepEqual(fake.asked('thread/unsubscribe').at(-1), { threadId: 'thread-fork' })
    //   })
    let mut s = session(AgentKind::Codex);
    s.codex_thread_id = Some("thread-orig".into());
    let effects = s.start_codex_fork("turn-1", "forked text");
    let req: Value = serde_json::from_str(&send_lines(&effects)[0]).unwrap();
    let id = req["id"].as_u64().unwrap();

    let after = s.apply_codex_response(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": { "thread": { "id": "thread-fork", "turns": [] } }
    }));
    let lines = send_lines(&after);
    assert!(
        lines.iter().any(|l| {
            serde_json::from_str::<Value>(l)
                .ok()
                .is_some_and(|v| {
                    v["method"] == "thread/unsubscribe"
                        && v["params"]["threadId"] == "thread-fork"
                })
        }),
        "thread/fork response must emit thread/unsubscribe for 'thread-fork'; got {lines:?}"
    );
}

#[test]
fn pi_fork_rewind_resets_usage_before_refresh_settles() {
    // Oracle: Pi fork/rewind clears cached usage so stale token counts do not linger.
    let mut s = session(AgentKind::Pi);
    s.conversation_id = Some("11111111-1111-4111-8111-111111111111".into());
    s.usage = Some(mt_gpui_chat::model::types::ChatUsage {
        context: 5_000.0,
        window: 200_000.0,
        percent: 2.5,
        input: 4_000.0,
        output: 1_000.0,
        cache_read: 0.0,
        cache_write: 0.0,
        estimated: Some(false),
        cache_hit_rate: None,
        tps: None,
    });
    let effects = s.rewind_pi("entry-1", "redo");
    let req: Value = serde_json::from_str(&send_lines(&effects)[0]).unwrap();
    let id = req["id"].as_str().unwrap();

    s.apply_record(&json!({
        "type": "response",
        "id": id,
        "command": "fork",
        "success": true,
        "data": { "text": "redo", "cancelled": false }
    }));
    assert_eq!(
        s.usage, None,
        "Pi fork/rewind must clear stale usage before refresh settles"
    );
}

// --------------------------------------------------------- Priority 8: timeline on engine

#[test]
fn pi_live_turn_dedupes_user_echo_and_replaces_streamed_assistant() {
    let mut s = session(AgentKind::Pi);
    let _ = s.send("say hello");
    s.apply_record(&json!({ "type": "agent_start" }));
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "Hel" }
    }));
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "lo" }
    }));
    s.apply_record(&json!({
        "type": "message_end",
        "message": { "role": "assistant", "content": [{ "type": "text", "text": "Hello" }] }
    }));
    s.apply_record(&json!({
        "type": "message_end",
        "message": { "role": "user", "content": "say hello" }
    }));
    s.apply_record(&json!({ "type": "agent_settled", "aborted": false }));

    let user_rows: Vec<_> = s.messages.iter().filter(|m| m.role == Role::User).collect();
    let assistant_rows: Vec<_> = s
        .messages
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .collect();
    assert_eq!(user_rows.len(), 1);
    assert_eq!(user_rows[0].text, "say hello");
    assert_eq!(assistant_rows.len(), 1);
    assert_eq!(assistant_rows[0].text, "Hello");
}

#[test]
fn pi_queue_hold_cancels_in_flight_clear_queue_drain_race() {
    // Oracle test-chat-queue-hold.ts:242-269:
    // When `agent_settled` starts draining queued follow-ups (`clear_queue` in flight) and
    // `hold_queue()` is called before `clear_queue` answers, zero prompts may be sent when
    // `clear_queue` resolves, even after `release_queue()`.
    let _ = TaskSource::Todo;
    let mut s = session(AgentKind::Pi);
    let drain_effects = s.begin_pi_clear_queue_drain();
    let drain_lines = send_lines(&drain_effects);
    assert_eq!(drain_lines.len(), 1);
    let req: Value = serde_json::from_str(&drain_lines[0]).unwrap();
    assert_eq!(req["type"], "clear_queue");
    let clear_id = req["id"].as_str().unwrap().to_string();

    // Failure lands while `clear_queue` is still in flight.
    let _ = s.hold_queue();
    let after_answer = s.apply_record(&json!({
        "type": "response",
        "id": clear_id,
        "command": "clear_queue",
        "success": true,
        "data": { "steering": [], "followUp": ["a", "b"] }
    }));
    assert!(
        after_answer.is_empty(),
        "held in-flight clear_queue must send zero prompts; got {after_answer:?}"
    );

    // Releasing lets future drains run again on the next settlement.
    s.release_queue();
    let next_drain = s.begin_pi_clear_queue_drain();
    let next_req: Value = serde_json::from_str(&send_lines(&next_drain)[0]).unwrap();
    let next_id = next_req["id"].as_str().unwrap();
    let resumed = s.apply_record(&json!({
        "type": "response",
        "id": next_id,
        "command": "clear_queue",
        "success": true,
        "data": { "steering": [], "followUp": ["a"] }
    }));
    assert_eq!(
        resumed,
        vec![Effect::SendPrompt {
            agent: AgentKind::Pi,
            text: "a".into()
        }]
    );
}
