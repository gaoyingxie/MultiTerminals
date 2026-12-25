use super::*;
use mt_gpui_chat::view::state::{ChatMessage, MessageStatus};
use mt_gpui_chat::model::reply::{make_reply_ref, ChatReplyRole};
use mt_gpui_chat::view::state::Role;
use mt_gpui_chat::model::capabilities::ChatMcpServerInfo;
use mt_gpui_chat::model::fork::ForkTarget;
use mt_gpui_chat::model::persist::PersistedChatSession;
use mt_gpui_chat::model::reply::decode_reply;
use mt_gpui_chat::model::rpc::ForkMessage;

fn session(agent: AgentKind) -> ChatSessionState {
    let mut s = ChatSessionState::new("tab1", agent, "C:/work");
    s.set_started();
    s
}

fn send_line_text(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::SendLine(line) => Some(line.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn title_seeding_respects_auto_and_manual_flags() {
    let mut s = session(AgentKind::Pi);
    s.seed_title_from("/compact\n@docs/chat-mode.md Fix **the** bug");
    assert_eq!(s.title, "Fix the bug");
    assert_eq!(s.title_auto, Some(true));
    s.seed_title_from("Another first line");
    assert_eq!(s.title, "Fix the bug", "seed runs once");
    s.apply_agent_title("Generated title");
    assert_eq!(s.title, "Generated title");
    s.rename("My name");
    assert_eq!(s.title_auto, Some(false));
    s.apply_agent_title("Should not replace");
    assert_eq!(s.title, "My name");
    let mut fresh = session(AgentKind::Pi);
    fresh.echo_user_with_images("hello world", &[]);
    // echo seeds only through seed_title_from in the workspace/engine hook.
    fresh.seed_title_from("hello world");
    assert_eq!(fresh.title, "hello world");
}

#[test]
fn pi_session_info_changed_respects_manual_and_fixed_titles() {
    let mut s = session(AgentKind::Pi);
    s.apply_record(&json!({"type": "session_info_changed", "name": "Generated title"}));
    assert_eq!(s.title, "Generated title");
    assert_eq!(s.title_auto, Some(true));

    // Main and hand-renamed threads keep their title when pi reports a name.
    let mut main = session(AgentKind::Pi);
    main.title = "Main".into();
    main.title_auto = Some(false);
    main.apply_record(&json!({"type": "session_info_changed", "name": "Auto rename attempt"}));
    assert_eq!(main.title, "Main");
    assert_eq!(main.title_auto, Some(false));
}

#[test]
fn echo_user_seed_uses_auto_title_via_engine_hook() {
    // The engine's echo_user_with_images seeds the title through seed_title_from.
    let mut s = session(AgentKind::Pi);
    s.echo_user_with_images("@src/main.rs **Fix** [it](http://x)", &[]);
    assert_eq!(s.title, "Fix it");
    assert_eq!(s.title_auto, Some(true));
    // A user message carrying an envelope titles from the reader's words.
    let mut s2 = session(AgentKind::Pi);
    let reference = make_reply_ref(ChatReplyRole::Assistant, "quoted", None).unwrap();
    let wire = with_reply("real question", Some(&reference));
    s2.echo_user_with_images(&wire, &[]);
    assert_eq!(s2.title, "real question");
}

#[test]
fn send_wraps_reply_envelope_and_clears_target() {
    let mut s = session(AgentKind::Pi);
    let reference = make_reply_ref(ChatReplyRole::Assistant, "the quoted answer", Some(1_700_000_000_000)).unwrap();
    s.set_reply_target(Some(reference.clone()));
    let effects = s.send("follow up");
    assert!(s.reply_target.is_none());
    let row = s.messages.last().unwrap();
    assert_eq!(row.role, Role::User);
    assert!(row.text.starts_with("<mt-reply "));
    assert!(row.text.contains("the quoted answer"));
    assert!(row.text.ends_with("follow up"));
    let decoded = decode_reply(&row.text);
    assert_eq!(decoded.reply.as_ref(), Some(&reference));
    assert_eq!(decoded.text, "follow up");
    match &effects[0] {
        Effect::SendPrompt { text, .. } => assert_eq!(text, &row.text),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(s.history.items(), &["follow up".to_string()]);
}

#[test]
fn busy_send_queues_envelope_and_reply_survives_queued_edit_restore() {
    let mut s = session(AgentKind::Claude);
    s.busy = true;
    let reference = make_reply_ref(ChatReplyRole::User, "earlier", None).unwrap();
    s.set_reply_target(Some(reference.clone()));
    let effects = s.send("queued reply");
    assert!(effects.is_empty());
    assert_eq!(s.queue.len(), 1);
    assert!(s.queue[0].text.starts_with("<mt-reply "));
    let (stripped, restored) = strip_for_edit(&s.queue[0].text);
    assert_eq!(stripped, "queued reply");
    assert_eq!(restored, Some(reference));
    // Editing through the wire keeps the envelope format.
    let wire = with_reply("edited", restored.as_ref());
    assert!(s.edit_queued(0, &wire));
    assert!(s.queue[0].text.starts_with("<mt-reply "));
    assert!(s.queue[0].text.ends_with("edited"));
}

#[test]
fn queued_edit_restore_keeps_quote_blocks_and_strips_reply_envelope() {
    let reference = make_reply_ref(ChatReplyRole::Assistant, "answer", None).unwrap();
    let prompt = with_reply("> quoted line\n\n— Assistant reply\n\nfollow up", Some(&reference));
    let (stored, reply) = strip_for_edit(&prompt);
    assert_eq!(reply, Some(reference));
    let (body, quotes) = mt_gpui_chat::model::quote::parse_quotes(&stored);
    assert_eq!(body, "follow up");
    assert_eq!(quotes.len(), 1);
    assert_eq!(quotes[0].text, "quoted line");
}

#[test]
fn history_recall_uses_visible_user_words() {
    let mut s = session(AgentKind::Pi);
    let reference = make_reply_ref(ChatReplyRole::Assistant, "q", None).unwrap();
    s.messages.push(mt_gpui_chat::view::state::ChatMessage::new(
        Role::User,
        with_reply("first prompt", Some(&reference)),
    ));
    s.messages.push(mt_gpui_chat::view::state::ChatMessage::new(
        Role::User,
        "second prompt",
    ));
    assert_eq!(s.recall_prompt(-1).as_deref(), Some("second prompt"));
    assert_eq!(s.recall_prompt(-1).as_deref(), Some("first prompt"));
    assert_eq!(s.recall_prompt(1).as_deref(), Some("second prompt"));
    assert_eq!(s.recall_prompt(1).as_deref(), Some(""));
}

#[test]
fn draft_tabs_track_composer_and_pending_text() {
    let mut s = session(AgentKind::Pi);
    s.update_composer_text("draft one");
    assert_eq!(s.drafts.current(), "draft one");
    assert!(s.add_draft());
    s.update_composer_text("draft two");
    assert_eq!(s.drafts.tabs().len(), 2);
    assert_eq!(s.select_draft(0).as_deref(), Some("draft one"));
    assert!(s.close_draft(1));
    assert_eq!(s.drafts.tabs(), &["draft one".to_string()]);
    s.set_pending_composer("recalled");
    assert_eq!(s.take_pending_composer().as_deref(), Some("recalled"));
    assert!(s.take_pending_composer().is_none());
}

#[test]
fn pi_change_model_and_thinking_send_rpc_and_refresh_ladder() {
    let mut s = session(AgentKind::Pi);
    let effects = s.change_model(Some("deepseek".into()), "flash");
    assert_eq!(s.model.as_deref(), Some("flash"));
    assert_eq!(s.provider.as_deref(), Some("deepseek"));
    let lines = send_line_text(&effects);
    assert_eq!(lines.len(), 2);
    let first: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(first["type"], "set_model");
    assert_eq!(first["provider"], "deepseek");
    assert_eq!(first["modelId"], "flash");
    let second: Value = serde_json::from_str(&lines[1]).unwrap();
    assert_eq!(second["type"], "get_available_thinking_levels");

    let effects = s.set_thinking_level("high");
    assert_eq!(s.thinking_level.as_deref(), Some("high"));
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["type"], "set_thinking_level");
    assert_eq!(line["level"], "high");
    assert!(s.extra_args.contains(&"--thinking".to_string()));

    s.busy = true;
    let before = s.messages.len();
    let effects = s.change_model(Some("p".into()), "m");
    assert!(effects.is_empty());
    assert_eq!(s.messages.len(), before);
    assert!(s.hint_bar.as_ref().is_some_and(|h| h.text.contains("Wait for this turn to finish")));
}

#[test]
fn claude_model_permission_effort_use_control_channel() {
    let mut s = session(AgentKind::Claude);
    let effects = s.change_model(None, "sonnet");
    assert_eq!(s.model.as_deref(), Some("sonnet"));
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["type"], "control_request");
    assert_eq!(line["request"]["subtype"], "set_model");
    assert_eq!(line["request"]["model"], "sonnet");
    assert_eq!(s.controls.pending().len(), 1);

    let effects = s.change_permission(ChatPermission::Plan);
    assert_eq!(s.permission, ChatPermission::Plan);
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["request"]["subtype"], "set_permission_mode");
    assert_eq!(line["request"]["mode"], "plan");

    let effects = s.change_effort("high");
    assert_eq!(s.effort.as_deref(), Some("high"));
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["request"]["subtype"], "apply_flag_settings");
    assert_eq!(line["request"]["settings"]["effortLevel"], "high");
    assert_eq!(s.extra_args, vec!["--effort=high".to_string()]);

    // Control failures revert the optimistic pick and surface a notice.
    let ctrl_line = send_line_text(&effects).remove(0);
    let ctrl: Value = serde_json::from_str(&ctrl_line).unwrap();
    let request_id = ctrl["request_id"].as_str().unwrap();
    s.apply_control_response(&json!({
        "type": "control_response",
        "response": {"subtype": "error", "request_id": request_id, "error": "nope"}
    }));
    assert!(s.effort.is_none());
    assert_eq!(s.current_effort(), "medium");
    assert!(s.extra_args.is_empty());
    let restarted = s.restart_spec("tab1", None);
    assert!(restarted.extra_args.is_empty());
    assert!(!restarted.extra_args.iter().any(|arg| arg.contains("high")));
    assert!(mt_core::chat_process::validate(&restarted).is_ok());
    assert!(s.messages.last().unwrap().text.contains("Switching reasoning effort failed: nope"));
}

