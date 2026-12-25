use super::*;
use mt_gpui_chat::model::approval::{TuiPermissionMode, TuiPermissionOption};
use mt_gpui_chat::view::state::{ApprovalAction, ChatState};

fn pi_session() -> ChatSessionState {
    let mut s = ChatSessionState::new("gpui_1", AgentKind::Pi, "C:/work");
    s.set_started();
    s
}

fn pi_auth(exists: bool, readable: bool, providers: Vec<&str>) -> mt_core::pi_auth::PiAuth {
    mt_core::pi_auth::PiAuth {
        path: "auth.json".into(),
        agent_dir: ".".into(),
        exists,
        providers: providers.into_iter().map(str::to_string).collect(),
        readable,
        error: None,
    }
}

struct ViewMirror {
    state: ChatState,
    snapshot: ChatSnapshot,
}

impl ViewMirror {
    fn new(session: &ChatSessionState) -> Self {
        Self {
            state: ChatState::new(),
            snapshot: session.snapshot(),
        }
    }

    fn sync(&mut self, session: &ChatSessionState) -> ViewDiff {
        let next = session.snapshot();
        let diff = plan_view_diff(&self.snapshot, &next);
        apply_snapshot(&mut self.state, &next, &diff);
        self.snapshot = next;
        diff
    }
}

#[test]
fn agent_options_map_commands_labels_and_permissions() {
    assert_eq!(AgentKind::ALL.len(), 3);
    assert_eq!(AgentKind::Pi.command(), "pi");
    assert_eq!(AgentKind::Claude.label(), "Claude");
    assert_eq!(AgentKind::Codex.command(), "codex");
    assert_eq!(AgentKind::from_command(" Claude "), Some(AgentKind::Claude));
    assert_eq!(AgentKind::from_command("unknown"), None);
    assert_eq!(AgentKind::Pi.default_permission(), None);
    assert_eq!(
        AgentKind::Claude.default_permission(),
        Some("acceptEdits")
    );
    assert_eq!(AgentKind::Codex.default_permission(), Some("acceptEdits"));
    assert!(AgentKind::Claude.supports_live_mcp());
    assert!(!AgentKind::Codex.supports_live_mcp());
}

#[test]
fn pi_login_hint_never_proactively_warns_on_auth_json_state() {
    let missing = pi_auth(false, false, vec![]);
    assert_eq!(AgentKind::Pi.login_hint(Some(&missing)), None);
    let unreadable = pi_auth(true, false, vec![]);
    assert_eq!(AgentKind::Pi.login_hint(Some(&unreadable)), None);
    let empty = pi_auth(true, true, vec![]);
    assert_eq!(AgentKind::Pi.login_hint(Some(&empty)), None);
    let ok = pi_auth(true, true, vec!["anthropic"]);
    assert_eq!(AgentKind::Pi.login_hint(Some(&ok)), None);
    assert_eq!(AgentKind::Claude.login_hint(Some(&missing)), None);
}

#[test]
fn fresh_spec_matches_each_agent_validation_rules() {
    let pi = fresh_spec("t1", AgentKind::Pi, "C:/w", "sess1");
    assert_eq!(pi.agent.as_deref(), Some("pi"));
    assert_eq!(pi.permission, None);
    assert_eq!(pi.session_id.as_deref(), Some("sess1"));
    assert_eq!(pi.fresh, Some(true));
    let claude_id = mt_core::state::mint_uuid_v4();
    let claude = fresh_spec("t2", AgentKind::Claude, "C:/w", &claude_id);
    assert_eq!(claude.permission.as_deref(), Some("acceptEdits"));
    assert_eq!(claude.session_id.as_deref(), Some(claude_id.as_str()));
    assert!(mt_core::chat_process::validate(&pi).is_ok());
    assert!(mt_core::chat_process::validate(&claude).is_ok());
}

#[test]
fn side_tab_id_sanitizes_and_fits_visual_scope() {
    let id = side_tab_id("tab:weird/name with spaces", 2);
    assert!(id.ends_with("-side-2"));
    assert!(mt_core::chat_visuals::is_valid_scope(&id));
    let long = side_tab_id(&"a".repeat(300), 3);
    assert!(long.len() <= 128);
    assert!(long.ends_with("-side-3"));
    assert!(mt_core::chat_visuals::is_valid_scope(&long));
}

#[test]
fn side_spec_is_fresh_and_inherits_working_context() {
    let base_id = mt_core::state::mint_uuid_v4();
    let mut base = fresh_spec("t1", AgentKind::Claude, "C:/proj", &base_id);
    base.model = Some("opus".into());
    let side_id = mt_core::state::mint_uuid_v4();
    let side = side_spec(&base, 1, &side_id);
    assert_eq!(side.tab_id, "t1-side-1");
    assert_eq!(side.cwd, "C:/proj");
    assert_eq!(side.agent.as_deref(), Some("claude"));
    assert_eq!(side.model.as_deref(), Some("opus"));
    assert_eq!(side.session_id.as_deref(), Some(side_id.as_str()));
    assert_ne!(side.session_id, base.session_id);
    assert_eq!(side.permission.as_deref(), Some("acceptEdits"));
    assert!(mt_core::chat_process::validate(&side).is_ok());

    let pi_base = fresh_spec("t2", AgentKind::Pi, "C:/proj", "main");
    let pi_side = side_spec(&pi_base, 1, "side-pi");
    assert_eq!(pi_side.permission, None);
    assert_eq!(pi_side.session_id.as_deref(), Some("side-pi"));
    assert!(mt_core::chat_process::validate(&pi_side).is_ok());
}

#[test]
fn header_and_status_labels_format_states() {
    let mut s = pi_session();
    s.title = "Fix login".into();
    assert_eq!(s.header_line(), "Fix login · Pi · Idle");
    s.busy = true;
    assert_eq!(s.status_label(), "Working…");
    s.add_system("Allow Bash?");
    s.approval = Some(PendingApproval {
        kind: ApprovalKind::PiExtension {
            request_id: "r1".into(),
            method: "confirm".into(),
        },
        prompt: TuiPermissionPrompt {
            title: "Allow Bash?".into(),
            options: vec![
                TuiPermissionOption {
                    label: "Yes".into(),
                    index: 0,
                    digit: None,
                },
                TuiPermissionOption {
                    label: "No".into(),
                    index: 1,
                    digit: None,
                },
            ],
            selected: 0,
            mode: TuiPermissionMode::Arrow,
        },
        title: "Allow Bash?".into(),
    });
    assert_eq!(s.status_label(), "Waiting for approval");
    s.approval = None;
    s.error = Some("boom".into());
    assert_eq!(s.status_label(), "Error: boom");
    s.error = None;
    s.on_exit(Some(2));
    assert_eq!(s.status_label(), "Exited (code 2)");
    assert_eq!(s.cwd_label(), "C:/work");
    let empty = ChatSessionState::new("t", AgentKind::Codex, "");
    assert_eq!(empty.cwd_label(), "no working directory");
}

#[test]
fn pi_streaming_delta_updates_chat_view_state_through_diff() {
    let mut s = pi_session();
    let mut mirror = ViewMirror::new(&s);
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "assistant" }
    }));
    let diff1 = mirror.sync(&s);
    assert_eq!(diff1.busy_changed, Some(true));

    let effects = s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "Hel" }
    }));
    assert!(effects.is_empty());
    let diff = mirror.sync(&s);
    assert_eq!(diff.messages, MessageDiff::Replace);
    assert_eq!(mirror.state.messages().len(), 1);
    assert_eq!(mirror.state.messages()[0].text, "Hel");
    assert_eq!(mirror.state.messages()[0].role, Role::Assistant);

    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "lo" }
    }));
    let diff = mirror.sync(&s);
    assert_eq!(diff.messages, MessageDiff::Append("lo".into()));
    assert_eq!(mirror.state.messages()[0].text, "Hello");
    assert!(mirror.state.is_busy());
    assert_eq!(mirror.state.timeline().len(), 1);
}

#[test]
fn pi_agent_settled_finishes_streaming_and_marks_idle() {
    let mut s = pi_session();
    s.apply_record(&json!({ "type": "agent_start" }));
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "done" }
    }));
    let effects = s.apply_record(&json!({
        "type": "agent_settled",
        "aborted": true
    }));
    assert!(effects.is_empty());
    assert!(!s.busy);
    assert_eq!(s.status_label(), "Idle");
    assert_eq!(s.messages[0].status, MessageStatus::Complete);
    assert!(s
        .messages
        .iter()
        .any(|m| m.role == Role::System && m.text == "Stopped this turn."));
}

#[test]
fn pi_tool_execution_records_start_update_and_end_rows() {
    let mut s = pi_session();
    s.apply_record(&json!({
        "type": "tool_execution_start",
        "toolName": "Bash",
        "args": { "command": "npm test" }
    }));
    let row = s.messages.last().unwrap();
    assert_eq!(row.role, Role::Tool);
    assert!(row.text.contains("Bash"));
    assert!(row.text.contains("npm test"));
    assert_eq!(row.status, MessageStatus::Streaming);

    s.apply_record(&json!({
        "type": "tool_execution_update",
        "partialResult": "running"
    }));
    assert_eq!(s.messages.last().unwrap().text, "Tool: running");

    s.apply_record(&json!({
        "type": "tool_execution_end",
        "toolName": "Bash",
        "isError": true,
        "result": "exit 1"
    }));
    let row = s.messages.last().unwrap();
    assert_eq!(row.status, MessageStatus::Error);
    assert!(row.text.contains("exit 1"));
}

#[test]
fn pi_extension_select_approval_routes_chosen_value() {
    let mut s = pi_session();
    s.apply_record(&json!({
        "type": "extension_ui_request",
        "id": "req-1",
        "method": "select",
        "title": "Pick one",
        "options": ["Allow once", "Deny"]
    }));
    let approval = s.approval.as_ref().unwrap();
    assert_eq!(approval.prompt.options.len(), 2);
    assert_eq!(approval.prompt.title, "Pick one");
    let labels: Vec<&str> = approval.prompt.options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(labels, vec!["Allow once", "Deny"]);
    assert_eq!(s.status_label(), "Waiting for approval");

    let effects = s
        .resolve_approval(&ApprovalAction::Choose {
            index: 1,
            keys: String::new(),
        })
        .unwrap();
    assert!(s.approval.is_none());
    assert_eq!(effects.len(), 1);
    let Effect::SendLine(line) = &effects[0] else {
        panic!("expected SendLine");
    };
    let value: Value = serde_json::from_str(line).unwrap();
    assert_eq!(value["type"], "extension_ui_response");
    assert_eq!(value["id"], "req-1");
    assert_eq!(value["value"], "Deny");
}