#[test]
fn codex_model_permission_effort_and_fork_requests() {
    let mut s = session(AgentKind::Codex);
    s.codex_thread_id = Some("thread-1".into());
    s.permission = ChatPermission::AcceptEdits;
    let effects = s.change_model(None, "gpt-5");
    assert_eq!(s.model.as_deref(), Some("gpt-5"));
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["method"], "thread/settings/update");
    assert_eq!(line["params"]["threadId"], "thread-1");
    assert_eq!(line["params"]["model"], "gpt-5");

    let effects = s.change_permission(ChatPermission::Plan);
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["params"]["approvalPolicy"], "on-request");
    assert_eq!(line["params"]["sandboxPolicy"]["type"], "readOnly");

    let effects = s.change_effort("high");
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["params"]["effort"], "high");

    let effects = s.start_codex_fork("turn-2", "the prompt");
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["method"], "thread/fork");
    assert_eq!(line["params"]["beforeTurnId"], "turn-2");
    assert_eq!(line["params"]["excludeTurns"], true);
    let request_id = line["id"].as_u64().unwrap();
    s.apply_codex_response(&json!({
        "jsonrpc": "2.0", "id": request_id,
        "result": {"thread": {"id": "thread-new"}}
    }));
    assert_eq!(
        s.pending_fork,
        Some(ForkTarget::codex("thread-new", "the prompt"))
    );
}

#[test]
fn mcp_panel_live_flow_handles_status_sign_in_toggle_and_fallback() {
    let mut s = session(AgentKind::Claude);
    let effects = s.open_mcp_panel();
    assert!(s.mcp_panel.open);
    assert_eq!(s.mcp_panel.source, McpSourceKind::Live);
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["request"]["subtype"], "mcp_status");
    let request_id = line["request_id"].as_str().unwrap().to_string();
    s.apply_control_response(&json!({
        "type": "control_response",
        "response": {
            "subtype": "success", "request_id": request_id,
            "response": {"mcpServers": [
                {"name": "docs", "status": "needs-auth", "config": {"type": "http"}},
                {"name": "local", "status": "connected", "tools": [1, 2]}
            ]}
        }
    }));
    assert_eq!(s.mcp_panel.servers.len(), 2);
    assert_eq!(s.mcp_panel.summary_text(), "1 connected · 1 need sign-in");
    assert!(!s.mcp_rows.is_empty());

    let effects = s.mcp_action(McpAction::SignIn { server: "docs".into() });
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["request"]["subtype"], "mcp_authenticate");
    let request_id = line["request_id"].as_str().unwrap().to_string();
    let effects = s.apply_control_response(&json!({
        "type": "control_response",
        "response": {
            "subtype": "success", "request_id": request_id,
            "response": {"authUrl": "https://login.test/auth", "callbackExpected": true}
        }
    }));
    assert_eq!(s.pending_open_url.as_deref(), Some("https://login.test/auth"));
    // Sign-in ends with a fresh mcp_status read.
    assert_eq!(s.mcp_panel.sign_in.as_ref().unwrap().server, "docs");
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["request"]["subtype"], "mcp_status");

    // Toggle: busy refused until the previous answer lands.
    let mut s2 = session(AgentKind::Claude);
    let _ = s2.open_mcp_panel();
    let effects = s2.mcp_action(McpAction::Toggle { server: "docs".into(), enabled: false });
    assert_eq!(send_line_text(&effects).len(), 1);
    assert!(s2.mcp_action(McpAction::Reconnect { server: "docs".into() }).is_empty());
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    let request_id = line["request_id"].as_str().unwrap();
    let effects = s2.apply_control_response(&json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": request_id, "response": {}}
    }));
    let next: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(next["request"]["subtype"], "mcp_status");

    // Failed live read falls back to degraded rows.
    let mut s3 = session(AgentKind::Claude);
    s3.capabilities.mcp_servers = vec![ChatMcpServerInfo::new("cfg", ChatMcpServerStatus::Configured)];
    let effects = s3.open_mcp_panel();
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    let request_id = line["request_id"].as_str().unwrap();
    s3.apply_control_response(&json!({
        "type": "control_response",
        "response": {"subtype": "error", "request_id": request_id, "error": "timed out"}
    }));
    assert_eq!(s3.mcp_panel.source, McpSourceKind::Reported);
    assert_eq!(s3.mcp_panel.servers[0].status, mt_gpui_chat::model::mcp_panel::McpPanelStatus::Unreported);
    assert_eq!(s3.mcp_panel.fallback_reason, "timed out");
}

#[test]
fn pi_session_is_read_only_mcp_panel() {
    let mut s = session(AgentKind::Pi);
    s.capabilities.mcp_servers = vec![ChatMcpServerInfo::new("docs", ChatMcpServerStatus::Connected)];
    let effects = s.open_mcp_panel();
    assert!(effects.is_empty());
    assert!(s.mcp_panel.open);
    assert_eq!(s.mcp_panel.source, McpSourceKind::Reported);
    assert!(s.mcp_panel.note.contains("pi lists its MCP servers"));
    assert!(!s.mcp_panel.servers[0].can_toggle);
}

#[test]
fn claude_initialize_and_system_init_populate_commands_models_and_mcp() {
    let mut s = session(AgentKind::Claude);
    s.apply_claude_initialize(&json!({
        "commands": [
            {"name": "review", "description": "Review code", "argumentHint": "<path>"},
            {"name": "deploy", "description": "Deploy app"}
        ],
        "models": [
            {"value": "sonnet", "displayName": "Sonnet"},
            {"value": "opus", "displayName": "Opus"}
        ]
    }));
    assert_eq!(s.models.len(), 2);
    assert_eq!(s.models[0].id, "sonnet");
    assert_eq!(s.reported_commands.len(), 2);
    assert_eq!(s.reported_commands[0].argument_hint.as_deref(), Some("<path>"));
    let names: Vec<String> = s.available_commands(false).into_iter().map(|c| c.name).collect();
    assert!(names.contains(&"mcp".to_string()));
    assert!(names.contains(&"review".to_string()));

    s.apply_claude_system(&json!({
        "subtype": "init",
        "session_id": "uuid-1",
        "model": "sonnet",
        "skills": ["deploy"],
        "slash_commands": ["review", "deploy"],
        "mcp_servers": [{"name": "docs", "status": "connected", "transport": "http"}]
    }));
    assert_eq!(s.conversation_id.as_deref(), Some("uuid-1"));
    assert_eq!(s.model.as_deref(), Some("sonnet"));
    assert_eq!(s.capabilities.mcp_servers.len(), 1);
    assert_eq!(s.capabilities.skills.len(), 1);
    assert_eq!(s.capabilities.skills[0].name, "deploy");
    assert_eq!(s.capabilities_summary(), "MCP 1 · Skills 1");
    assert_eq!(s.skill_command_text("deploy"), "/deploy ");
    s.apply_claude_system(&json!({"subtype": "session_title_changed", "title": "Nice title"}));
    assert_eq!(s.title, "Nice title");
    assert_eq!(s.title_auto, Some(true));
    s.apply_claude_system(&json!({"subtype": "session_state_changed", "state": "running"}));
    assert!(s.busy);
    s.apply_claude_system(&json!({"subtype": "session_state_changed", "state": "idle"}));
    assert!(!s.busy);
}

#[test]
fn pi_responses_populate_commands_thinking_and_state() {
    let mut s = session(AgentKind::Pi);
    s.apply_pi_response(&json!({
        "type": "response", "command": "get_commands", "success": true,
        "data": {"commands": [
            {"name": "/compact", "description": "d", "source": "extension"},
            {"name": "skill:deploy", "description": "Deploy", "source": "skill"}
        ]}
    }));
    let names: Vec<String> = s.reported_commands.iter().map(|c| c.name.clone()).collect();
    assert_eq!(names, vec!["compact", "skill:deploy"]);
    let available = s.available_commands(true);
    assert!(available.iter().any(|c| c.name == "skill:deploy"));
    assert_eq!(s.capabilities.skills[0].name, "deploy");
    assert_eq!(s.skill_command_text("deploy"), "/skill:deploy ");

    s.apply_pi_response(&json!({
        "type": "response", "command": "get_available_thinking_levels", "success": true,
        "data": {"levels": ["off", "high", "max"]}
    }));
    assert_eq!(s.thinking_levels, vec!["off", "high", "max"]);
    s.apply_pi_response(&json!({
        "type": "response", "command": "get_state", "success": true,
        "data": {
            "model": {"provider": "deepseek", "id": "flash"},
            "thinkingLevel": "high",
            "sessionId": "pi-session",
            "isStreaming": false
        }
    }));
    assert_eq!(s.model.as_deref(), Some("flash"));
    assert_eq!(s.provider.as_deref(), Some("deepseek"));
    assert_eq!(s.thinking_level.as_deref(), Some("high"));
    assert_eq!(s.conversation_id.as_deref(), Some("pi-session"));

    let effects = s.apply_pi_response(&json!({
        "type": "response", "command": "set_model", "success": true,
        "data": {"provider": "deepseek", "id": "flash-2"}
    }));
    assert_eq!(s.model.as_deref(), Some("flash-2"));
    assert_eq!(send_line_text(&effects).len(), 1);

    s.apply_pi_response(&json!({
        "type": "response", "command": "set_model", "success": false, "error": "bad model"
    }));
    assert!(s.messages.last().unwrap().text.contains("Switching model failed: bad model"));
}

#[test]
fn own_commands_parse_and_run_compaction_and_review() {
    assert_eq!(
        parse_own_command("/btw why does it fail?"),
        Some(OwnCommand::Side {
            name: "btw".into(),
            question: "why does it fail?".into()
        })
    );
    assert_eq!(
        parse_own_command("/side"),
        Some(OwnCommand::Side {
            name: "side".into(),
            question: "".into()
        })
    );
    assert_eq!(parse_own_command("/compact focus"), Some(OwnCommand::Compact { instructions: Some("focus".into()) }));
    assert_eq!(parse_own_command("/unknown x"), None);
    assert_eq!(parse_own_command("hello"), None);

    let mut pi = session(AgentKind::Pi);
    let effects = pi.run_own_command("/compact focus", true).unwrap();
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["type"], "compact");
    assert_eq!(line["customInstructions"], "focus");
    assert!(pi.busy && pi.compacting);
    pi.apply_record(&json!({ "type": "compaction_end", "reason": "manual", "result": { "summary": "ok" } }));
    assert!(!pi.busy && !pi.compacting);
    let effects = pi.run_own_command("/model deepseek/flash", true).unwrap();
    assert_eq!(send_line_text(&effects).len(), 2);
    assert_eq!(pi.model.as_deref(), Some("flash"));
    let effects = pi.run_own_command("/thinking max", true).unwrap();
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["type"], "set_thinking_level");
    let effects = pi.run_own_command("/new", true).unwrap();
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["type"], "new_session");

    let mut codex = session(AgentKind::Codex);
    codex.codex_thread_id = Some("t1".into());
    let effects = codex.run_own_command("/review check diffs", false).unwrap();
    assert!(codex.messages.last().unwrap().text.contains("/review check diffs"));
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["method"], "review/start");
    assert_eq!(line["params"]["target"]["type"], "custom");

    // Side commands are handled by the host, not the engine.
    assert!(pi.run_own_command("/btw hi", true).is_none());
}

#[test]
fn persistence_round_trips_selections_and_drafts() {
    let mut s = session(AgentKind::Claude);
    s.title = "Release review".into();
    s.title_auto = Some(true);
    s.conversation_id = Some("uuid-1".into());
    s.model = Some("sonnet".into());
    s.permission = ChatPermission::Plan;
    s.effort = Some("high".into());
    s.update_composer_text("my draft");
    let record = s.to_persisted();
    assert_eq!(record.id, "tab1");
    assert_eq!(record.agent, "claude");
    assert_eq!(record.surface_of(), "chat");
    assert_eq!(record.chat_model.as_deref(), Some("sonnet"));
    assert_eq!(record.chat_permission.as_deref(), Some("plan"));
    assert_eq!(record.chat_effort.as_deref(), Some("high"));
    assert_eq!(record.title_auto, Some(true));
    assert_eq!(record.chat_drafts.as_ref().unwrap(), &["my draft".to_string()]);

    let mut restored = ChatSessionState::new("tab2", AgentKind::Claude, "C:/other");
    restored.apply_persisted(&record);
    assert_eq!(restored.title, "Release review");
    assert_eq!(restored.title_auto, Some(true));
    assert_eq!(restored.model.as_deref(), Some("sonnet"));
    assert_eq!(restored.permission, ChatPermission::Plan);
    assert_eq!(restored.effort.as_deref(), Some("high"));
    assert_eq!(restored.conversation_id.as_deref(), Some("uuid-1"));
    assert_eq!(restored.drafts.current(), "my draft");
    assert_eq!(restored.composer_text, "my draft");
}

#[test]
fn legacy_pi_chat_thinking_only_restores_thinking_flag() {
    let record: PersistedChatSession = serde_json::from_value(json!({
        "id": "old-pi",
        "agent": "pi",
        "cwd": "C:/work",
        "chatThinking": "max"
    }))
    .unwrap();
    let mut state = ChatSessionState::new("old-pi", AgentKind::Pi, "C:/work");
    state.conversation_id = Some("session-1".into());
    state.apply_persisted(&record);
    assert_eq!(state.thinking_level.as_deref(), Some("max"));
    assert_eq!(state.effort.as_deref(), Some("max"));
    let spec = state.restart_spec("old-pi", None);
    assert_eq!(spec.extra_args, vec!["--thinking".to_string(), "max".to_string()]);
    assert!(mt_core::chat_process::validate(&spec).is_ok());
    assert!(mt_core::chat_process::build_args(&spec)
        .windows(2)
        .any(|pair| pair == ["--thinking", "max"]));
}