#[test]
fn pi_confirm_and_custom_approval_routing() {
    let mut s = pi_session();
    s.apply_record(&json!({
        "type": "extension_ui_request",
        "id": "c1",
        "method": "confirm",
        "title": "Proceed?"
    }));
    let effects = s
        .resolve_approval(&ApprovalAction::Choose {
            index: 0,
            keys: String::new(),
        })
        .unwrap();
    let line = match &effects[0] {
        Effect::SendLine(line) => line.clone(),
        other => panic!("unexpected {other:?}"),
    };
    let value: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["confirmed"], true);

    s.apply_record(&json!({
        "type": "extension_ui_request",
        "id": "c2",
        "method": "confirm",
        "title": "Proceed?"
    }));
    let effects = s
        .resolve_approval(&ApprovalAction::Choose {
            index: 1,
            keys: String::new(),
        })
        .unwrap();
    let value: Value = match &effects[0] {
        Effect::SendLine(line) => serde_json::from_str(line).unwrap(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(value["confirmed"], false);

    s.apply_record(&json!({
        "type": "extension_ui_request",
        "id": "in1",
        "method": "input",
        "title": "Name?"
    }));
    let effects = s
        .resolve_approval(&ApprovalAction::Custom("widget".into()))
        .unwrap();
    let value: Value = match &effects[0] {
        Effect::SendLine(line) => serde_json::from_str(line).unwrap(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(value["value"], "widget");

    s.apply_record(&json!({
        "type": "extension_ui_request",
        "id": "x1",
        "method": "select",
        "title": "Pick",
        "options": ["A", "B"]
    }));
    let effects = s.resolve_approval(&ApprovalAction::Cancel).unwrap();
    let value: Value = match &effects[0] {
        Effect::SendLine(line) => serde_json::from_str(line).unwrap(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(value["cancelled"], true);
    assert_eq!(
        s.resolve_approval(&ApprovalAction::Cancel),
        Err("No pending approval".into())
    );
}

#[test]
fn pi_input_and_editor_prompts_render_single_input_row_with_request_title() {
    let mut s = pi_session();
    for (method, title) in [("input", "Which database? — Type your answer:"), ("editor", "Notes")] {
        s.apply_record(&json!({
            "type": "extension_ui_request",
            "id": format!("{method}-1"),
            "method": method,
            "title": title
        }));
        let approval = s.approval.as_ref().unwrap();
        assert_eq!(approval.prompt.title, title);
        assert_ne!(approval.prompt.title, "Permission required");
        assert!(approval.prompt.options.is_empty(), "input prompts must not render Send/Cancel option rows");
        let effects = s
            .resolve_approval(&ApprovalAction::Custom("typed answer".into()))
            .unwrap();
        let value: Value = match &effects[0] {
            Effect::SendLine(line) => serde_json::from_str(line).unwrap(),
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(value["value"], "typed answer");
    }
    s.apply_record(&json!({
        "type": "extension_ui_request",
        "id": "in-no-title",
        "method": "input"
    }));
    let prompt = &s.approval.as_ref().unwrap().prompt;
    assert_eq!(prompt.title, "Input required");
    assert!(prompt.options.is_empty());
}

#[test]
fn pi_select_prompts_show_only_real_options_and_question_titles() {
    let mut s = pi_session();
    s.apply_record(&json!({
        "type": "extension_ui_request",
        "id": "sel-1",
        "method": "select",
        "title": "Which database?",
        "options": ["SQLite", "Postgres", "✎ Type something."]
    }));
    let prompt = &s.approval.as_ref().unwrap().prompt;
    let labels: Vec<&str> = prompt.options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(labels, vec!["SQLite", "Postgres", "✎ Type something."]);
    assert_eq!(prompt.title, "Which database?");
    assert_ne!(prompt.title, "Permission required");

    s.apply_record(&json!({
        "type": "extension_ui_request",
        "id": "sel-no-options",
        "method": "select"
    }));
    let prompt = &s.approval.as_ref().unwrap().prompt;
    assert_eq!(prompt.title, "Question");
    let labels: Vec<&str> = prompt.options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(labels, vec!["Allow", "Deny"]);
    assert!(!labels.contains(&"Send"));
    assert!(!labels.contains(&"Cancel"));
}

#[test]
fn claude_stream_deltas_and_assistant_record_do_not_duplicate_text() {
    let mut s = ChatSessionState::new("c1", AgentKind::Claude, "C:/w");
    s.set_started();
    let mut mirror = ViewMirror::new(&s);
    s.apply_record(&json!({
        "type": "stream_event",
        "event": { "type": "message_start", "message": { "id": "m1" } }
    }));
    s.apply_record(&json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "text_delta", "text": "Hel" }
        }
    }));
    mirror.sync(&s);
    s.apply_record(&json!({
        "type": "assistant",
        "message": { "content": [{ "type": "text", "text": "Hello" }] }
    }));
    mirror.sync(&s);
    assert_eq!(mirror.state.messages().len(), 1);
    assert_eq!(mirror.state.messages()[0].text, "Hello");
    assert!(s.busy);
    let effects = s.apply_record(&json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "result": "Hello"
    }));
    assert!(effects.is_empty());
    assert!(!s.busy);
    assert_eq!(s.messages[0].status, MessageStatus::Complete);
}