#[test]
fn persisted_empty_model_provider_and_invalid_effort_are_normalized() {
    let mut pi_record: PersistedChatSession = serde_json::from_value(json!({
        "id": "pi-stale",
        "agent": "pi",
        "cwd": "C:/work",
        "chatModel": "   ",
        "chatProvider": "claude",
        "chatEffort": "bogus",
        "chatThinking": "bogus"
    }))
    .unwrap();
    let mut pi = ChatSessionState::new("pi-stale", AgentKind::Pi, "C:/work");
    pi.conversation_id = Some("session-1".into());
    pi.apply_persisted(&pi_record);
    assert!(pi.model.is_none());
    assert!(pi.provider.is_none());
    assert!(pi.effort.is_none());
    assert!(pi.thinking_level.is_none());
    let spec = pi.restart_spec("pi-stale", None);
    assert!(mt_core::chat_process::validate(&spec).is_ok());
    pi_record.chat_provider = pi.provider.clone();
    assert!(pi.to_persisted().chat_provider.is_none());

    let codex_record: PersistedChatSession = serde_json::from_value(json!({
        "id": "codex-stale",
        "agent": "codex",
        "cwd": "C:/work",
        "chatModel": " gpt-5 ",
        "chatProvider": "openai",
        "chatEffort": "max",
        "chatPermission": "full"
    }))
    .unwrap();
    let mut codex = ChatSessionState::new("codex-stale", AgentKind::Codex, "C:/work");
    codex.apply_persisted(&codex_record);
    assert_eq!(codex.model.as_deref(), Some("gpt-5"));
    assert!(codex.provider.is_none());
    assert!(codex.effort.is_none(), "max is not a Codex level");
    assert_eq!(codex.permission, ChatPermission::BypassPermissions);
    let spec = codex.restart_spec("codex-stale", None);
    assert!(!spec.extra_args.iter().any(|arg| arg.contains("--effort")));
    assert!(mt_core::chat_process::validate(&spec).is_ok());
    let saved = codex.to_persisted();
    assert!(saved.chat_provider.is_none(), "non-Pi must not persist provider");
    assert!(saved.chat_effort.is_none());

    let claude_record: PersistedChatSession = serde_json::from_value(json!({
        "id": "claude-stale",
        "agent": "claude",
        "cwd": "C:/work",
        "chatModel": "",
        "chatProvider": "anthropic",
        "chatEffort": "xhigh",
        "chatPermission": "default"
    }))
    .unwrap();
    let mut claude = ChatSessionState::new("claude-stale", AgentKind::Claude, "C:/work");
    claude.apply_persisted(&claude_record);
    assert!(claude.model.is_none());
    assert!(claude.provider.is_none());
    assert_eq!(claude.effort.as_deref(), Some("xhigh"));
    assert_eq!(claude.permission, ChatPermission::AcceptEdits);
    let spec = claude.restart_spec("claude-stale", None);
    assert_eq!(spec.extra_args, vec!["--effort=xhigh".to_string()]);
    assert!(mt_core::chat_process::validate(&spec).is_ok());
    assert!(claude.to_persisted().chat_provider.is_none());
}

#[test]
fn restore_transcript_replays_rows_and_history() {
    let mut s = session(AgentKind::Claude);
    let transcript = [
        json!({"type":"user","uuid":"u1","timestamp":"2026-11-25T01:00:00.000Z","message":{"role":"user","content":"first question"}}),
        json!({"type":"assistant","timestamp":"2026-11-25T01:00:01.000Z","message":{"role":"assistant","content":[{"type":"text","text":"first answer"}]}}),
    ]
    .iter()
    .map(|v| v.to_string())
    .collect::<Vec<_>>()
    .join("\n");
    let count = s.restore_transcript(&transcript);
    assert_eq!(count, 2);
    assert_eq!(s.messages[0].text, "first question");
    assert_eq!(s.messages[1].text, "first answer");
    assert_eq!(s.history.items(), &["first question".to_string()]);
    let mut pi = session(AgentKind::Pi);
    let count = pi.restore_pi_messages(&[json!({"role": "user", "content": "hello"})]);
    assert_eq!(count, 1);
    assert_eq!(pi.messages[0].text, "hello");
    assert_eq!(pi.history.items(), &["hello".to_string()]);
}

#[test]
fn restore_conversation_history_reads_on_disk_transcript() {
    let home = temp_dir("bot-home");
    let cwd_dir = temp_dir("bot-cwd");
    let home_text = home.to_string_lossy().to_string();
    let cwd = cwd_dir.to_string_lossy().to_string();
    let id = "22222222-2222-4222-8222-222222222222";
    let path = mt_core::agent_session::transcript_path_for(&home_text, &cwd, id).unwrap();
    std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
    let lines = [
        json!({"type":"user","uuid":"u1","sessionId":id,"message":{"role":"user","content":"restored prompt"}}),
        json!({"type":"assistant","uuid":"a1","sessionId":id,"message":{"role":"assistant","content":[{"type":"text","text":"restored reply"}]}}),
    ];
    let body = lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n");
    std::fs::write(&path, format!("{body}\n")).unwrap();
    let mut s = ChatSessionState::new("bot-thread", AgentKind::Claude, cwd.clone());
    s.conversation_id = Some(id.to_string());
    let count = s.restore_conversation_history(id, &home_text);
    assert_eq!(count, 2);
    assert_eq!(s.messages[0].text, "restored prompt");
    assert_eq!(s.messages[1].text, "restored reply");
    let mut fresh = ChatSessionState::new("fresh", AgentKind::Claude, cwd);
    assert_eq!(
        fresh.restore_conversation_history(
            "33333333-3333-4333-8333-333333333333",
            &home_text
        ),
        0
    );
    std::fs::remove_dir_all(home).ok();
    std::fs::remove_dir_all(cwd_dir).ok();
}

#[test]
fn fork_spec_helpers_produce_resume_launches() {
    let s = {
        let mut s = session(AgentKind::Claude);
        s.model = Some("sonnet".into());
        s.permission = ChatPermission::AcceptEdits;
        s.conversation_id = Some("11111111-1111-4111-8111-111111111111".into());
        s
    };
    let spec = s.restart_spec("tab1", None);
    assert_eq!(spec.agent.as_deref(), Some("claude"));
    assert_eq!(spec.session_id.as_deref(), Some("11111111-1111-4111-8111-111111111111"));
    assert_eq!(spec.fresh, Some(false));
    assert_eq!(spec.model.as_deref(), Some("sonnet"));
    assert_eq!(spec.permission.as_deref(), Some("acceptEdits"));

    let target = ForkTarget::claude("22222222-2222-4222-8222-222222222222", "question");
    let spec = fork_target_spec(&target, "tab2", "C:/work", Some("plan"), Some("opus"), None, &[]);
    assert_eq!(spec.tab_id, "tab2");
    assert_eq!(spec.session_id.as_deref(), Some("22222222-2222-4222-8222-222222222222"));
    assert_eq!(spec.fresh, Some(false));
    assert_eq!(spec.permission.as_deref(), Some("plan"));
    assert_eq!(spec.model.as_deref(), Some("opus"));

    let pi_two = ForkTarget::pi_two_hop("copy", "source", "entry", "q");
    let spec = fork_target_spec(&pi_two, "tab3", "C:/w", None, None, Some("ignored"), &[]);
    assert_eq!(spec.fork_from.as_deref(), Some("source"));
    assert!(spec.permission.is_none());
    assert!(spec.provider.is_none());
}

#[test]
fn fork_point_resolution_prefers_entry_id_and_falls_back_to_alignment() {
    let messages = vec![
        ForkMessage { entry_id: "e1".into(), text: "one".into() },
        ForkMessage { entry_id: "e2".into(), text: "two".into() },
    ];
    let rows = vec![
        (Some("e2".into()), Some("two".into())),
        (None, Some("one".into())),
        (Some("missing".into()), Some("two".into())),
    ];
    assert_eq!(resolve_fork_point(&messages, &rows, 0).unwrap().entry_id, "e2");
    let rows2 = vec![
        (None, Some("one".into())),
        (None, Some("two".into())),
    ];
    assert_eq!(resolve_fork_point(&messages, &rows2, 0).unwrap().entry_id, "e1");
    assert_eq!(resolve_fork_point(&messages, &rows2, 1).unwrap().entry_id, "e2");
    assert!(resolve_fork_point(&messages, &rows2, 2).is_none());
}

#[test]
fn codex_handshake_responses_fill_models_skills_and_mcp() {
    let mut s = session(AgentKind::Codex);
    let effects = s.codex_handshake_requests();
    assert_eq!(effects.len(), 3);
    let lines = send_line_text(&effects);
    let model_id = serde_json::from_str::<Value>(&lines[0]).unwrap()["id"].as_u64().unwrap();
    s.apply_codex_response(&json!({
        "jsonrpc": "2.0", "id": model_id,
        "result": {"data": [
            {"id": "gpt-5", "model": "gpt-5", "displayName": "GPT-5",
             "supportedReasoningEfforts": [{"reasoningEffort": "low"}, {"reasoningEffort": "high"}]}
        ]}
    }));
    assert_eq!(s.models.len(), 1);
    assert_eq!(s.models[0].id, "gpt-5");
    assert_eq!(s.effort_levels, vec!["low", "high"]);

    let skills_id = serde_json::from_str::<Value>(&lines[1]).unwrap()["id"].as_u64().unwrap();
    s.apply_codex_response(&json!({
        "jsonrpc": "2.0", "id": skills_id,
        "result": {"data": [{"skills": [
            {"name": "deploy", "description": "Deploy app", "enabled": true}
        ]}]}
    }));
    assert_eq!(s.capabilities.skills[0].name, "deploy");
    assert!(s.reported_commands.iter().any(|c| c.name == "deploy" && c.source == "skill"));

    let mcp_id = serde_json::from_str::<Value>(&lines[2]).unwrap()["id"].as_u64().unwrap();
    s.apply_codex_response(&json!({
        "jsonrpc": "2.0", "id": mcp_id,
        "result": {"data": [{"name": "docs", "runtimeStatus": "ready", "tools": {"a": {}}}]}
    }));
    assert_eq!(s.capabilities.mcp_servers.len(), 1);
    assert_eq!(s.capabilities.mcp_servers[0].tool_count, Some(1));
    s.apply_codex_mcp_status(&json!({
        "server": {"name": "docs", "runtimeStatus": "failed", "error": "down"}
    }));
    assert_eq!(s.capabilities.mcp_servers[0].status, ChatMcpServerStatus::Failed);
    assert_eq!(s.capabilities.mcp_servers[0].error.as_deref(), Some("down"));
}

#[test]
fn codex_startup_handshake_opens_thread_and_tracks_id() {
    let mut s = ChatSessionState::new("tab", AgentKind::Codex, "C:/work");
    s.set_started();
    let info = mt_core::chat_process::ChatProcessInfo {
        tab_id: "tab".into(),
        reused: false,
        pid: 42,
        developer_instructions: Some("be careful".into()),
        thread_id: None,
    };
    let effects = s.startup_handshake_requests(&info);
    let lines = send_line_text(&effects);
    let parsed: Vec<Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0]["method"], "initialize");
    let init_id = parsed[0]["id"].as_u64().unwrap();
    let after_init = s.apply_codex_response(&json!({
        "jsonrpc": "2.0",
        "id": init_id,
        "result": {}
    }));
    let after_lines = send_line_text(&after_init);
    let after_parsed: Vec<Value> = after_lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(after_parsed[0]["method"], "initialized");
    assert_eq!(after_parsed[1]["method"], "thread/start");
    assert_eq!(after_parsed[1]["params"]["developerInstructions"], "be careful");
    let thread_id = after_parsed[1]["id"].as_u64().unwrap();
    s.apply_codex_response(&json!({
        "jsonrpc": "2.0",
        "id": thread_id,
        "result": {
            "model": null,
            "reasoningEffort": null,
            "thread": {
                "id": "th-new",
                "model": "gpt-5",
                "reasoningEffort": "high"
            }
        }
    }));
    assert_eq!(s.codex_thread_id.as_deref(), Some("th-new"));
    assert_eq!(s.conversation_id.as_deref(), Some("th-new"));
    assert_eq!(s.model.as_deref(), Some("gpt-5"));
    assert_eq!(s.effort.as_deref(), Some("high"));
}

#[test]
fn codex_resume_failure_falls_back_to_thread_start() {
    let mut s = ChatSessionState::new("tab", AgentKind::Codex, "C:/work");
    s.set_started();
    s.conversation_id = Some("11111111-1111-4111-8111-111111111111".into());
    let info = mt_core::chat_process::ChatProcessInfo {
        tab_id: "tab".into(),
        reused: false,
        pid: 7,
        developer_instructions: None,
        thread_id: None,
    };
    let effects = s.startup_handshake_requests(&info);
    let lines = send_line_text(&effects);
    let init: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(init["method"], "initialize");
    let after_init = s.apply_codex_response(&json!({
        "jsonrpc": "2.0",
        "id": init["id"].as_u64().unwrap(),
        "result": {}
    }));
    let after_lines = send_line_text(&after_init);
    let resume: Value = serde_json::from_str(&after_lines[1]).unwrap();
    assert_eq!(resume["method"], "thread/resume");
    let id = resume["id"].as_u64().unwrap();
    let fallback = s.apply_codex_response(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"message": "thread not found"}
    }));
    let fallback_lines = send_line_text(&fallback);
    let started: Value = serde_json::from_str(&fallback_lines[0]).unwrap();
    assert_eq!(started["method"], "thread/start");
    assert!(s
        .messages
        .iter()
        .any(|m| m.text.contains("Could not resume that Codex thread")));
    let new_id = started["id"].as_u64().unwrap();
    s.apply_codex_response(&json!({
        "jsonrpc": "2.0",
        "id": new_id,
        "result": {"thread": {"id": "th-fallback"}}
    }));
    assert_eq!(s.codex_thread_id.as_deref(), Some("th-fallback"));
    assert_eq!(s.conversation_id.as_deref(), Some("th-fallback"));
}

#[test]
fn reused_codex_process_does_not_resend_startup_handshake() {
    let mut s = ChatSessionState::new("tab", AgentKind::Codex, "C:/work");
    s.set_started();
    s.conversation_id = Some("11111111-1111-4111-8111-111111111111".into());
    let info = mt_core::chat_process::ChatProcessInfo {
        tab_id: "tab".into(),
        reused: true,
        pid: 9,
        developer_instructions: Some("guide".into()),
        thread_id: None,
    };
    let effects = s.startup_handshake_requests(&info);
    let lines = send_line_text(&effects);
    assert!(!lines
        .iter()
        .any(|line| line.contains("\"initialize\"")
            || line.contains("\"thread/start\"")
            || line.contains("\"thread/resume\"")));
    assert!(lines.iter().any(|line| line.contains("model/list")));
}

#[test]
fn codex_thread_started_notification_tracks_thread_id() {
    let mut s = ChatSessionState::new("tab", AgentKind::Codex, "C:/work");
    s.set_started();
    s.apply_record(&json!({
        "jsonrpc": "2.0",
        "method": "thread/started",
        "params": {"thread": {"id": "th-live"}}
    }));
    assert_eq!(s.codex_thread_id.as_deref(), Some("th-live"));
    assert_eq!(s.conversation_id.as_deref(), Some("th-live"));
}

#[test]
fn claude_effort_and_model_failure_revert() {
    let mut s = session(AgentKind::Claude);
    s.model = Some("sonnet".into());
    let effects = s.change_model(None, "opus");
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    let id = line["request_id"].as_str().unwrap();
    s.apply_control_response(&json!({
        "type": "control_response",
        "response": {"subtype": "error", "request_id": id, "error": "denied"}
    }));
    assert_eq!(s.model.as_deref(), Some("sonnet"));
    assert!(s.messages.last().unwrap().text.contains("Switching model failed: denied"));

    let effects = s.change_permission(ChatPermission::Plan);
    assert_eq!(s.permission, ChatPermission::Plan);
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    let id = line["request_id"].as_str().unwrap();
    s.apply_control_response(&json!({
        "type": "control_response",
        "response": {"subtype": "error", "request_id": id, "error": "busy"}
    }));
    assert_eq!(s.permission, ChatPermission::AcceptEdits);
}

#[test]
fn capability_summary_and_models_bootstrap() {
    let mut s = session(AgentKind::Claude);
    s.load_claude_follower_models();
    assert!(s.models.iter().any(|m| m.id == "sonnet" && m.name == "Sonnet"));
    assert!(!s.effort_levels.is_empty());
    assert_eq!(s.current_effort(), "medium");
    s.change_effort("high");
    assert_eq!(s.current_effort(), "high");
    s.change_permission(ChatPermission::BypassPermissions);
    assert_eq!(s.permission, ChatPermission::BypassPermissions);
    assert!(s.permission_options().contains(&ChatPermission::Plan));
    let pi = session(AgentKind::Pi);
    assert!(pi.permission_options().is_empty());
}

#[test]
fn codex_rewind_sends_revert_and_rollback_fallback() {
    let mut s = session(AgentKind::Codex);
    s.codex_thread_id = Some("t1".into());
    let effects = s.rewind_codex("turn-3", 2, "redo this");
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["method"], "thread/revert");
    let id = line["id"].as_u64().unwrap();
    let effects = s.apply_codex_response(&json!({
        "jsonrpc": "2.0", "id": id,
        "error": {"code": -32601, "message": "method not found"}
    }));
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["method"], "thread/rollback");
    assert_eq!(line["params"]["numTurns"], 2);
    let id = line["id"].as_u64().unwrap();
    s.apply_codex_response(&json!({"jsonrpc": "2.0", "id": id, "result": {}}));
    assert!(s.messages.last().unwrap().text.contains("Rewound to before this message"));
    assert_eq!(s.take_pending_composer().as_deref(), Some("redo this"));
}

#[test]
fn pi_rewind_handles_empty_fork_switch_and_fallback() {
    let mut s = session(AgentKind::Pi);
    s.conversation_id = Some("11111111-1111-4111-8111-111111111111".into());
    // No session file on disk → RPC fork fallback.
    let effects = s.rewind_pi("entry-1", "redo");
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    assert_eq!(line["type"], "fork");
    assert_eq!(line["entryId"], "entry-1");
    assert!(!send_line_text(&effects).is_empty());
}