#[test]
fn claude_permission_approval_routes_allow_and_deny() {
    let mut s = ChatSessionState::new("c2", AgentKind::Claude, "C:/w");
    s.set_started();
    let request = json!({
        "type": "control_request",
        "request_id": "perm-1",
        "request": {
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "input": { "command": "cargo test" }
        }
    });
    s.apply_record(&request);
    let prompt = &s.approval.as_ref().unwrap().prompt;
    let labels: Vec<&str> = prompt.options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(labels, vec!["Allow once", "Allow always", "Deny"]);
    assert_eq!(prompt.title, "Permission required");

    let effects = s
        .resolve_approval(&ApprovalAction::Choose {
            index: 0,
            keys: String::new(),
        })
        .unwrap();
    let value: Value = match &effects[0] {
        Effect::SendLine(line) => serde_json::from_str(line).unwrap(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(value["type"], "control_response");
    assert_eq!(value["response"]["subtype"], "success");
    assert_eq!(value["response"]["request_id"], "perm-1");
    assert_eq!(value["response"]["response"]["behavior"], "allow");
    assert_eq!(
        value["response"]["response"]["updatedInput"]["command"],
        "cargo test"
    );

    s.apply_record(&request);
    let effects = s
        .resolve_approval(&ApprovalAction::Choose {
            index: 2,
            keys: String::new(),
        })
        .unwrap();
    let value: Value = match &effects[0] {
        Effect::SendLine(line) => serde_json::from_str(line).unwrap(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(value["response"]["response"]["behavior"], "deny");
    assert!(value["response"]["response"]["message"].is_string());
}

#[test]
fn claude_unsupported_control_request_is_refused_automatically() {
    let mut s = ChatSessionState::new("c3", AgentKind::Claude, "C:/w");
    s.set_started();
    let effects = s.apply_record(&json!({
        "type": "control_request",
        "request_id": "hook-1",
        "request": { "subtype": "mcp_message" }
    }));
    assert_eq!(effects.len(), 1);
    let value: Value = match &effects[0] {
        Effect::SendLine(line) => serde_json::from_str(line).unwrap(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(value["response"]["subtype"], "error");
    assert_eq!(value["response"]["request_id"], "hook-1");
    assert!(value["response"]["error"]
        .as_str()
        .unwrap()
        .contains("mcp_message"));
}

#[test]
fn codex_server_approval_requests_route_decisions() {
    let mut s = ChatSessionState::new("x1", AgentKind::Codex, "C:/w");
    s.set_started();
    let request = json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "item/commandExecution/requestApproval",
        "params": {
            "command": "cargo test",
            "availableDecisions": ["accept", "acceptForSession", "decline", "cancel"]
        }
    });
    s.apply_record(&request);
    assert!(s.approval.is_some());
    assert_eq!(s.approval.as_ref().unwrap().prompt.title, "Permission required");
    let effects = s
        .resolve_approval(&ApprovalAction::Choose {
            index: 1,
            keys: String::new(),
        })
        .unwrap();
    let value: Value = match &effects[0] {
        Effect::SendLine(line) => serde_json::from_str(line).unwrap(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(value["jsonrpc"], "2.0");
    assert_eq!(value["id"], 7);
    assert_eq!(value["result"]["decision"], "acceptForSession");

    s.apply_record(&json!({
        "jsonrpc": "2.0",
        "id": 8,
        "method": "item/fileChange/requestApproval",
        "params": { "availableDecisions": ["accept", "cancel"] }
    }));
    let effects = s
        .resolve_approval(&ApprovalAction::Choose {
            index: 2,
            keys: String::new(),
        })
        .unwrap();
    let value: Value = match &effects[0] {
        Effect::SendLine(line) => serde_json::from_str(line).unwrap(),
        other => panic!("unexpected {other:?}"),
    };
    // No decline offered under this policy, so refusal has to be cancel.
    assert_eq!(value["result"]["decision"], "cancel");
}

#[test]
fn codex_permissions_approval_and_unknown_requests_route() {
    let mut s = ChatSessionState::new("x2", AgentKind::Codex, "C:/w");
    s.set_started();
    s.apply_record(&json!({
        "jsonrpc": "2.0",
        "id": "p1",
        "method": "item/permissions/requestApproval",
        "params": {
            "permissions": { "network": { "enabled": true } }
        }
    }));
    let effects = s
        .resolve_approval(&ApprovalAction::Choose {
            index: 1,
            keys: String::new(),
        })
        .unwrap();
    let value: Value = match &effects[0] {
        Effect::SendLine(line) => serde_json::from_str(line).unwrap(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(value["result"]["scope"], "session");
    assert_eq!(value["result"]["permissions"]["network"]["enabled"], true);

    let effects = s.apply_record(&json!({
        "jsonrpc": "2.0",
        "id": 99,
        "method": "item/tool/call",
        "params": {}
    }));
    let value: Value = match &effects[0] {
        Effect::SendLine(line) => serde_json::from_str(line).unwrap(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(value["id"], 99);
    assert_eq!(value["error"]["code"], -32601);
    assert!(s.approval.is_none());
}

#[test]
fn codex_turn_delta_and_completion_update_transcript() {
    let mut s = ChatSessionState::new("x3", AgentKind::Codex, "C:/w");
    s.set_started();
    let mut mirror = ViewMirror::new(&s);
    s.apply_record(&json!({ "method": "turn/started", "params": {} }));
    mirror.sync(&s);
    assert!(mirror.state.is_busy());
    s.apply_record(&json!({
        "method": "item/agentMessage/delta",
        "params": { "itemId": "i1", "delta": "Hi" }
    }));
    mirror.sync(&s);
    s.apply_record(&json!({
        "method": "item/completed",
        "params": { "item": { "id": "i1", "type": "agentMessage", "text": "Hi there" } }
    }));
    mirror.sync(&s);
    assert_eq!(mirror.state.messages()[0].text, "Hi there");
    s.apply_record(&json!({
        "method": "turn/completed",
        "params": { "turn": { "status": "completed" } }
    }));
    mirror.sync(&s);
    assert!(!mirror.state.is_busy());
    assert_eq!(s.status_label(), "Idle");
}

#[test]
fn exit_and_open_error_populate_error_states() {
    let mut s = pi_session();
    s.apply_record(&json!({ "type": "agent_start" }));
    s.queue.push(QueueEntry {
        id: "q-1".into(),
        text: "later".into(),
        images: Vec::new(),
    });
    s.on_exit(Some(1));
    assert_eq!(s.exited, Some(Some(1)));
    assert!(!s.busy);
    assert!(s.queue.is_empty());
    assert_eq!(s.status_label(), "Exited (code 1)");
    assert!(s
        .messages
        .iter()
        .any(|m| m.role == Role::System && m.text.contains("exited (code 1)")));

    let mut failed = ChatSessionState::new("f1", AgentKind::Claude, "C:/w");
    failed.on_open_error("claude not found");
    assert!(!failed.started);
    assert_eq!(failed.status_label(), "Error: claude not found");
    assert!(failed
        .messages
        .iter()
        .any(|m| m.status == MessageStatus::Error));
}

#[test]
fn queue_sends_while_busy_and_respects_pause_resume() {
    let mut s = pi_session();
    let first = s.send("first");
    assert_eq!(
        first,
        vec![Effect::SendPrompt {
            agent: AgentKind::Pi,
            text: "first".into()
        }]
    );
    assert!(s.busy);
    assert!(s.queue.is_empty());
    let effects = s.send("second");
    assert!(effects.is_empty());
    assert_eq!(s.queue.len(), 1);
    assert_eq!(s.queue[0].text, "second");

    s.pause_queue();
    assert!(s.queue_paused);
    // Turn ends while paused: no prompt is sent.
    let effects = s.apply_record(&json!({ "type": "agent_settled" }));
    assert!(effects.is_empty());
    assert!(!s.busy);
    assert_eq!(s.queue.len(), 1);

    let effects = s.resume_queue();
    assert_eq!(
        effects,
        vec![Effect::SendPrompt {
            agent: AgentKind::Pi,
            text: "second".into()
        }]
    );
    assert!(s.busy);
    assert!(s.queue.is_empty());
}

#[test]
fn queue_edit_reorder_and_cancel_use_model_helpers() {
    let mut s = pi_session();
    s.busy = true;
    s.send("one");
    s.send("two");
    s.send("three");
    let ids: Vec<String> = s.queue.iter().map(|e| e.id.clone()).collect();
    assert_eq!(s.queue.len(), 3);

    assert!(s.edit_queued(1, "  TWO  "));
    assert_eq!(s.queue[1].text, "TWO");
    assert_eq!(s.queue[1].id, ids[1]);

    assert!(s.move_queued(2, 0));
    let texts: Vec<&str> = s.queue.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(texts, vec!["three", "one", "TWO"]);
    assert_eq!(s.queue[0].id, ids[2]);

    assert!(s.cancel_queued(1));
    let texts: Vec<&str> = s.queue.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(texts, vec!["three", "TWO"]);
    assert!(!s.cancel_queued(9));
    assert!(!s.edit_queued(0, "  "));
    assert!(!s.move_queued(0, 0));
}

#[test]
fn queue_send_now_aborts_turn_then_sends_selected_row() {
    let mut s = pi_session();
    s.send("first");
    s.busy = true;
    s.send("second");
    s.send("third");
    let effects = s.send_queued_now(1);
    assert_eq!(effects.len(), 1);
    match &effects[0] {
        Effect::Abort { line } => {
            let value: Value = serde_json::from_str(line.as_ref().unwrap()).unwrap();
            assert_eq!(value["type"], "abort");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(s.queue.len(), 1);
    assert_eq!(s.queue[0].text, "second");

    // The turn settles: the pending "send now" goes before the paused queue.
    let effects = s.apply_record(&json!({ "type": "agent_settled" }));
    assert_eq!(
        effects,
        vec![Effect::SendPrompt {
            agent: AgentKind::Pi,
            text: "third".into()
        }]
    );
    assert!(s.busy);
    assert_eq!(s.queue[0].text, "second");
}

#[test]
fn queue_update_never_mirrors_pi_server_queue_into_local_queue() {
    let mut s = pi_session();
    s.busy = true;
    s.send("alpha");
    s.send("beta");
    let alpha_id = s.queue[0].id.clone();
    let beta_id = s.queue[1].id.clone();
    s.apply_record(&json!({
        "type": "queue_update",
        "steering": [],
        "followUp": [{ "text": "beta" }, { "text": "gamma" }]
    }));
    let texts: Vec<&str> = s.queue.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(texts, vec!["alpha", "beta"]);
    assert_eq!(s.queue[0].id, alpha_id);
    assert_eq!(s.queue[1].id, beta_id);
}

#[test]
fn snapshot_diff_handles_stream_append_replace_busy_and_approval() {
    let mut s = pi_session();
    let mut mirror = ViewMirror::new(&s);
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "a" }
    }));
    let d1 = mirror.sync(&s);
    assert_eq!(d1.busy_changed, Some(true));
    assert_eq!(d1.messages, MessageDiff::Replace);
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "b" }
    }));
    let d2 = mirror.sync(&s);
    assert_eq!(d2.messages, MessageDiff::Append("b".into()));
    assert_eq!(mirror.state.messages()[0].text, "ab");
    assert!(mirror.state.is_busy());
    assert!(plan_view_diff(&s.snapshot(), &s.snapshot()).is_noop());

    s.add_system("notice");
    let d3 = mirror.sync(&s);
    assert_eq!(d3.messages, MessageDiff::Replace);
    assert_eq!(mirror.state.messages().len(), 2);

    s.apply_record(&json!({
        "type": "extension_ui_request",
        "id": "r9",
        "method": "confirm",
        "title": "Run?"
    }));
    let d4 = mirror.sync(&s);
    assert!(d4.approval_changed);
    assert!(mirror.state.approval().is_some());
}

#[test]
fn claude_mcp_status_response_and_failure_are_honest() {
    let mut s = ChatSessionState::new("c9", AgentKind::Claude, "C:/w");
    s.set_started();
    s.apply_record(&json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": MCP_STATUS_REQUEST_ID,
            "response": {
                "mcpServers": [
                    { "name": "fs", "status": "connected", "tools": [1, 2, 3] },
                    { "name": "git", "status": "failed" }
                ]
            }
        }
    }));
    assert_eq!(s.mcp_rows.len(), 2);
    assert_eq!(s.mcp_rows[0], "fs: connected (3 tools)");
    assert!(s.mcp_note.contains("Live status"));

    s.apply_record(&json!({
        "type": "control_response",
        "response": {
            "subtype": "error",
            "request_id": MCP_STATUS_REQUEST_ID,
            "error": "permission denied"
        }
    }));
    assert!(s.mcp_rows.is_empty());
    assert!(s.mcp_note.contains("not available"));
    assert!(s.mcp_note.contains("permission denied"));
}

#[test]
fn stderr_and_bad_frames_update_status_without_losing_transcript() {
    let mut s = pi_session();
    s.on_stderr("warning: high memory");
    assert_eq!(s.status, "warning: high memory");
    s.on_bad("{oops", "expected value");
    assert!(s
        .messages
        .iter()
        .any(|m| m.role == Role::System && m.text.contains("Unreadable agent output")));
    assert!(s.messages.iter().any(|m| m.role == Role::System));
}

#[test]
fn send_with_images_emits_image_effect_and_echoes_attachments() {
    let mut s = pi_session();
    let images = vec![ChatImage::new("QUJD", "image/png")];
    let effects = s.send_with_images("describe", &images);
    assert_eq!(
        effects,
        vec![Effect::SendPromptImages {
            agent: AgentKind::Pi,
            text: "describe".into(),
            images: images.clone(),
        }]
    );
    assert_eq!(s.messages.last().unwrap().images, images);
    assert!(s.busy);
}

#[test]
fn send_with_images_when_busy_preserves_images_and_emits_on_drain() {
    let mut s = pi_session();
    s.busy = true;
    let png = ChatImage::new("QUJD", "image/png");
    let effects = s.send_with_images("later", std::slice::from_ref(&png));
    assert!(effects.is_empty());
    assert_eq!(s.queue.len(), 1);
    assert_eq!(s.queue[0].text, "later");
    assert_eq!(s.queue[0].images, vec![png.clone()]);
    assert!(!s.messages.iter().any(|m| m.text.contains("Images are only attached")));

    // Image-only send while busy is also queued instead of dropped.
    let _ = s.send_with_images("", std::slice::from_ref(&png));
    assert_eq!(s.queue.len(), 2);
    assert_eq!(s.queue[1].text, "");
    assert_eq!(s.queue[1].images, vec![png.clone()]);

    // Settling the turn drains the first queued entry with its image intact.
    let drained = s.apply_record(&json!({ "type": "agent_settled" }));
    assert_eq!(
        drained,
        vec![Effect::SendPromptImages {
            agent: AgentKind::Pi,
            text: "later".into(),
            images: vec![png],
        }]
    );
}
#[test]
fn pi_background_roster_is_parsed_and_cleared_without_becoming_status() {
    let mut s = pi_session();
    let roster = json!({
        "subagents": [
            {"id": "a1", "description": "Audit files", "type": "agent", "startedAt": 1234.0}
        ]
    });
    s.apply_record(&json!({
        "type": "extension_ui_request",
        "method": "setStatus",
        "statusKey": "mt-subagents",
        "statusText": roster.to_string(),
    }));
    assert_eq!(s.background_tasks.len(), 1);
    assert_eq!(s.background_tasks[0].id, "a1");
    assert_eq!(s.background_tasks[0].description, "Audit files");
    assert_eq!(s.background_tasks[0].kind, "agent");
    assert_eq!(s.background_tasks[0].started_at, 1234.0);
    assert_eq!(s.status, "Idle");
    assert!(!s.status.contains("subagents"));

    s.apply_record(&json!({
        "type": "extension_ui_request",
        "method": "setStatus",
        "statusKey": "mt-subagents",
        "statusText": "{\"subagents\":[]}",
    }));
    assert!(s.background_tasks.is_empty());
}

#[test]
fn pi_subagent_tool_tracks_status_reply_tokens_and_mirrors_sheet() {
    let mut s = pi_session();
    let mut mirror = ViewMirror::new(&s);
    s.apply_record(&json!({
        "type": "tool_execution_start",
        "toolName": "agent",
        "args": {"subagent_type": "Explore", "description": "Scan the docs"}
    }));
    let run = s.messages.last().unwrap().subagent.as_ref().unwrap();
    assert_eq!(run.label, "Explore");
    assert_eq!(run.prompt, "Scan the docs");
    assert_eq!(
        run.status,
        mt_gpui_chat::model::types::SubagentStatus::Running
    );
    let diff = mirror.sync(&s);
    assert!(diff.messages != MessageDiff::Same);
    assert!(mirror.state.open_subagent_message(0));
    let detail = mirror.state.subagent_detail().unwrap();
    assert_eq!(detail.label, "Explore");
    assert_eq!(detail.prompt, "Scan the docs");
    assert!(detail.is_running());

    s.apply_record(&json!({
        "type": "tool_execution_end",
        "toolName": "agent",
        "isError": false,
        "result": "Found three files\ntotal_tokens: 250"
    }));
    let run = s.messages.last().unwrap().subagent.as_ref().unwrap();
    assert_eq!(
        run.status,
        mt_gpui_chat::model::types::SubagentStatus::Done
    );
    assert_eq!(run.tokens, Some(250));
    assert!(run.reply.contains("Found three files"));
    mirror.sync(&s);
    let detail = mirror.state.subagent_detail().unwrap();
    assert_eq!(detail.status, mt_gpui_chat::model::types::SubagentStatus::Done);
    assert_eq!(detail.tokens, Some(250));
}

#[test]
fn claude_background_tasks_replace_and_keep_first_sighting_time() {
    let mut s = ChatSessionState::new("c-sub", AgentKind::Claude, "C:/w");
    s.set_started();
    s.apply_record(&json!({
        "type": "system",
        "subtype": "background_tasks_changed",
        "tasks": [
            {"task_id": "b1", "description": "npm run build", "task_type": "local_bash"}
        ]
    }));
    assert_eq!(s.background_tasks.len(), 1);
    let first_seen = s.background_tasks[0].started_at;
    assert_eq!(s.background_tasks[0].description, "npm run build");
    assert_eq!(s.background_tasks[0].kind, "local_bash");

    s.apply_record(&json!({
        "type": "system",
        "subtype": "background_tasks_changed",
        "tasks": [
            {"task_id": "b1", "description": "npm run build", "task_type": "local_bash"},
            {"task_id": "b2", "description": "audit", "task_type": "local_agent"}
        ]
    }));
    assert_eq!(s.background_tasks.len(), 2);
    assert_eq!(s.background_tasks[0].started_at, first_seen);
    assert_eq!(s.background_tasks[1].id, "b2");

    s.apply_record(&json!({
        "type": "system",
        "subtype": "background_tasks_changed",
        "tasks": []
    }));
    assert!(s.background_tasks.is_empty());
}

#[test]
fn claude_background_agent_shows_model_from_tool_result() {
    let mut s = ChatSessionState::new("c-bg-model", AgentKind::Claude, "C:/w");
    s.set_started();
    let roster = |extra: bool| {
        let mut tasks = vec![json!({
            "task_id": "a9b7232a11972f877", "description": "Probe bg model",
            "task_type": "local_agent", "subagent_type": "general-purpose"
        })];
        if extra {
            tasks.push(json!({"task_id": "b1", "description": "npm run build", "task_type": "local_bash"}));
        }
        json!({"type": "system", "subtype": "background_tasks_changed", "tasks": tasks})
    };
    s.apply_record(&roster(true));
    // The roster arrives before the Agent tool result, so there is no model yet.
    assert_eq!(s.background_tasks[0].model, None);
    assert_eq!(s.background_tasks[0].badge(), "agent");
    assert_eq!(s.background_tasks[1].badge(), "shell");

    s.apply_record(&json!({
        "type": "user",
        "parent_tool_use_id": null,
        "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": [{"type": "text", "text": "Async agent launched successfully."}]}]},
        "tool_use_result": {
            "status": "async_launched", "isAsync": true,
            "agentId": "a9b7232a11972f877",
            "resolvedModel": "deepseek-flash[1m]",
            "description": "Probe bg model"
        }
    }));
    assert_eq!(s.background_tasks[0].model.as_deref(), Some("deepseek-flash[1m]"));
    assert_eq!(s.background_tasks[0].badge(), "deepseek-flash");

    // Later roster refreshes must keep the model.
    s.apply_record(&roster(false));
    assert_eq!(s.background_tasks.len(), 1);
    assert_eq!(s.background_tasks[0].badge(), "deepseek-flash");
}