#[test]
fn delivery_ledger_records_send_and_settles_on_evidence() {
    let mut s = session(AgentKind::Pi);
    let effects = s.send("hello world");
    assert!(!effects.is_empty());
    let open = s.delivery_status().open;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].state, mt_gpui_chat::model::delivery::AttemptState::Pending);
    assert_eq!(open[0].text, "hello world");
    // Pi's prompt answer with disposition started settles the record.
    s.apply_record(&json!({"type":"response","command":"prompt","success":true,"data":{"disposition":"started"}}));
    assert!(s.delivery_status().open.is_empty());
}

#[test]
fn delivery_ledger_marks_refusal_and_signin_notice_for_pi_prompt_failure() {
    let mut s = session(AgentKind::Pi);
    s.send("will be refused");
    s.apply_record(&json!({
        "type": "response", "command": "prompt", "success": false,
        "error": "No API key found for openai"
    }));
    let open = s.delivery_status().open;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].state, mt_gpui_chat::model::delivery::AttemptState::Failed);
    assert!(s.signin_notice.as_deref().unwrap().contains("credentials"));
    assert!(!s.busy);
    assert!(s.messages.iter().all(|m| m.role != mt_gpui_chat::view::state::Role::User));
    assert!(s.hint_bar.as_ref().unwrap().text.contains("Not sent to the agent"));
}

#[test]
fn delivery_queue_mirrors_and_exit_holds_queued_rows() {
    let mut s = session(AgentKind::Pi);
    s.apply_record(&json!({"type":"agent_start"}));
    s.send("one");
    s.send("two");
    assert_eq!(s.queue.len(), 2);
    let mirror = mt_gpui_chat::model::delivery::mirror_texts(s.delivery.ledger());
    assert_eq!(mirror, vec!["one".to_string(), "two".to_string()]);
    s.on_exit(Some(1));
    assert!(s.queue.is_empty());
    let status = s.delivery_status();
    assert_eq!(status.held.len(), 2);
    assert_eq!(status.held[0].text, "one");
    assert_eq!(status.pause.unwrap().reason, mt_gpui_chat::model::delivery::QueuePauseReason::Failed);
    assert!(mt_gpui_chat::model::delivery::mirror_texts(s.delivery.ledger()).is_empty());
    assert_eq!(s.exited, Some(Some(1)));
    assert!(s.messages.iter().any(|m| m.text.contains("exited (code 1)")));
    assert!(!s.messages.iter().any(|m| m.text.contains("transcript still readable")));
}

#[test]
fn delivery_exit_marks_unanswered_send_unconfirmed() {
    let mut s = session(AgentKind::Pi);
    s.send("pending message");
    s.on_exit(Some(0));
    let open = s.delivery_status().open;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].state, mt_gpui_chat::model::delivery::AttemptState::Unconfirmed);
    assert!(open[0].note.contains("restarted before this message was confirmed"));
}

#[test]
fn delivery_restore_reconciles_proven_and_mirrored_rows() {
    let raw = json!({
        "agent": "claude", "conversationId": "conv",
        "sends": [
            {"id": "proven", "text": "a", "state": "pending", "at": 1},
            {"id": "lost", "text": "b", "state": "pending", "at": 2},
            {"id": "failed", "text": "c", "state": "failed", "at": 3}
        ],
        "held": [{"id": "h", "text": "old held", "at": 4}],
        "mirror": ["from queue"],
        "pause": null
    });
    let mut s = session(AgentKind::Claude);
    s.conversation_id = Some("conv".into());
    let mut proven = std::collections::HashSet::new();
    proven.insert("proven".to_string());
    let report = s.restore_delivery(Some(&raw), false, &proven);
    assert_eq!(report.settled.len(), 1);
    assert_eq!(report.unconfirmed.len(), 1);
    let status = s.delivery_status();
    assert_eq!(status.open.len(), 1);
    assert_eq!(status.open[0].state, mt_gpui_chat::model::delivery::AttemptState::Unconfirmed);
    assert_eq!(status.held.len(), 2);
    assert_eq!(status.pause.unwrap().reason, mt_gpui_chat::model::delivery::QueuePauseReason::Restarted);
}

#[test]
fn at_rest_answer_merges_commands_into_pi_menu_and_refusal_sets_notice() {
    let mut s = ChatSessionState::new("tab", AgentKind::Pi, "C:/work");
    let catalog = mt_gpui_chat::model::at_rest::AtRestCatalog::new();
    let answer = catalog.accept::<String>(Ok(vec![
        json!({"name": "skill-one", "description": "First skill", "source": "skill"}),
        json!({"name": "review", "description": "Local report", "source": "extension"}),
    ]));
    s.apply_at_rest_answer(answer);
    assert_eq!(s.at_rest_commands.len(), 2);
    assert!(s.at_rest_notice.is_empty());
    let names: Vec<String> = s.available_commands(true).into_iter().map(|c| c.name).collect();
    assert!(names.contains(&"skill-one".to_string()));
    assert!(names.contains(&"compact".to_string()));
    let refused = catalog.accept::<String>(Err("probe failed: No API key found for x".into()));
    s.apply_at_rest_answer(refused);
    assert_eq!(s.at_rest_notice, "pi has no API key for the selected model.");
}

#[test]
fn context_meter_estimate_and_measured_report() {
    let mut s = session(AgentKind::Pi);
    s.set_models(vec![ModelChoice {
        provider: "p".into(), id: "m".into(), name: "M".into(),
        context_window: Some(1000), effort_levels: None,
    }]);
    s.model = Some("m".into());
    s.add_system("x".repeat(400));
    let (usage, measured) = s.context_meter();
    assert!(!measured);
    assert_eq!(usage.tokens, 100);
    assert_eq!(usage.window, 1000);
    assert_eq!(usage.percent, 10);
    assert_eq!(s.context_meter_label(), "~100 / 1k (10%)");
    s.observe_usage(&json!({"input": 100, "output": 50, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 150}));
    let (usage, measured) = s.context_meter();
    assert!(measured);
    assert_eq!(usage.tokens, 150);
    assert_eq!(s.context_meter_label(), "150 / 1k (15%)");
}

#[test]
fn context_report_builds_lines_from_transcript_and_sections() {
    let mut s = session(AgentKind::Pi);
    s.messages.push(ChatMessage::new(Role::User, "question text").with_status(MessageStatus::Complete));
    s.messages.push(ChatMessage::new(Role::Tool, "Tool: bash → output"));
    s.context_sections.push(("preamble".into(), "x".repeat(40)));
    s.context_tools.push(json!({"name": "bash", "description": "Run", "parameters": {"type": "object"}}));
    let lines = s.build_context_report();
    assert!(lines[0].starts_with("Context "));
    assert!(lines.iter().any(|l| l.starts_with("System prompt  ")));
    assert!(lines.iter().any(|l| l == "  ↳ Preamble  10"));
    assert!(lines.iter().any(|l| l.starts_with("Question  ")));
    assert!(lines.iter().any(|l| l.contains("Tool definitions")));
    assert_eq!(s.context_report_lines(), lines.as_slice());
}

#[test]
fn resources_and_updates_apply_and_expose_groups_and_cards() {
    let mut s = session(AgentKind::Pi);
    s.apply_resources(&json!({
        "cwd": "/work", "home": "/home/me",
        "context": ["/work/AGENTS.md"],
        "skills": ["zeta", "alpha"],
        "prompts": ["review"],
        "extensions": [{"path": "/home/me/.pi/ext/a.ts", "source": "local"}],
        "mcpServers": [{"name": "docs"}]
    }));
    let groups = s.resource_groups();
    let titles: Vec<&str> = groups.iter().map(|g| g.title.as_str()).collect();
    assert_eq!(titles, vec!["Context", "Skills", "Prompts", "Extensions", "MCP"]);
    assert_eq!(groups[1].names, vec!["alpha".to_string(), "zeta".to_string()]);
    s.set_resources_error("probe failed");
    assert!(s.resources.is_none());
    assert_eq!(s.resources_note, "probe failed");
    s.apply_updates(&json!({"version": "1", "latest": "2", "packages": [{"name": "pkg"}]}));
    let cards = s.update_cards();
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[0].command, "pi update");
    assert_eq!(cards[1].items, vec!["pkg".to_string()]);
    s.set_updates_error("network down");
    assert!(s.updates.is_none());
    assert!(s.update_cards().is_empty());
}

#[test]
fn continuation_source_carries_visible_prompt_and_assistant_reply() {
    let mut s = session(AgentKind::Claude);
    s.cwd = "C:/work".into();
    s.messages.push(ChatMessage::new(Role::User, "why does it fail?").with_status(MessageStatus::Complete));
    s.messages.push(ChatMessage::new(Role::Assistant, "Check the linker flags").with_status(MessageStatus::Complete));
    let source = s.continuation_source(Some("Project".into()), "C:/home", "scrollback".into());
    assert_eq!(source.source_agent.as_deref(), Some("Claude"));
    assert_eq!(source.source_title.as_deref(), Some("New chat"));
    assert_eq!(source.source_project.as_deref(), Some("Project"));
    assert_eq!(source.source_working_directory.as_deref(), Some("C:/work"));
    assert_eq!(source.last_prompt.as_deref(), Some("why does it fail?"));
    assert_eq!(source.last_assistant_message.as_deref(), Some("Check the linker flags"));
    let prompt = mt_gpui_chat::model::continuation::build_continuation_prompt(
        &source,
        mt_gpui_chat::model::continuation::ContinuationMode::Focused,
    )
    .unwrap();
    assert!(prompt.contains("why does it fail?"));
    assert!(prompt.contains("scrollback"));
}

#[test]
fn open_failure_classifies_credential_refusal_and_prompt_failure_notice() {
    let mut s = ChatSessionState::new("tab", AgentKind::Pi, "C:/work");
    s.on_open_error("probe failed: No models available.");
    assert_eq!(s.signin_notice.as_deref(), Some("pi has no model it can sign in to."));
    let fact = s.note_pi_prompt_failure("OAuth refresh failed for x: invalid_grant");
    assert!(fact.sign_in_required);
    assert_eq!(s.signin_notice.as_deref(), Some("Not sent to the agent: pi has no working credentials for this model."));
    let other = s.note_pi_prompt_failure("context exceeded");
    assert_eq!(other.kind, mt_gpui_chat::model::signin::PromptFailureKind::ProviderRejected);
}

#[test]
fn persisted_thinking_and_delivery_ledger_round_trip() {
    let mut s = session(AgentKind::Pi);
    s.model = Some("m".into());
    s.effort = Some("high".into());
    s.thinking_level = Some("max".into());
    s.title = "Saved".into();
    s.title_auto = Some(false);
    s.side = true;
    s.side_ordinal = 2;
    s.conversation_id = Some("conv-1".into());
    s.record_outbound("pending text");
    let record = s.to_persisted();
    assert_eq!(record.chat_thinking.as_deref(), Some("max"));
    assert!(record.chat_delivery_ledger.is_some());
    let mut restored = ChatSessionState::new("tab", AgentKind::Pi, "C:/work");
    restored.apply_persisted(&record);
    assert_eq!(restored.thinking_level.as_deref(), Some("max"));
    assert_eq!(restored.conversation_id.as_deref(), Some("conv-1"));
    assert!(restored.side);
    assert_eq!(restored.side_ordinal, 2);
    assert_eq!(restored.title_auto, Some(false));
    assert_eq!(restored.delivery_status().open.len(), 1);
}

#[test]
fn boot_fork_two_hop_yields_fork_command_on_boot() {
    let mut s = ChatSessionState::new("tab", AgentKind::Pi, "C:/work");
    let target = ForkTarget::pi_two_hop("copy-id", "source-id", "entry-1", "hello");
    s.set_boot_fork_target(&target);
    assert!(s.boot_fork.is_some());
    let effect = s.take_boot_fork_command().unwrap();
    let lines = send_line_text(&[effect]);
    let line: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(line["type"], "fork");
    assert_eq!(line["entryId"], "entry-1");
    assert!(s.take_boot_fork_command().is_none());
    // A non-two-hop target sets nothing.
    let one_hop = ForkTarget::pi_branched("copy", "q", false);
    s.set_boot_fork_target(&one_hop);
    assert!(s.boot_fork.is_none());
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("mt-chat-parity-{tag}-{}-{}", std::process::id(), now_ms_u64()));
    std::fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn temp_dir_delivery_ledger_file_round_trips_and_deletes() {
    let dir = temp_dir("ledger");
    let path = dir.join("tab.json");
    let mut store = mt_gpui_chat::model::delivery::DeliveryStore::new("tab", "claude", Some("c"));
    store.record("id-1", "hello", 5);
    mt_core::chat_delivery::write_to(&path, &store.encoded_payload().unwrap()).unwrap();
    let raw = mt_core::chat_delivery::read_from(&path).unwrap();
    let parsed = mt_gpui_chat::model::delivery::parse_ledger(Some(&raw), "claude", Some("c"));
    let open = mt_gpui_chat::model::delivery::attempts(&parsed);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].text, "hello");
    mt_core::chat_delivery::write_to(&path, &Value::Null).unwrap();
    assert!(!path.exists());
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn temp_home_fixture_transcript_restore_and_entry_uuid() {
    let home = temp_dir("home");
    let cwd_dir = temp_dir("cwd");
    let home_text = home.to_string_lossy().to_string();
    let cwd = cwd_dir.to_string_lossy().to_string();
    let old_id = "11111111-1111-4111-8111-111111111111".to_string();
    let path = mt_core::agent_session::transcript_path_for(&home_text, &cwd, &old_id).unwrap();
    let path = std::path::PathBuf::from(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let lines = [
        json!({"type":"user","uuid":"u1","sessionId":old_id,"message":{"role":"user","content":"first"}}),
        json!({"type":"assistant","uuid":"a1","sessionId":old_id,"message":{"role":"assistant","content":[{"type":"text","text":"one"}]}}),
        json!({"type":"user","uuid":"u2","sessionId":old_id,"message":{"role":"user","content":[{"type":"text","text":"second"}]}}),
    ];
    let body = lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n");
    std::fs::write(&path, format!("{body}\n")).unwrap();
    let entry = mt_core::chat::claude_entry_uuid(&home_text, &cwd, &old_id, "u2", &[], 0).unwrap();
    assert_eq!(entry, "u2");
    let mut s = session(AgentKind::Claude);
    s.conversation_id = Some(old_id.clone());
    s.cwd = cwd.clone();
    let source = s.continuation_source(None, &home_text, String::new());
    assert!(source.transcript_path.is_some());
    let transcript = std::fs::read_to_string(&path).unwrap();
    let count = s.restore_transcript(&transcript);
    assert!(count >= 2);
    s.restore_transcript(&transcript);
    let proven = mt_gpui_chat::model::delivery::claude_transcript_ids(&transcript);
    assert!(proven.contains("u1") && proven.contains("u2"));
    std::fs::remove_dir_all(home).ok();
    std::fs::remove_dir_all(cwd_dir).ok();
}

#[test]
fn codex_turn_map_tracks_turn_started_and_falls_back_to_position() {
    let mut s = session(AgentKind::Codex);
    s.apply_record(&json!({"method":"turn/started","params":{"turn":{"id":"turn-1"}}}));
    assert_eq!(s.codex_turns, vec!["turn-1".to_string()]);
    assert_eq!(s.codex_turn_id_for(Some("turn-1"), None).as_deref(), Some("turn-1"));
    assert_eq!(s.codex_turn_id_for(Some("row-x"), Some(0)).as_deref(), Some("turn-1"));
    assert_eq!(s.codex_turn_id_for(Some(""), Some(1)), None);
    assert_eq!(s.codex_turn_id_for(None, None), None);
    // Duplicate turn/started does not duplicate the map, and queued prompts
    // map by index.
    s.apply_record(&json!({"method":"turn/completed","params":{"turn":{"status":"completed"}}}));
    s.send("next");
    s.apply_record(&json!({"method":"turn/started","params":{"turnId":"turn-2"}}));
    assert_eq!(s.codex_turns, vec!["turn-1".to_string(), "turn-2".to_string()]);
    assert_eq!(s.codex_turn_id_for(None, Some(1)).as_deref(), Some("turn-2"));
    assert_eq!(s.codex_turn_id_for(Some("turn-2"), None).as_deref(), Some("turn-2"));
}

#[test]
fn claude_rewind_probe_flags_distinguish_probe_from_actual_failure() {
    let mut s = session(AgentKind::Claude);
    let effects = s.claude_rewind_files_request("uuid-1", true);
    assert_eq!(send_line_text(&effects).len(), 1);
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    let probe_id = line["request_id"].as_str().unwrap().to_string();
    s.apply_control_response(&json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": probe_id,
            "response": {"canRewind": true, "filesChanged": ["a.txt"]}
        }
    }));
    assert!(s.last_rewind_files_probe);
    assert!(!s.last_rewind_files_failed);
    let result = s.last_rewind_files.take().unwrap();
    assert!(result.can_rewind);
    assert_eq!(result.files_changed, 1);

    let effects = s.claude_rewind_files_request("uuid-1", false);
    let line: Value = serde_json::from_str(&send_line_text(&effects)[0]).unwrap();
    let revert_id = line["request_id"].as_str().unwrap().to_string();
    s.apply_control_response(&json!({
        "type": "control_response",
        "response": {
            "subtype": "error",
            "request_id": revert_id,
            "error": "boom"
        }
    }));
    assert!(!s.last_rewind_files_probe);
    assert!(s.last_rewind_files_failed);
    let result = s.last_rewind_files.take().unwrap();
    assert!(!result.can_rewind);
    assert_eq!(result.error.as_deref(), Some("boom"));
}