#[test]
fn claude_task_tool_gets_subagent_metadata_and_final_reply() {
    let mut s = ChatSessionState::new("c-task", AgentKind::Claude, "C:/w");
    s.set_started();
    s.apply_record(&json!({
        "type": "assistant",
        "message": {
            "content": [
                {"type": "tool_use", "id": "t1", "name": "Task",
                 "input": {"description": "Investigate layout", "subagent_type": "Plan"}}
            ]
        }
    }));
    let run = s.messages.last().unwrap().subagent.as_ref().unwrap();
    assert_eq!(run.label, "Plan");
    assert_eq!(run.prompt, "Investigate layout");
    s.apply_record(&json!({
        "type": "user",
        "message": {
            "content": [
                {"type": "tool_result", "tool_use_id": "t1", "is_error": false,
                 "content": "Plan ready\ninput_tokens: 100 output_tokens: 20"}
            ]
        }
    }));
    let last = s.messages.last().unwrap();
    assert_eq!(last.status, MessageStatus::Complete);
    let run = last.subagent.as_ref().unwrap();
    assert_eq!(
        run.status,
        mt_gpui_chat::model::types::SubagentStatus::Done
    );
    assert_eq!(run.tokens, Some(120));
    assert!(run.reply.contains("Plan ready"));
}

#[test]
fn view_diff_carries_background_task_roster() {
    let mut s = pi_session();
    let mut mirror = ViewMirror::new(&s);
    let roster = json!({
        "subagents": [
            {"id": "bg1", "description": "Build docs", "type": "agent", "startedAt": 55.0}
        ]
    });
    s.apply_record(&json!({
        "type": "extension_ui_request",
        "method": "setStatus",
        "statusKey": "mt-subagents",
        "statusText": roster.to_string(),
    }));
    let diff = mirror.sync(&s);
    assert!(diff.background_tasks_changed);
    assert!(!diff.is_noop());
    assert_eq!(mirror.state.background_tasks().len(), 1);
    assert!(mirror.state.open_background_subagent("bg1"));
    let detail = mirror.state.subagent_detail().unwrap();
    assert!(detail.background);
    assert_eq!(detail.label, "Build docs");

    let no_change = mirror.sync(&s);
    assert!(no_change.is_noop());
    assert!(!no_change.background_tasks_changed);
}

#[test]
fn pi_goal_tool_updates_task_dock_and_complete_falls_back_to_todo() {
    let mut s = pi_session();
    let mut mirror = ViewMirror::new(&s);
    s.apply_record(&json!({
        "type": "tool_execution_end",
        "toolName": "todo",
        "isError": false,
        "result": { "content": [], "details": { "tasks": [
            {"id": 1, "subject": "write docs", "status": "pending"}
        ] } }
    }));
    let dock = s.task_dock.current().unwrap();
    assert_eq!(dock.title(), "To do");
    let diff = mirror.sync(&s);
    assert!(diff.task_dock_changed);
    assert_eq!(mirror.state.task_dock().unwrap().title(), "To do");

    s.apply_record(&json!({
        "type": "tool_execution_end",
        "toolName": "update_goal",
        "isError": false,
        "result": { "content": [{"type": "text", "text": "Goal active"}], "details": { "goal": {
            "objective": "Finish the GPUI parity audit",
            "status": "active",
            "usage": { "tokensUsed": 128400, "activeSeconds": 3720 },
            "taskList": { "tasks": [
                {"id": "a", "title": "Restore Task Dock", "status": "in_progress"},
                {"id": "b", "title": "Run tests", "status": "pending"}
            ] }
        } } }
    }));
    let dock = s.task_dock.current().unwrap();
    assert_eq!(dock.title(), "Goal");
    assert_eq!(dock.progress(), (0, 2));
    assert_eq!(dock.goal.as_ref().unwrap().tokens_used, Some(128400));
    let diff = mirror.sync(&s);
    assert!(diff.task_dock_changed);
    let view_dock = mirror.state.task_dock().unwrap();
    assert_eq!(view_dock.goal.as_ref().unwrap().status, "active");
    mirror.state.toggle_task_dock();
    assert!(mirror.state.task_dock_open());

    // Completing the goal must not resurrect an older active snapshot; the
    // dock falls back to the latest todo list.
    s.apply_record(&json!({
        "type": "tool_execution_end",
        "toolName": "update_goal",
        "isError": false,
        "result": { "content": [], "details": { "goal": {
            "objective": "Finish the GPUI parity audit",
            "status": "complete",
            "taskList": { "tasks": [
                {"id": "a", "title": "Restore Task Dock", "status": "complete"},
                {"id": "b", "title": "Run tests", "status": "complete"}
            ] }
        } } }
    }));
    let dock = s.task_dock.current().unwrap();
    assert_eq!(dock.title(), "To do");
    assert_eq!(dock.progress(), (0, 1));
    let diff = mirror.sync(&s);
    assert!(diff.task_dock_changed);
    assert_eq!(mirror.state.task_dock().unwrap().title(), "To do");
    assert!(mirror.state.task_dock_open(), "open state survives list updates");
    mirror.state.set_task_dock(None);
    assert!(mirror.state.task_dock().is_none());
    assert!(!mirror.state.task_dock_open());
}

#[test]
fn claude_todo_write_updates_task_dock_from_tool_input() {
    let mut s = ChatSessionState::new("c-dock", AgentKind::Claude, "C:/w");
    s.set_started();
    let mut mirror = ViewMirror::new(&s);
    s.apply_record(&json!({
        "type": "assistant",
        "message": { "content": [
            {"type": "tool_use", "id": "todo-1", "name": "TodoWrite", "input": { "todos": [
                {"content": "Read the docs", "status": "completed", "activeForm": "Reading the docs"},
                {"content": "Write the dock", "status": "in_progress", "activeForm": "Writing the dock"}
            ] }}
        ] }
    }));
    let dock = s.task_dock.current().unwrap();
    assert_eq!(dock.title(), "To do");
    assert_eq!(dock.progress(), (1, 2));
    assert_eq!(dock.running_task().unwrap().display_label(), "Writing the dock");
    let diff = mirror.sync(&s);
    assert!(diff.task_dock_changed);
    assert_eq!(mirror.state.task_dock().unwrap().progress(), (1, 2));
}


#[test]
fn pi_reasoning_streams_and_tool_struct_keeps_full_output() {
    let mut s = pi_session();
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "assistant" }
    }));
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "thinking_delta", "delta": "Let " }
    }));
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "thinking_delta", "delta": "me think" }
    }));
    let reasoning = s.messages.last().unwrap();
    assert_eq!(reasoning.role, Role::Reasoning);
    assert_eq!(reasoning.status, MessageStatus::Streaming);
    assert_eq!(reasoning.text, "Let me think");

    s.apply_record(&json!({
        "type": "tool_execution_start",
        "toolCallId": "call-1",
        "toolName": "read",
        "args": { "path": "src/main.rs" }
    }));
    let tool_row = s.messages.last().unwrap();
    let tool = tool_row.tool.as_ref().expect("structured tool state");
    assert_eq!(tool.name, "read");
    assert_eq!(tool.id, "call-1");
    assert_eq!(tool.argument_summary(), "src/main.rs");
    assert!(tool.running);

    s.apply_record(&json!({
        "type": "tool_execution_update",
        "toolCallId": "call-1",
        "toolName": "read",
        "partialResult": "partial output"
    }));
    assert_eq!(s.messages.last().unwrap().tool.as_ref().unwrap().output, "partial output");

    let long_output = "x".repeat(600);
    let diff = "@@ -1 +1 @@\n-old\n+new";
    s.apply_record(&json!({
        "type": "tool_execution_end",
        "toolCallId": "call-1",
        "toolName": "read",
        "isError": false,
        "result": {
            "content": [{ "type": "text", "text": long_output }],
            "details": { "diff": diff }
        }
    }));
    let last = s.messages.last().unwrap();
    assert_eq!(last.status, MessageStatus::Complete);
    let tool = last.tool.as_ref().unwrap();
    assert_eq!(tool.output, long_output, "full output is preserved for copy");
    assert_eq!(tool.diff, diff);
    assert!(!tool.running);
    assert!(last.text.len() < tool.output.len(), "legacy preview stays clipped");
}

#[test]
fn claude_streams_thinking_and_keeps_structured_tool_output() {
    let mut s = ChatSessionState::new("c-think", AgentKind::Claude, "C:/w");
    s.set_started();
    s.apply_record(&json!({
        "type": "stream_event",
        "event": { "type": "message_start" }
    }));
    s.apply_record(&json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_delta",
            "delta": { "type": "thinking_delta", "thinking": "deep thought" }
        }
    }));
    s.apply_record(&json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_delta",
            "delta": { "type": "text_delta", "text": "answer" }
        }
    }));
    assert!(s
        .messages
        .iter()
        .any(|m| m.role == Role::Reasoning && m.text == "deep thought"));
    s.apply_record(&json!({
        "type": "assistant",
        "message": { "content": [
            { "type": "thinking", "thinking": "deep thought" },
            { "type": "text", "text": "answer" },
            { "type": "tool_use", "id": "tu-1", "name": "Edit", "input": { "path": "a.rs" } }
        ] }
    }));
    assert_eq!(
        s.messages
            .iter()
            .filter(|m| m.role == Role::Reasoning)
            .count(),
        1,
        "streamed thinking is not duplicated by the assistant record"
    );
    let tool_row = s.messages.last().unwrap();
    assert_eq!(tool_row.role, Role::Tool);
    assert_eq!(tool_row.tool.as_ref().unwrap().argument_summary(), "a.rs");

    let long = "y".repeat(700);
    s.apply_record(&json!({
        "type": "user",
        "message": { "content": [
            { "type": "tool_result", "tool_use_id": "tu-1", "is_error": false,
              "content": [ { "type": "text", "text": long } ] }
        ] }
    }));
    let done = s.messages.last().unwrap();
    assert_eq!(done.status, MessageStatus::Complete);
    let tool = done.tool.as_ref().unwrap();
    assert_eq!(tool.output, long);
    assert!(!tool.running);
}