#[test]
fn following_terminal_uses_agent_specific_follow_state() {
    let mut s = session(AgentKind::Pi);
    assert!(!s.following_terminal());
    s.follow.follow("pi-1");
    assert!(s.following_terminal());
    s.transcript_follow.follow("claude-1");
    assert!(s.following_terminal(), "Pi stays on the journal follower");
    s.follow.close();
    assert!(!s.following_terminal(), "Pi ignores transcript state");
    s.agent = AgentKind::Claude;
    assert!(s.following_terminal());
    s.transcript_follow.close();
    assert!(!s.following_terminal());
    s.transcript_follow.follow("codex-1");
    s.agent = AgentKind::Codex;
    assert!(s.following_terminal());
}

#[test]
fn apply_loaded_history_preserves_system_notices_and_never_overwrites_live_turns() {
    let mut s = session(AgentKind::Pi);
    s.add_system("Connected to Pi (pid 42)");
    let rows = vec![
        mt_gpui_chat::view::ChatMessage::new(
            mt_gpui_chat::view::state::Role::User,
            "earlier prompt",
        ),
        mt_gpui_chat::view::ChatMessage::new(
            mt_gpui_chat::view::state::Role::Assistant,
            "earlier answer",
        ),
    ];
    assert_eq!(s.apply_loaded_history(rows), 2);
    assert_eq!(s.messages.len(), 3);
    assert_eq!(s.messages[0].text, "earlier prompt");
    assert_eq!(s.messages[1].text, "earlier answer");
    assert_eq!(s.messages[2].text, "Connected to Pi (pid 42)");

    // Once live user/assistant turns exist, a late stale load must not overwrite them.
    let stale = vec![mt_gpui_chat::view::ChatMessage::new(
        mt_gpui_chat::view::state::Role::User,
        "stale",
    )];
    assert_eq!(s.apply_loaded_history(stale), 0);
    assert_eq!(s.messages[0].text, "earlier prompt");
}

#[test]
fn claude_1m_models_use_one_million_window_on_live_usage_and_result() {
    for (selected, backend_model) in [
        ("deepseek-flash[1m]", "deepseek-flash"),
        ("claude-sonnet-4-5[1m]", "claude-sonnet-4-5"),
        ("claude-sonnet-4-5[1M]", "claude-sonnet-4-5"),
    ] {
        let mut s = session(AgentKind::Claude);
        s.model = Some(selected.into());
        s.provider = Some("claude".into());
        s.apply_record(&json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "model": backend_model,
                "content": [{"type": "text", "text": "done"}],
                "usage": {
                    "input_tokens": 58_300,
                    "output_tokens": 0,
                    "cache_read_input_tokens": 0,
                    "cache_creation_input_tokens": 0
                }
            }
        }));
        let (meter, measured) = s.context_meter();
        assert!(measured, "model={selected}");
        assert_eq!(meter.window, 1_000_000, "model={selected}");
        assert_eq!(s.context_meter_label(), "58.3k / 1M (6%)", "model={selected}");
    }

    // Explicit `modelUsage.<model>.contextWindow` on Claude `result` overrides suffix heuristics.
    let mut explicit = session(AgentKind::Claude);
    explicit.model = Some("deepseek-flash[1m]".into());
    explicit.apply_record(&json!({
        "type": "result",
        "subtype": "success",
        "usage": {
            "input_tokens": 50_000,
            "output_tokens": 0
        },
        "modelUsage": {
            "deepseek-flash[1m]": {
                "contextWindow": 500_000
            }
        }
    }));
    let (meter, measured) = explicit.context_meter();
    assert!(measured);
    assert_eq!(meter.window, 500_000);
    assert_eq!(explicit.context_meter_label(), "50k / 500k (10%)");
}

#[test]
fn pi_worker_attach_prepopulates_cached_model_catalog_before_first_rpc() {
    let pi_catalog = vec![ModelChoice {
        provider: "codemaker".into(),
        id: "gemini-4-neon".into(),
        name: "Gemini 4 Neon".into(),
        context_window: Some(1_000_000),
        effort_levels: None,
    }];

    // Main Pi session already holds the loaded catalog.
    let mut main = session(AgentKind::Pi);
    main.model = Some("gemini-4-neon".into());
    main.provider = Some("codemaker".into());
    main.set_models(pi_catalog.clone());

    // Newly attached running Pi worker has not received get_available_models or get_session_stats yet.
    let mut worker_from_peer = session(AgentKind::Pi);
    worker_from_peer.model = Some("gemini-4-neon".into());
    worker_from_peer.provider = Some("codemaker".into());
    worker_from_peer.add_system("x".repeat(52_800)); // ~13.2k tokens estimate
    assert!(crate::chat::workspace_actions::seed_models_from_peer_or_cache(
        &mut worker_from_peer,
        &[&main],
        None,
    ));
    assert_eq!(
        worker_from_peer.model_display_name().as_deref(),
        Some("Gemini 4 Neon")
    );
    let (meter, measured) = worker_from_peer.context_meter();
    assert!(!measured);
    assert_eq!(meter.window, 1_000_000);
    assert_eq!(worker_from_peer.context_meter_label(), "~13.2k / 1M (1%)");

    // Even when no peer Pi slot is open, the cached catalog pre-populates immediately.
    let claude_peer = session(AgentKind::Claude);
    let mut worker_from_cache = session(AgentKind::Pi);
    worker_from_cache.model = Some("gemini-4-neon".into());
    worker_from_cache.provider = Some("codemaker".into());
    worker_from_cache.add_system("x".repeat(52_800));
    assert!(crate::chat::workspace_actions::seed_models_from_peer_or_cache(
        &mut worker_from_cache,
        &[&claude_peer],
        Some(&pi_catalog),
    ));
    assert_eq!(
        worker_from_cache.model_display_name().as_deref(),
        Some("Gemini 4 Neon")
    );
    assert_eq!(worker_from_cache.context_meter().0.window, 1_000_000);
}

#[test]
fn pi_get_session_stats_and_late_catalog_recalibrate_context_window() {
    let mut s = session(AgentKind::Pi);
    s.model = Some("gemini-4-neon".into());
    s.provider = Some("codemaker".into());

    // Early message usage arrived before catalog loaded -> fell back to 200k.
    s.observe_usage(&json!({
        "input": 50_000,
        "output": 0,
        "cacheRead": 0,
        "cacheWrite": 0,
        "totalTokens": 50_000
    }));
    assert_eq!(s.context_meter().0.window, 200_000);

    // Once the catalog arrives, estimated usage recalibrates to the model's 1M window.
    s.set_models(vec![ModelChoice {
        provider: "codemaker".into(),
        id: "gemini-4-neon".into(),
        name: "Gemini 4 Neon".into(),
        context_window: Some(1_000_000),
        effort_levels: None,
    }]);
    let (meter, measured) = s.context_meter();
    assert!(measured);
    assert_eq!(meter.window, 1_000_000);
    assert_eq!(s.context_meter_label(), "50k / 1M (5%)");

    // Authoritative `get_session_stats` contextUsage updates tokens, window, and percent directly.
    s.apply_record(&json!({
        "type": "response",
        "id": "stats-1",
        "command": "get_session_stats",
        "success": true,
        "data": {
            "tokens": { "input": 100_000, "output": 1_000, "cacheRead": 67_300, "cacheWrite": 0 },
            "contextUsage": { "tokens": 167_300, "contextWindow": 1_000_000, "percent": 17 }
        }
    }));
    assert_eq!(s.context_meter_label(), "167.3k / 1M (17%)");
}

#[test]
fn codex_token_usage_without_explicit_window_falls_back_through_unified_precedence() {
    let mut s = session(AgentKind::Codex);
    s.model = Some("gpt-5.4[1m]".into());
    s.apply_record(&json!({
        "method": "thread/tokenUsage/updated",
        "params": {
            "tokenUsage": {
                "last": {
                    "inputTokens": 100_000,
                    "outputTokens": 0,
                    "cachedInputTokens": 0,
                    "totalTokens": 100_000
                }
            }
        }
    }));
    assert_eq!(s.context_meter().0.window, 1_000_000);
    assert_eq!(s.context_meter_label(), "100k / 1M (10%)");
}