#[test]
fn codex_reasoning_and_tool_items_are_structured() {
    let mut s = ChatSessionState::new("x-struct", AgentKind::Codex, "C:/w");
    s.set_started();
    s.apply_record(&json!({ "method": "turn/started", "params": {} }));
    s.apply_record(&json!({
        "method": "item/reasoning/summaryTextDelta",
        "params": { "itemId": "r1", "summaryIndex": 0, "delta": "plan" }
    }));
    assert!(s
        .messages
        .iter()
        .any(|m| m.role == Role::Reasoning && m.text == "plan" && m.status == MessageStatus::Streaming));
    s.apply_record(&json!({
        "method": "item/completed",
        "params": { "item": { "id": "r1", "type": "reasoning",
            "summary": ["plan final"], "content": ["raw thought"] } }
    }));
    let reasoning: Vec<_> = s
        .messages
        .iter()
        .filter(|m| m.role == Role::Reasoning)
        .collect();
    assert_eq!(reasoning.len(), 2);
    assert!(reasoning.iter().all(|m| m.status == MessageStatus::Complete));
    assert_eq!(reasoning[0].text, "plan final");
    assert_eq!(reasoning[1].text, "raw thought");

    s.apply_record(&json!({
        "method": "item/started",
        "params": { "item": { "id": "c1", "type": "commandExecution",
            "command": ["bash", "-lc", "echo hi"] } }
    }));
    let tool_row = s.messages.last().unwrap();
    assert_eq!(tool_row.tool.as_ref().unwrap().name, "Bash");
    s.apply_record(&json!({
        "method": "item/commandExecution/outputDelta",
        "params": { "itemId": "c1", "delta": "chunk" }
    }));
    assert_eq!(s.messages.last().unwrap().tool.as_ref().unwrap().output, "chunk");
    s.apply_record(&json!({
        "method": "item/completed",
        "params": { "item": { "id": "c1", "type": "commandExecution",
            "status": "completed", "exitCode": 0,
            "aggregatedOutput": "chunk full output" } }
    }));
    let tool = s.messages.last().unwrap().tool.as_ref().unwrap();
    assert_eq!(tool.output, "chunk full output");
    assert!(!tool.running);
    assert!(!tool.is_error);

    let diff = "@@ -1 +1 @@\n-a\n+b";
    s.apply_record(&json!({
        "method": "item/started",
        "params": { "item": { "id": "f1", "type": "fileChange",
            "changes": [ { "path": "a.rs", "kind": { "type": "update" }, "diff": "" } ] } }
    }));
    assert_eq!(s.messages.last().unwrap().tool.as_ref().unwrap().argument_summary(), "a.rs");
    s.apply_record(&json!({
        "method": "item/completed",
        "params": { "item": { "id": "f1", "type": "fileChange", "status": "completed",
            "changes": [ { "path": "a.rs", "kind": { "type": "update" }, "diff": "@@ -1 +1 @@\n-a\n+b" } ] } }
    }));
    let tool = s.messages.last().unwrap().tool.as_ref().unwrap();
    assert_eq!(tool.output, "a.rs");
    assert!(tool.diff.contains(diff));
}

#[test]
fn plan_view_diff_for_state_and_common_prefix_avoid_full_replace_churn() {
    let mut s = pi_session();
    s.echo_user("q1");
    s.add_system("Connected");
    let snap1 = s.snapshot();
    assert!(plan_view_diff_for_state(&snap1, &s).is_noop());

    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "Hel" }
    }));
    let d1 = plan_view_diff_for_state(&snap1, &s);
    assert_eq!(d1.messages, MessageDiff::Replace);
    assert_eq!(common_message_prefix(&snap1.messages, &s.messages), 2);

    let snap2 = s.snapshot();
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "lo" }
    }));
    let d2 = plan_view_diff_for_state(&snap2, &s);
    assert_eq!(d2.messages, MessageDiff::Append("lo".into()));
}

#[test]
fn oversized_tool_output_is_capped_during_update_and_finish() {
    let mut s = pi_session();
    let huge = "x".repeat(mt_gpui_chat::model::timeline::MAX_TOOL_OUTPUT_BYTES + 10_000);
    s.start_tool(Some("t-big"), "bash", None);
    s.update_tool_partial("t-big", "bash", &huge);
    let partial_len = s.messages.last().unwrap().tool.as_ref().unwrap().output.len();
    assert!(partial_len < huge.len());
    assert!(s.messages.last().unwrap().tool.as_ref().unwrap().output.contains("truncated"));

    s.finish_tool(Some("t-big"), "bash", None, None, huge.clone(), false);
    let final_out = &s.messages.last().unwrap().tool.as_ref().unwrap().output;
    assert!(final_out.len() < huge.len());
    assert!(final_out.contains("truncated"));
}

#[test]
fn speed_tps_uses_delta_window_and_message_fallback() {
    let mut s = pi_session();
    s.observe_usage(&json!({
        "input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2
    }));
    s.speed_started_ms = Some(1_000);
    s.speed_first_ms = Some(1_100);
    s.speed_last_ms = Some(1_600);
    let tps = s.speed_apply(50.0, None).expect("windowed tps");
    assert!((tps - 100.0).abs() < 0.01);
    assert!(s.speed_started_ms.is_none());
    assert_eq!(s.usage.as_ref().and_then(|u| u.tps), Some(tps));

    s.speed_started_ms = Some(1_000);
    s.speed_first_ms = Some(1_000);
    s.speed_last_ms = Some(1_050);
    let fallback = s.speed_apply(40.0, Some(2_000.0)).expect("fallback tps");
    assert!((fallback - 20.0).abs() < 0.01);
    assert_eq!(s.speed_apply(0.0, None), None);
}

#[test]
fn claude_context_uses_last_request_and_tps_sums_generation_windows() {
    let mut s = ChatSessionState::new("c-ctx", AgentKind::Claude, "C:/w");
    s.model = Some("deepseek-flash[1m]".into());
    s.set_started();

    // Request 1: prompt 224 + 10496 = 10,720; streams over a 3s window.
    s.apply_record(&json!({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m1", "usage": {"input_tokens": 0, "output_tokens": 0, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}}}));
    s.apply_record(&json!({"type": "assistant", "message": {"id": "m1", "usage": {"input_tokens": 0, "output_tokens": 0, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}, "content": [{"type": "text", "text": "checking"}]}}));
    s.apply_record(&json!({"type": "stream_event", "event": {"type": "message_delta", "usage": {"input_tokens": 224, "output_tokens": 240, "cache_read_input_tokens": 10496, "cache_creation_input_tokens": 0}}}));
    assert_eq!(s.context_meter().0.tokens, 10_720);

    // Zero usage on a later assistant snapshot must not wipe the reading.
    s.apply_record(&json!({"type": "assistant", "message": {"id": "m1", "usage": {"input_tokens": 0, "output_tokens": 0, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}, "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "echo one"}}]}}));
    assert_eq!(s.context_meter().0.tokens, 10_720);
    s.speed_started_ms = Some(1_000);
    s.speed_first_ms = Some(1_000);
    s.speed_last_ms = Some(4_000); // 3_000 ms window for request 1

    // Request 2: message_start banks request 1's 3s window; prompt 84 + 10752 + 256 = 11,092.
    s.apply_record(&json!({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m2", "usage": {"input_tokens": 0, "output_tokens": 0, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}}}));
    assert_eq!(s.speed_banked_ms, 3_000.0);
    s.speed_started_ms = Some(10_000);
    s.speed_first_ms = Some(10_000);
    s.speed_last_ms = Some(12_000); // 2_000 ms window for request 2
    s.apply_record(&json!({"type": "stream_event", "event": {"type": "message_delta", "usage": {"input_tokens": 84, "output_tokens": 760, "cache_read_input_tokens": 10752, "cache_creation_input_tokens": 256}}}));

    // Turn sum: input 224+84=308, output 240+760=1000, cache_read 10496+10752=21248, cache_write 256.
    s.apply_record(&json!({
        "type": "result", "subtype": "success",
        "usage": {"input_tokens": 308, "output_tokens": 1000, "cache_read_input_tokens": 21248, "cache_creation_input_tokens": 256},
        "duration_api_ms": 9_000, "duration_ms": 12_000
    }));

    let (ctx, measured) = s.context_meter();
    assert!(measured);
    assert_eq!(ctx.tokens, 11_092, "context must be the last request's prompt, not the turn sum 22,812");
    assert_eq!(ctx.window, 1_000_000);
    assert_eq!(ctx.percent, 1);
    assert!((s.tps().unwrap() - 200.0).abs() < 0.01, "1000 output tokens over 3s+2s = 200 tps, got {:?}", s.tps());
}

#[test]
fn claude_tps_falls_back_to_duration_api_ms_without_windows() {
    let mut s = ChatSessionState::new("c-tps-fb", AgentKind::Claude, "C:/w");
    s.set_started();
    s.apply_record(&json!({
        "type": "result", "subtype": "success",
        "usage": {"input_tokens": 84, "output_tokens": 339, "cache_read_input_tokens": 10752, "cache_creation_input_tokens": 256},
        "duration_api_ms": 6_000, "duration_ms": 8_000
    }));
    assert!((s.tps().unwrap() - 56.5).abs() < 0.01);
}

#[test]
fn pi_message_end_reports_output_tps() {
    let mut s = pi_session();
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "assistant", "content": [] }
    }));
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "hello" }
    }));
    s.apply_record(&json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "content": [{ "type": "text", "text": "hello" }],
            "usage": { "input": 10, "output": 40, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 50 },
            "durationMs": 2000
        }
    }));
    let tps = s.usage.as_ref().and_then(|u| u.tps).expect("pi tps");
    assert!((tps - 20.0).abs() < 0.01, "expected 20 tps, got {tps}");
}

#[test]
fn pi_thinking_delta_advances_speed_clock() {
    let mut s = pi_session();
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "assistant", "content": [] }
    }));
    assert!(s.speed_first_ms.is_none());
    assert!(s.speed_last_ms.is_none());
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "thinking_delta", "delta": "reasoning step" }
    }));
    assert!(
        s.speed_first_ms.is_some() && s.speed_last_ms.is_some(),
        "thinking_delta must advance the Pi speed clock"
    );
}

#[test]
fn pi_session_stats_refresh_preserves_tps_and_reaches_view() {
    let mut s = pi_session();
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "assistant", "content": [] }
    }));
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "hello" }
    }));
    s.apply_record(&json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "content": [{ "type": "text", "text": "hello" }],
            "usage": { "input": 10, "output": 40, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 50 },
            "durationMs": 2000
        }
    }));
    let tps = s.usage.as_ref().and_then(|u| u.tps).expect("pi tps");
    assert!((tps - 20.0).abs() < 0.01, "expected 20 tps, got {tps}");
    s.apply_record(&json!({
        "type": "response",
        "command": "get_session_stats",
        "success": true,
        "data": {
            "tokens": { "input": 100, "output": 40, "cacheRead": 0, "cacheWrite": 0 },
            "contextUsage": { "tokens": 140, "contextWindow": 200000, "percent": 0 }
        }
    }));
    let kept = s.usage.as_ref().and_then(|u| u.tps).expect("tps kept after stats refresh");
    assert!((kept - 20.0).abs() < 0.01);
    assert_eq!(s.tps(), Some(kept));
    let mut view = ChatState::new();
    view.set_tps(s.tps());
    assert_eq!(view.tps(), Some(kept));
}

fn seed_tps(s: &mut ChatSessionState) {
    s.observe_usage(&json!({
        "input": 10, "output": 10, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 20
    }));
    s.speed_started_ms = Some(1_000);
    s.speed_first_ms = Some(1_000);
    s.speed_last_ms = Some(2_000);
    s.speed_apply(20.0, None);
}

#[test]
fn usage_refreshes_preserve_tps_across_agents() {
    let mut pi = pi_session();
    seed_tps(&mut pi);
    pi.observe_usage(&json!({
        "input": 20, "output": 10, "cacheRead": 0, "cacheWrite": 4, "totalTokens": 34
    }));
    assert!((pi.tps().expect("pi tps") - 20.0).abs() < 0.01);

    let mut claude = ChatSessionState::new("claude-tps", AgentKind::Claude, "C:/work");
    claude.set_started();
    seed_tps(&mut claude);
    claude.apply_record(&json!({
        "type": "assistant",
        "message": { "usage": { "input_tokens": 10, "output_tokens": 0 } }
    }));
    assert!((claude.tps().expect("claude tps") - 20.0).abs() < 0.01);

    let mut codex = ChatSessionState::new("codex-tps", AgentKind::Codex, "C:/work");
    codex.set_started();
    seed_tps(&mut codex);
    codex.apply_record(&json!({
        "method": "thread/tokenUsage/updated",
        "params": { "tokenUsage": { "last": {
            "inputTokens": 10, "outputTokens": 0, "cachedInputTokens": 0, "totalTokens": 10
        } } }
    }));
    assert!((codex.tps().expect("codex tps") - 20.0).abs() < 0.01);
}

#[test]
fn tps_survives_uninitialized_usage_and_later_refresh() {
    let mut s = pi_session();
    assert!(s.tps().is_none());
    s.speed_started_ms = Some(1_000);
    s.speed_first_ms = Some(1_000);
    s.speed_last_ms = Some(2_000);
    let tps = s.speed_apply(30.0, None).expect("tps without usage");
    assert!((tps - 30.0).abs() < 0.01);
    assert!(s.usage.is_none());
    assert_eq!(s.tps(), Some(tps));

    s.observe_usage(&json!({
        "input": 10, "output": 30, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 40
    }));
    assert_eq!(s.usage.as_ref().and_then(|u| u.tps), Some(tps));

    s.apply_record(&json!({
        "type": "response",
        "command": "get_session_stats",
        "success": true,
        "data": {
            "tokens": { "input": 10, "output": 30, "cacheRead": 0, "cacheWrite": 0 },
            "contextUsage": { "tokens": 40, "contextWindow": 200000, "percent": 0 }
        }
    }));
    assert_eq!(s.usage.as_ref().and_then(|u| u.tps), Some(tps));
}

#[test]
fn pi_streaming_update_reports_live_tps_before_usage() {
    let mut s = pi_session();
    s.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "assistant", "content": [] }
    }));
    let now = ChatSessionState::now_ms_u64();
    s.speed_started_ms = Some(now.saturating_sub(1_000));
    s.speed_first_ms = Some(now.saturating_sub(1_000));
    s.speed_last_ms = Some(now.saturating_sub(1_000));
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "x".repeat(400) }
    }));
    let live = s.tps().expect("live pi tps");
    assert!(live.is_finite() && live > 0.0, "expected live tps, got {live}");
    assert!(s.usage.is_none());
    s.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "y".repeat(400) }
    }));
    assert!(s.tps().is_some_and(|v| v.is_finite() && v > 0.0));
}

#[test]
fn clearing_or_switching_sessions_clears_tps() {
    let mut pi = pi_session();
    seed_tps(&mut pi);
    assert!(pi.tps().is_some());
    pi.apply_record(&json!({
        "type": "response", "command": "new_session", "success": true, "data": {}
    }));
    assert!(pi.usage.is_none() && pi.tps().is_none());

    seed_tps(&mut pi);
    assert!(pi.tps().is_some());
    assert!(pi.run_own_command("/clear", true).is_some());
    assert!(pi.usage.is_none() && pi.tps().is_none());

    seed_tps(&mut pi);
    assert!(pi.tps().is_some());
    pi.apply_resume_target("pi-session-2", Some("C:/sessions/2.jsonl"));
    assert!(pi.usage.is_none() && pi.tps().is_none());

    let mut claude = ChatSessionState::new("claude-reset", AgentKind::Claude, "C:/work");
    claude.set_started();
    seed_tps(&mut claude);
    assert!(claude.tps().is_some());
    claude.apply_record(&json!({ "type": "system", "subtype": "conversation_reset" }));
    assert!(claude.usage.is_none() && claude.tps().is_none());

    let mut codex = ChatSessionState::new("codex-resume", AgentKind::Codex, "C:/work");
    codex.set_started();
    seed_tps(&mut codex);
    assert!(codex.tps().is_some());
    codex.resume_codex_thread("thread-2");
    assert!(codex.usage.is_none() && codex.tps().is_none());
}

#[test]
fn live_assistant_replies_record_models_with_current_session_fallback() {
    use mt_gpui_chat::model::types::ChatRowModel;
    let mut pi = pi_session();
    pi.model = Some("deepseek-flash".into());
    pi.provider = Some("deepseek".into());
    pi.apply_record(&json!({
        "type": "message_start",
        "message": { "role": "assistant", "content": [] }
    }));
    pi.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "hi" }
    }));
    assert_eq!(pi.messages[0].model.as_ref(), Some(&ChatRowModel::new(Some("deepseek"), "deepseek-flash")));
    pi.apply_record(&json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "provider": "anthropic",
            "model": "claude-sonnet-4-5",
            "content": [{ "type": "text", "text": "hi" }]
        }
    }));
    assert_eq!(pi.messages[0].model.as_ref(), Some(&ChatRowModel::new(Some("anthropic"), "claude-sonnet-4-5")));

    let mut bare = pi_session();
    bare.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "x" }
    }));
    assert_eq!(bare.messages[0].model, None);

    let mut claude = ChatSessionState::new("c-model", AgentKind::Claude, "C:/work");
    claude.set_started();
    claude.model = Some("Fable".into());
    claude.apply_record(&json!({
        "type": "stream_event",
        "event": { "type": "message_start", "message": { "id": "m1", "model": "claude-fable" } }
    }));
    claude.apply_record(&json!({
        "type": "stream_event",
        "event": { "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "ok" } }
    }));
    assert_eq!(claude.messages[0].model.as_ref(), Some(&ChatRowModel::new(Some("claude"), "claude-fable")));
    claude.apply_record(&json!({
        "type": "assistant",
        "requestedModel": "fable",
        "message": { "id": "m1", "model": "claude-fable", "content": [{ "type": "text", "text": "ok" }] }
    }));
    assert_eq!(claude.messages[0].model.as_ref(), Some(&ChatRowModel::new(Some("claude"), "fable")));

    let mut codex = ChatSessionState::new("x-model", AgentKind::Codex, "C:/work");
    codex.set_started();
    codex.model = Some("gpt-5.1-codex".into());
    codex.apply_record(&json!({
        "method": "item/agentMessage/delta",
        "params": { "itemId": "i1", "delta": "Hi" }
    }));
    assert_eq!(codex.messages.last().and_then(|m| m.model.as_ref()), Some(&ChatRowModel::new(Some("codex"), "gpt-5.1-codex")));
    codex.apply_record(&json!({
        "method": "item/completed",
        "params": { "item": { "id": "i1", "type": "agentMessage", "text": "Hi done" } }
    }));
    assert_eq!(codex.messages.last().and_then(|m| m.model.as_ref()), Some(&ChatRowModel::new(Some("codex"), "gpt-5.1-codex")));
}

#[test]
fn restored_history_keeps_explicit_models_and_falls_back_to_current_model() {
    use mt_gpui_chat::model::types::ChatRowModel;
    let mut codex = ChatSessionState::new("x-restore", AgentKind::Codex, "C:/work");
    codex.set_started();
    codex.model = Some("gpt-5.1-codex".into());
    let rollout = r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","id":"a1","content":[{"type":"text","text":"done"}]}}}"#;
    assert_eq!(codex.restore_transcript(rollout), 1);
    assert_eq!(codex.messages[0].model.as_ref(), Some(&ChatRowModel::new(Some("codex"), "gpt-5.1-codex")));

    let mut pi = pi_session();
    pi.model = Some("fallback-model".into());
    pi.restore_pi_messages(&[
        json!({"role": "assistant", "provider": "p", "model": "explicit", "content": [{"type": "text", "text": "hi"}]}),
        json!({"role": "assistant", "content": [{"type": "text", "text": "old"}]}),
    ]);
    assert_eq!(pi.messages[0].model.as_ref().map(|m| m.id.as_str()), Some("explicit"));
    assert_eq!(pi.messages[1].model.as_ref().map(|m| m.id.as_str()), Some("fallback-model"));
}

#[test]
fn compact_command_parses_case_insensitively_and_trims_instructions() {
    assert_eq!(parse_own_command("/compact"), Some(OwnCommand::Compact { instructions: None }));
    assert_eq!(parse_own_command("  /COMPACT  "), Some(OwnCommand::Compact { instructions: None }));
    assert_eq!(
        parse_own_command("  /Compact   keep auth decisions  "),
        Some(OwnCommand::Compact { instructions: Some("keep auth decisions".into()) })
    );
    assert_eq!(
        parse_own_command("/compact\tfocus on tests"),
        Some(OwnCommand::Compact { instructions: Some("focus on tests".into()) })
    );
}

#[test]
fn claude_compact_sends_normalized_prompt_handles_status_boundary_usage_and_result() {
    let mut claude = ChatSessionState::new("c-compact", AgentKind::Claude, "C:/work");
    claude.set_started();
    claude.model = Some("claude-opus-5-5[1m]".into());
    claude.observe_usage_with_window(
        &json!({ "input": 428_100.0, "output": 0.0, "cacheRead": 0.0, "cacheWrite": 0.0 }),
        Some(1_000_000),
        Some("claude-opus-5-5[1m]"),
    );
    assert_eq!(claude.usage.as_ref().map(|u| u.context as u64), Some(428_100));

    let effects = claude.run_own_command("  /COMPACT   keep auth decisions  ", true).unwrap();
    assert_eq!(
        effects,
        vec![Effect::SendPrompt {
            agent: AgentKind::Claude,
            text: "/compact keep auth decisions".into(),
        }]
    );
    assert!(claude.busy && claude.compacting);
    assert_eq!(claude.status_label(), "Compacting…");
    assert_eq!(
        claude.messages.iter().filter(|m| m.text == "Compacting conversation…").count(),
        1
    );

    // Repeating status: compacting does not duplicate the system progress notice.
    claude.apply_record(&json!({ "type": "system", "subtype": "status", "status": "compacting" }));
    assert_eq!(
        claude.messages.iter().filter(|m| m.text == "Compacting conversation…").count(),
        1
    );
    // system/init mid-compaction preserves Compacting… status.
    claude.apply_record(&json!({ "type": "system", "subtype": "init", "session_id": "sid-1" }));
    assert_eq!(claude.status_label(), "Compacting…");

    // compact_boundary reports token reduction and updates the context meter.
    claude.apply_record(&json!({
        "type": "system",
        "subtype": "compact_boundary",
        "compact_metadata": { "trigger": "manual", "pre_tokens": 428_100, "post_tokens": 32_000 }
    }));
    assert!(!claude.compacting);
    assert_eq!(claude.usage.as_ref().map(|u| u.context as u64), Some(32_000));
    assert_eq!(claude.usage.as_ref().map(|u| u.window as u64), Some(1_000_000));
    assert!(claude.messages.iter().any(|m| m.role == Role::System && m.text == "Context compacted (manual): 428.1k → 32k tokens."));

    // Trailing result with zero usage settles busy without clobbering the updated meter or duplicating notices.
    claude.apply_record(&json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "local_command": "compact",
        "usage": { "input_tokens": 0, "output_tokens": 0, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0 }
    }));
    assert!(!claude.busy && !claude.compacting);
    assert_eq!(claude.status_label(), "Idle");
    assert_eq!(claude.usage.as_ref().map(|u| u.context as u64), Some(32_000));
    assert_eq!(
        claude.messages.iter().filter(|m| m.text.starts_with("Context compacted")).count(),
        1
    );
}

#[test]
fn claude_compact_errors_surface_from_status_local_command_and_stderr() {
    let mut claude = ChatSessionState::new("c-err", AgentKind::Claude, "C:/work");
    claude.set_started();
    let _ = claude.run_own_command("/compact", true).unwrap();

    // Case 1: local_command_outcome failed on assistant + result (real empty-session response).
    claude.apply_record(&json!({
        "type": "assistant",
        "message": { "role": "assistant", "model": "<synthetic>", "content": [{ "type": "text", "text": "Error: No messages to compact" }] },
        "local_command_source": "<local-command-stderr>Error: No messages to compact</local-command-stderr>",
        "local_command_run": { "command": "compact", "args": "" },
        "local_command_outcome": { "kind": "failed" }
    }));
    claude.apply_record(&json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "local_command": "compact",
        "result": "Error: No messages to compact"
    }));
    assert!(!claude.busy && !claude.compacting);
    assert!(!claude.messages.iter().any(|m| m.role == Role::Assistant));
    let errors: Vec<&str> = claude.messages.iter().filter(|m| m.status == MessageStatus::Error).map(|m| m.text.as_str()).collect();
    assert_eq!(errors, vec!["Error: No messages to compact"]);

    // Case 2: system/status compact_result failed.
    let mut claude2 = ChatSessionState::new("c-err-2", AgentKind::Claude, "C:/work");
    claude2.set_started();
    let _ = claude2.run_own_command("/compact", true).unwrap();
    claude2.apply_record(&json!({
        "type": "system",
        "subtype": "status",
        "status": null,
        "compact_result": "failed",
        "compact_error": "context overflow"
    }));
    claude2.apply_record(&json!({ "type": "result", "subtype": "success", "is_error": false, "local_command": "compact" }));
    assert!(!claude2.busy && !claude2.compacting);
    assert!(claude2.messages.iter().any(|m| m.status == MessageStatus::Error && m.text.contains("Compacting conversation failed: context overflow")));

    // Case 3: user record carrying <local-command-stderr>.
    let mut claude3 = ChatSessionState::new("c-err-3", AgentKind::Claude, "C:/work");
    claude3.set_started();
    claude3.apply_record(&json!({
        "type": "user",
        "message": { "role": "user", "content": "<local-command-stderr>Error: Compact failed</local-command-stderr>" }
    }));
    assert!(claude3.messages.iter().any(|m| m.status == MessageStatus::Error && m.text == "Error: Compact failed"));
}

#[test]
fn claude_auto_compaction_shows_progress_and_boundary_without_manual_command() {
    let mut claude = ChatSessionState::new("c-auto", AgentKind::Claude, "C:/work");
    claude.set_started();
    claude.apply_record(&json!({ "type": "system", "subtype": "status", "status": "compacting" }));
    assert!(claude.busy && claude.compacting);
    assert_eq!(claude.status_label(), "Compacting…");
    assert!(claude.messages.iter().any(|m| m.text == "Compacting conversation…"));

    claude.apply_record(&json!({
        "type": "system",
        "subtype": "compact_boundary",
        "compact_metadata": { "trigger": "auto", "pre_tokens": 200_000, "post_tokens": 28_000 }
    }));
    assert!(!claude.compacting);
    assert_eq!(claude.usage.as_ref().map(|u| u.context as u64), Some(28_000));
    assert!(claude.messages.iter().any(|m| m.text == "Context compacted (auto): 200k → 28k tokens."));
}

#[test]
fn pi_compact_sends_rpc_tracks_busy_refreshes_stats_and_handles_failure() {
    let mut pi = pi_session();
    let effects = pi.run_own_command("/Compact keep auth", true).unwrap();
    assert_eq!(effects.len(), 1);
    let Effect::SendLine(ref raw) = effects[0] else { panic!("expected SendLine") };
    let sent: Value = serde_json::from_str(raw).unwrap();
    assert_eq!(sent["type"], "compact");
    assert_eq!(sent["customInstructions"], "keep auth");
    assert!(pi.busy && pi.compacting);
    assert_eq!(pi.status_label(), "Compacting…");
    assert!(pi.messages.iter().any(|m| m.text == "Compacting conversation…"));

    // Duplicate /compact while compacting is blocked with clear feedback.
    let dup = pi.run_own_command("/compact", true).unwrap();
    assert!(dup.is_empty());
    assert!(pi.messages.last().is_some_and(|m| m.text == "Compaction is already in progress."));

    // compaction_start does not duplicate progress notice; compaction_end updates tokens, clears busy, requests stats.
    pi.apply_record(&json!({ "type": "compaction_start", "reason": "manual" }));
    assert_eq!(pi.messages.iter().filter(|m| m.text == "Compacting conversation…").count(), 1);
    pi.apply_record(&json!({
        "type": "compaction_end",
        "reason": "manual",
        "aborted": false,
        "willRetry": false,
        "result": { "summary": "Kept auth decisions", "tokensBefore": 80_000, "estimatedTokensAfter": 12_000 }
    }));
    assert!(!pi.busy && !pi.compacting);
    assert!(pi.needs_pi_stats_refresh);
    assert_eq!(pi.usage.as_ref().map(|u| u.context as u64), Some(12_000));
    assert!(pi.messages.iter().any(|m| m.text == "Context compacted (80k → 12k tokens): Kept auth decisions"));

    // Trailing compact response requests stats refresh without duplicating the compacted message.
    let resp_effects = pi.apply_record(&json!({
        "type": "response",
        "command": "compact",
        "success": true,
        "data": { "summary": "Kept auth decisions", "tokensBefore": 80_000, "estimatedTokensAfter": 12_000 }
    }));
    assert!(resp_effects.iter().any(|e| matches!(e, Effect::SendLine(l) if l.contains("\"get_session_stats\""))));
    assert_eq!(pi.messages.iter().filter(|m| m.text.starts_with("Context compacted")).count(), 1);

    // Failure path: compaction_end errorMessage + response success=false emits a single error and clears busy.
    let _ = pi.run_own_command("/compact", true).unwrap();
    assert!(pi.busy && pi.compacting);
    pi.apply_record(&json!({
        "type": "compaction_end",
        "reason": "manual",
        "aborted": false,
        "willRetry": false,
        "errorMessage": "Compaction failed: Nothing to compact (session too small)"
    }));
    pi.apply_record(&json!({
        "type": "response",
        "command": "compact",
        "success": false,
        "error": "Nothing to compact (session too small)"
    }));
    assert!(!pi.busy && !pi.compacting);
    let err_count = pi.messages.iter().filter(|m| m.text.contains("Nothing to compact")).count();
    assert_eq!(err_count, 1);

    // Abort path: compaction_end aborted=true announces cancellation and clears busy.
    let _ = pi.run_own_command("/compact", true).unwrap();
    pi.apply_record(&json!({ "type": "compaction_end", "reason": "manual", "aborted": true, "willRetry": false }));
    assert!(!pi.busy && !pi.compacting);
    assert!(pi.messages.last().is_some_and(|m| m.text == "Compaction cancelled."));
}

#[test]
fn codex_compact_sends_rpc_handles_instructions_pending_thread_usage_and_errors() {
    // Unstarted Codex without thread explains why compact cannot run yet.
    let mut cold = ChatSessionState::new("x-cold", AgentKind::Codex, "C:/work");
    let cold_eff = cold.run_own_command("/compact", true).unwrap();
    assert!(cold_eff.is_empty());
    assert!(cold.messages.last().is_some_and(|m| m.text.contains("not started yet")));

    // Started Codex with thread handshake in flight buffers compact until thread/start answers.
    let mut x = ChatSessionState::new("x-compact", AgentKind::Codex, "C:/work");
    x.set_started();
    let req_id = x.next_codex_request("thread/start");
    let deferred = x.run_own_command("/COMPACT keep auth", true).unwrap();
    assert!(deferred.is_empty());
    assert!(x.busy && x.compacting);
    assert!(x.messages.iter().any(|m| m.text.contains("does not support custom compact instructions")));

    let flushed = x.apply_record(&json!({ "id": req_id, "result": { "thread": { "id": "th-1" } } }));
    assert_eq!(flushed.len(), 1);
    let Effect::SendLine(ref raw) = flushed[0] else { panic!("expected thread/compact/start") };
    let sent: Value = serde_json::from_str(raw).unwrap();
    assert_eq!(sent["method"], "thread/compact/start");
    assert_eq!(sent["params"]["threadId"], "th-1");

    // Live compaction turn: item/started (deduped) -> tokenUsage/updated -> item/completed -> turn/completed.
    x.apply_record(&json!({ "method": "turn/started", "params": { "threadId": "th-1", "turn": { "id": "turn-c" } } }));
    x.apply_record(&json!({
        "method": "item/started",
        "params": { "threadId": "th-1", "item": { "id": "cmp-1", "type": "contextCompaction" } }
    }));
    assert_eq!(x.messages.iter().filter(|m| m.text.starts_with("Compacting conversation…")).count(), 1);
    x.apply_record(&json!({
        "method": "thread/tokenUsage/updated",
        "params": {
            "threadId": "th-1",
            "tokenUsage": {
                "last": { "totalTokens": 5564, "inputTokens": 0, "cachedInputTokens": 0, "cacheWriteInputTokens": 0, "outputTokens": 0 },
                "modelContextWindow": 950_000
            }
        }
    }));
    assert_eq!(x.usage.as_ref().map(|u| u.context as u64), Some(5564));
    assert_eq!(x.usage.as_ref().map(|u| u.window as u64), Some(950_000));
    x.apply_record(&json!({
        "method": "item/completed",
        "params": { "threadId": "th-1", "item": { "id": "cmp-1", "type": "contextCompaction" } }
    }));
    assert!(x.messages.iter().any(|m| m.text == "Context compacted."));
    x.apply_record(&json!({
        "method": "turn/completed",
        "params": { "threadId": "th-1", "turn": { "id": "turn-c", "status": "completed" } }
    }));
    assert!(!x.busy && !x.compacting);

    // RPC error response for thread/compact/start clears busy and surfaces the error.
    let eff2 = x.run_own_command("/compact", true).unwrap();
    let Effect::SendLine(ref raw2) = eff2[0] else { panic!("expected thread/compact/start") };
    let sent2: Value = serde_json::from_str(raw2).unwrap();
    let compact_id = sent2["id"].as_u64().unwrap();
    assert!(x.busy && x.compacting);
    x.apply_record(&json!({ "id": compact_id, "error": { "code": -32000, "message": "thread busy" } }));
    assert!(!x.busy && !x.compacting);
    assert!(x.messages.iter().any(|m| m.status == MessageStatus::Error && m.text.contains("Compacting conversation failed: thread busy")));

    // Busy guard and exited guard block /compact with clear system notices.
    x.busy = true;
    let while_busy = x.run_own_command("/compact", true).unwrap();
    assert!(while_busy.is_empty());
    assert!(x.messages.last().is_some_and(|m| m.text == "Wait for this turn to finish before compacting."));

    x.on_exit(Some(0));
    let after_exit = x.run_own_command("/compact", true).unwrap();
    assert!(after_exit.is_empty());
    assert!(x.messages.last().is_some_and(|m| m.text == "This session has exited; start a new chat."));
}

#[test]
fn begin_compact_after_open_routes_all_three_agents_without_duplicate_notice() {
    let mut claude = ChatSessionState::new("c-open", AgentKind::Claude, "C:/work");
    claude.set_started();
    let eff = claude.begin_compact_after_open(Some("keep api"));
    assert_eq!(eff, vec![Effect::SendPrompt { agent: AgentKind::Claude, text: "/compact keep api".into() }]);
    assert!(claude.busy && claude.compacting);
    assert!(claude.messages.is_empty());

    let mut pi = ChatSessionState::new("p-open", AgentKind::Pi, "C:/work");
    pi.set_started();
    let eff = pi.begin_compact_after_open(None);
    assert_eq!(eff.len(), 1);
    assert!(matches!(&eff[0], Effect::SendLine(l) if l.contains("\"type\":\"compact\"")));
    assert!(pi.busy && pi.compacting);
    assert!(pi.messages.is_empty());

    let mut codex = ChatSessionState::new("x-open", AgentKind::Codex, "C:/work");
    codex.set_started();
    let eff = codex.begin_compact_after_open(None);
    assert!(eff.is_empty());
    assert!(codex.busy && codex.compacting);
    // Once thread/started arrives, pending compact flushes immediately.
    let flushed = codex.apply_record(&json!({ "method": "thread/started", "params": { "thread": { "id": "th-resumed" } } }));
    assert!(matches!(&flushed[..], [Effect::SendLine(l)] if l.contains("\"thread/compact/start\"") && l.contains("th-resumed")));
    // Legacy thread/compacted notification also announces completion once.
    codex.apply_record(&json!({ "method": "thread/compacted", "params": { "threadId": "th-resumed", "turnId": "t1" } }));
    assert_eq!(codex.messages.iter().filter(|m| m.text == "Context compacted.").count(), 1);
}

#[test]
fn compacted_tokens_preserve_prior_usage_breakdown_and_tps() {
    let mut claude = ChatSessionState::new("c-keep", AgentKind::Claude, "C:/work");
    claude.set_started();
    claude.set_usage(ChatUsage {
        context: 180_000.0,
        window: 1_000_000.0,
        percent: 18.0,
        input: 20_000.0,
        output: 4_500.0,
        cache_read: 150_000.0,
        cache_write: 10_000.0,
        tps: Some(42.5),
        cache_hit_rate: Some(83.3),
        estimated: Some(false),
    });

    claude.apply_record(&json!({
        "type": "system",
        "subtype": "compact_boundary",
        "compact_metadata": { "trigger": "manual", "pre_tokens": 180_000, "post_tokens": 35_000 }
    }));
    let u = claude.usage.as_ref().expect("usage present after compaction");
    assert_eq!(u.context as u64, 35_000);
    assert_eq!(u.window as u64, 1_000_000);
    assert_eq!(u.percent as u64, 4);
    assert_eq!(u.input, 20_000.0);
    assert_eq!(u.output, 4_500.0);
    assert_eq!(u.cache_read, 150_000.0);
    assert_eq!(u.cache_write, 10_000.0);
    assert_eq!(u.tps, Some(42.5));
    assert_eq!(u.cache_hit_rate, Some(83.3));
    assert_eq!(u.estimated, Some(false));
}

#[test]
fn codex_compaction_marks_stale_usage_estimated_until_token_usage_refreshes() {
    let mut x = ChatSessionState::new("x-est", AgentKind::Codex, "C:/work");
    x.set_started();
    x.codex_thread_id = Some("th-1".into());
    x.apply_record(&json!({
        "method": "thread/tokenUsage/updated",
        "params": {
            "threadId": "th-1",
            "tokenUsage": {
                "last": { "totalTokens": 120_000, "inputTokens": 100_000, "cachedInputTokens": 15_000, "outputTokens": 5_000 },
                "modelContextWindow": 200_000
            }
        }
    }));
    assert_eq!(x.usage.as_ref().and_then(|u| u.estimated), Some(false));

    // Compaction completes without an intervening thread/tokenUsage/updated -> usage marked estimated.
    x.apply_record(&json!({
        "method": "item/started",
        "params": { "threadId": "th-1", "item": { "id": "cmp-1", "type": "contextCompaction" } }
    }));
    x.apply_record(&json!({
        "method": "item/completed",
        "params": { "threadId": "th-1", "item": { "id": "cmp-1", "type": "contextCompaction" } }
    }));
    assert_eq!(x.usage.as_ref().and_then(|u| u.estimated), Some(true));
    assert_eq!(x.usage.as_ref().map(|u| u.context as u64), Some(120_000));

    // Subsequent thread/tokenUsage/updated refreshes context and clears estimated flag.
    x.apply_record(&json!({
        "method": "thread/tokenUsage/updated",
        "params": {
            "threadId": "th-1",
            "tokenUsage": {
                "last": { "totalTokens": 18_000, "inputTokens": 18_000, "cachedInputTokens": 0, "outputTokens": 0 },
                "modelContextWindow": 200_000
            }
        }
    }));
    assert_eq!(x.usage.as_ref().map(|u| u.context as u64), Some(18_000));
    assert_eq!(x.usage.as_ref().and_then(|u| u.estimated), Some(false));

    // When tokenUsage arrives during compaction, item/completed preserves measured (estimated=false).
    x.apply_record(&json!({
        "method": "item/started",
        "params": { "threadId": "th-1", "item": { "id": "cmp-2", "type": "contextCompaction" } }
    }));
    x.apply_record(&json!({
        "method": "thread/tokenUsage/updated",
        "params": {
            "threadId": "th-1",
            "tokenUsage": {
                "last": { "totalTokens": 9_000, "inputTokens": 9_000, "cachedInputTokens": 0, "outputTokens": 0 },
                "modelContextWindow": 200_000
            }
        }
    }));
    x.apply_record(&json!({
        "method": "item/completed",
        "params": { "threadId": "th-1", "item": { "id": "cmp-2", "type": "contextCompaction" } }
    }));
    assert_eq!(x.usage.as_ref().map(|u| u.context as u64), Some(9_000));
    assert_eq!(x.usage.as_ref().and_then(|u| u.estimated), Some(false));
}

#[test]
fn live_turns_stamp_user_time_and_attach_turn_duration() {
    let mut pi = pi_session();
    pi.echo_user("question");
    assert!(pi.messages[0].timestamp_ms.is_some_and(|ts| ts > 0));
    pi.apply_record(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "delta": "hi" }
    }));
    assert!(pi.messages.last().and_then(|m| m.timestamp_ms).is_some());
    pi.apply_record(&json!({ "type": "agent_settled", "aborted": false }));
    assert!(pi.messages[0].duration_ms.is_some());

    let mut claude = ChatSessionState::new("claude-dur", AgentKind::Claude, "C:/w");
    claude.set_started();
    claude.echo_user("question");
    claude.apply_record(&json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "duration_ms": 4200
    }));
    assert_eq!(claude.messages[0].duration_ms, Some(4200));

    let mut timed = ChatSessionState::new("claude-timed", AgentKind::Claude, "C:/w");
    timed.set_started();
    timed.echo_user("question");
    timed.apply_record(&json!({
        "type": "system",
        "subtype": "turn_duration",
        "duration_ms": 1500
    }));
    assert_eq!(timed.messages[0].duration_ms, Some(1500));

    let mut codex = ChatSessionState::new("codex-dur", AgentKind::Codex, "C:/w");
    codex.set_started();
    codex.codex_thread_id = Some("thread-1".into());
    codex.echo_user("question");
    codex.apply_record(&json!({
        "method": "turn/completed",
        "params": { "threadId": "thread-1", "turn": { "id": "t1", "status": "completed", "durationMs": 2500 } }
    }));
    assert_eq!(codex.messages[0].duration_ms, Some(2500));

    let mut raw = ChatSessionState::new("raw-dur", AgentKind::Pi, "C:/w");
    raw.set_started();
    raw.echo_user("question");
    raw.apply_record(&json!({ "type": "turn_duration", "durationMs": 3000 }));
    assert_eq!(raw.messages[0].duration_ms, Some(3000));
}

#[test]
fn turn_clock_binds_opener_and_keeps_larger_duration() {
    let mut s = pi_session();
    s.echo_user("question");
    s.messages[0].timestamp_ms = Some(1_000);
    s.live_turn_started_ms = Some(1_000);
    s.busy = true;
    s.echo_user("steer");
    let steer_index = s.messages.len() - 1;
    assert!(s.messages[steer_index].timestamp_ms.is_some_and(|ts| ts > 1_000));
    s.note_turn_duration(1_500.0);
    assert_eq!(s.messages[0].duration_ms, Some(1_500));
    assert_eq!(s.messages[steer_index].duration_ms, None);

    let now = ChatSessionState::now_ms_u64() as i64;
    s.messages[0].timestamp_ms = Some(now - 5_000);
    s.live_turn_started_ms = Some(now - 5_000);
    s.messages[0].duration_ms = Some(60_000);
    s.finish_turn_clock();
    assert_eq!(s.messages[0].duration_ms, Some(60_000));

    s.messages[0].timestamp_ms = Some(now - 5_000);
    s.live_turn_started_ms = Some(now - 5_000);
    s.messages[0].duration_ms = Some(100);
    s.finish_turn_clock();
    assert!(s.messages[0].duration_ms.is_some_and(|ms| ms >= 4_000), "{:?}", s.messages[0].duration_ms);
}

#[test]
fn history_restore_preserves_valid_clocks_when_replay_lacks_them() {
    let mut s = pi_session();
    s.echo_user("question");
    s.messages[0].timestamp_ms = Some(1234);
    s.messages[0].duration_ms = Some(5_000);
    s.restore_pi_messages(&[json!({"role":"user","content":"question"})]);
    assert_eq!(s.messages[0].timestamp_ms, Some(1234));
    assert_eq!(s.messages[0].duration_ms, Some(5_000));

    let restored = s.restore_pi_messages(&[
        json!({"role":"user","content":"next","timestamp":"2026-11-25T01:00:00.000Z"}),
        json!({"role":"assistant","content":"ok","timestamp":"2026-11-25T01:00:04.000Z","durationMs":4000}),
    ]);
    assert_eq!(restored, 2);
    assert_eq!(s.messages[0].timestamp_ms, Some(1_795_568_400_000));
    assert_eq!(s.messages[0].duration_ms, Some(4000));
}

#[test]
fn hot_checkpoint_restore_keeps_live_clocks_and_tolerates_legacy_none_stamps() {
    let mut live = pi_session();
    live.echo_user("question");
    live.messages[0].timestamp_ms = Some(1_234);
    live.messages[0].duration_ms = Some(4_200);
    let mut checkpoint = live.capture_hot_checkpoint(7, "inst".into(), 0);
    checkpoint.messages[0].timestamp_ms = None;
    checkpoint.messages[0].duration_ms = None;
    let mut restored = pi_session();
    restored.messages = live.messages.clone();
    restored.apply_hot_checkpoint(&checkpoint);
    assert_eq!(restored.messages[0].timestamp_ms, Some(1_234));
    assert_eq!(restored.messages[0].duration_ms, Some(4_200));

    let mut legacy = pi_session();
    legacy.apply_hot_checkpoint(&checkpoint);
    assert_eq!(legacy.messages[0].timestamp_ms, None);
    assert_eq!(legacy.messages[0].duration_ms, None);
}

#[test]
fn wait_busy_sets_hint_bar_without_adding_messages() {
    let mut s = pi_session();
    s.echo_user("question");
    s.busy = true;
    let before = s.messages.len();
    assert!(s.change_model(Some("p".into()), "m").is_empty());
    assert_eq!(s.messages.len(), before);
    let hint = s.hint_bar.as_ref().expect("transient hint bar");
    assert!(hint.text.contains("Wait for this turn to finish before switching models."));
    assert!(hint.action_label.is_none() && hint.action_id.is_none());
}

#[test]
fn agent_usage_paths_report_cache_hit_rate() {
    let mut claude = ChatSessionState::new("claude-hit", AgentKind::Claude, "C:/work");
    claude.set_started();
    claude.apply_record(&json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "content": [],
            "usage": {"input_tokens": 100, "output_tokens": 10, "cache_read_input_tokens": 300, "cache_creation_input_tokens": 100}
        }
    }));
    assert_eq!(claude.cache_hit_rate(), Some(60.0));

    let mut codex = ChatSessionState::new("codex-hit", AgentKind::Codex, "C:/work");
    codex.set_started();
    codex.apply_record(&json!({
        "method": "thread/tokenUsage/updated",
        "params": {"tokenUsage": {"last": {
            "inputTokens": 1000, "cachedInputTokens": 200, "cacheWriteInputTokens": 50,
            "outputTokens": 100, "totalTokens": 1300
        }}}
    }));
    assert_eq!(codex.cache_hit_rate(), Some(20.0));

    let mut pi = pi_session();
    pi.apply_record(&json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "content": [],
            "usage": {"input": 10, "output": 20, "cacheRead": 80, "cacheWrite": 10, "totalTokens": 120}
        }
    }));
    assert_eq!(pi.cache_hit_rate(), Some(80.0));
}

#[test]
fn pi_session_stats_keep_latest_turn_cache_hit_and_fallback_to_cumulative() {
    let mut live = pi_session();
    live.apply_record(&json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "content": [],
            "usage": {"input": 10, "output": 20, "cacheRead": 80, "cacheWrite": 10, "totalTokens": 120}
        }
    }));
    assert_eq!(live.cache_hit_rate(), Some(80.0));
    live.apply_record(&json!({
        "type": "response",
        "command": "get_session_stats",
        "success": true,
        "data": {
            "tokens": {"input": 1000, "output": 500, "cacheRead": 1000, "cacheWrite": 0},
            "contextUsage": {"tokens": 120, "contextWindow": 200000, "percent": 0}
        }
    }));
    assert_eq!(live.context_meter().0.tokens, 120);
    assert_eq!(live.cache_hit_rate(), Some(80.0));

    let mut restored = pi_session();
    restored.apply_record(&json!({
        "type": "response",
        "command": "get_session_stats",
        "success": true,
        "data": {
            "tokens": {"input": 1000, "output": 42, "cacheRead": 3000, "cacheWrite": 0},
            "contextUsage": {"tokens": 2000, "contextWindow": 200000, "percent": 1}
        }
    }));
    assert_eq!(restored.cache_hit_rate(), Some(75.0));
}

