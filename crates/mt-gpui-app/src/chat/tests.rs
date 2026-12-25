use super::*;
use super::workspace_sessions::{
    bot_thread_launch, chat_slot_is_persisted, fork_target_spec_from_state,
    plan_bot_thread_open, plan_tab_close, side_belongs_to_parent,
    side_panel_main_index, SlotCloseDescriptor, TabClosePlan, BotThreadProcessAction,
};
use super::workspace_actions::{resume_picker_for, resume_picker_for_bot};
use super::session_rules::{apply_state_to_launch_spec, fresh_spec};
use super::workspace_render::{bot_main_reset_bot_id, ToolbarButton, TOOLBAR_BUTTONS};

#[test]
fn visual_request_uses_tab_scope_and_falls_back_to_file_title() {
    let request = build_visual_preview_request(
        "gpui_1",
        "latency-report.html",
        "  ",
        VisualTheme::Light,
    );
    assert_eq!(request.scope, "gpui_1");
    assert_eq!(request.file, "latency-report.html");
    assert_eq!(request.title, "latency-report.html");
    assert_eq!(request.theme, VisualTheme::Light);
    assert!(request.html.is_none());
}

#[test]
fn visual_request_keeps_trimmed_title_and_theme() {
    let request = build_visual_preview_request(
        "gpui-side-1",
        "chart.html",
        "  Q1 Charts  ",
        VisualTheme::Dark,
    );
    assert_eq!(request.scope, "gpui-side-1");
    assert_eq!(request.file, "chart.html");
    assert_eq!(request.title, "Q1 Charts");
    assert_eq!(request.theme, VisualTheme::Dark);
}

#[test]
fn image_payloads_encode_per_agent_wire_shape() {
    let image = ChatImage::new("QUJD", "image/png");
    let pi: serde_json::Value =
        serde_json::from_str(&build_send_payload_with_images(AgentKind::Pi, "", std::slice::from_ref(&image))).unwrap();
    assert_eq!(pi["type"], "prompt");
    assert_eq!(pi["message"], "");
    assert_eq!(pi["images"][0]["type"], "image");
    assert_eq!(pi["images"][0]["mimeType"], "image/png");
    assert_eq!(pi["images"][0]["data"], "QUJD");
    assert_eq!(pi["streamingBehavior"], "followUp");

    let claude: serde_json::Value = serde_json::from_str(
        &build_send_payload_with_images(AgentKind::Claude, "look", &[image]),
    )
    .unwrap();
    assert_eq!(claude["type"], "user");
    assert_eq!(claude["message"]["content"][0]["type"], "text");
    assert_eq!(claude["message"]["content"][0]["text"], "look");
    assert_eq!(claude["message"]["content"][1]["type"], "image");
    assert_eq!(claude["message"]["content"][1]["source"]["type"], "base64");
    assert_eq!(claude["message"]["content"][1]["source"]["media_type"], "image/png");
}

#[test]
fn text_only_payloads_keep_scalar_content() {
    let claude: serde_json::Value = serde_json::from_str(&build_send_payload(AgentKind::Claude, "hi")).unwrap();
    assert_eq!(claude["message"]["content"], "hi");
}

fn workflow_request(session_id: Option<&str>, active_tab_id: Option<&str>) -> WorkflowStepChatOpen {
    WorkflowStepChatOpen {
        run_id: "wfr_1".into(),
        step_id: "plan".into(),
        project_id: "proj".into(),
        title: "Run — Plan".into(),
        session_id: session_id.map(str::to_string),
        agent: "pi".into(),
        cwd: "C:/work".into(),
        provider: None,
        model: Some("anthropic/claude".into()),
        effort: Some("high".into()),
        permission: "plan".into(),
        resume: session_id.is_some(),
        transcript: vec![
            WorkflowTranscriptLine { role: "user".into(), text: "do it".into() },
            WorkflowTranscriptLine { role: "assistant".into(), text: "done".into() },
            WorkflowTranscriptLine { role: "system".into(), text: "note".into() },
        ],
        active_tab_id: active_tab_id.map(str::to_string),
    }
}

#[test]
fn workflow_step_launch_seeds_transcript_and_resume_spec() {
    let request = workflow_request(Some("sess-1"), Some("wf-live"));
    let (tab_id, agent, state, spec) = workflow_step_launch(&request);
    assert_eq!(tab_id, "wf-live");
    assert_eq!(agent, AgentKind::Pi);
    assert_eq!(state.title, "Run — Plan");
    assert_eq!(state.status, "Idle");
    assert_eq!(state.provider.as_deref(), Some("anthropic"));
    assert_eq!(state.model.as_deref(), Some("claude"));
    assert_eq!(state.effort.as_deref(), Some("high"));
    assert_eq!(state.permission, ChatPermission::Plan);
    assert_eq!(state.messages.len(), 3);
    assert_eq!(state.messages[0].role, Role::User);
    assert_eq!(state.messages[0].text, "do it");
    assert_eq!(state.messages[1].role, Role::Assistant);
    assert_eq!(state.messages[2].role, Role::Assistant, "non-user lines become assistant");
    assert_eq!(state.messages[2].text, "note");
    assert_eq!(state.conversation_id.as_deref(), Some("sess-1"));
    assert!(!state.archived);
    let spec = spec.expect("resume spec");
    assert_eq!(spec.tab_id, "wf-live");
    assert_eq!(spec.session_id.as_deref(), Some("sess-1"));
    assert_eq!(spec.fresh, Some(false));
    assert_eq!(spec.model.as_deref(), Some("claude"));
    assert_eq!(spec.provider.as_deref(), Some("anthropic"));
    assert_eq!(spec.permission, None);
    assert_eq!(spec.extra_args, vec!["--thinking".to_string(), "high".to_string()]);
}

#[test]
fn workflow_step_launch_archives_when_no_session_and_derives_tab_id() {
    let request = workflow_request(None, None);
    let (tab_id, _agent, state, spec) = workflow_step_launch(&request);
    assert_eq!(tab_id, "wfview_wfr_1_plan");
    assert!(spec.is_none());
    assert!(state.archived);
    assert!(!state.started);
    assert_eq!(state.messages.len(), 3);
    assert_eq!(state.status, "Idle");
}

#[test]
fn workflow_step_launch_archives_stale_active_tab_and_invalid_resume() {
    let mut request = workflow_request(Some("legacy-wfs-session"), Some("wfstep_stale"));
    request.agent = "claude".into();
    let (tab_id, _agent, state, spec) = workflow_step_launch(&request);
    assert_eq!(tab_id, "wfstep_stale");
    assert!(spec.is_none(), "stale active tab must not bypass disk validation");
    assert!(state.archived);
}

#[test]
fn bot_activity_emits_only_on_working_or_attention_change() {
    let (event, last) = bot_activity_transition(Some("bot1"), "thread1", None, false, false);
    let event = event.expect("initial transition");
    assert_eq!(
        event,
        BotThreadActivityEvent {
            bot_id: "bot1".into(),
            session_id: "thread1".into(),
            working: false,
            attention: false,
            announce: true,
        }
    );
    assert_eq!(last, Some((false, false)));
    let (event, last) = bot_activity_transition(Some("bot1"), "thread1", last, true, false);
    assert!(event.unwrap().working);
    let (event, last2) = bot_activity_transition(Some("bot1"), "thread1", last, false, true);
    let event = event.unwrap();
    assert!(event.working && event.attention);
    let (event, _) = bot_activity_transition(Some("bot1"), "thread1", last2, false, true);
    assert!(event.is_none(), "no duplicate transition");
    let (event, last) = bot_activity_transition(None, "thread1", None, true, true);
    assert!(event.is_none());
    assert!(last.is_none());
}

#[test]
fn side_parent_is_derived_from_side_tab_id() {
    assert_eq!(
        side_parent_from_tab_id("gpui_1-side-2").as_deref(),
        Some("gpui_1")
    );
    assert!(side_parent_from_tab_id("gpui_1").is_none());
}

#[test]
fn resumable_conversation_requires_agent_shape_and_disk_state() {
    assert!(!resumable_conversation(AgentKind::Pi, "C:/work", ""));
    assert!(resumable_conversation(AgentKind::Pi, "C:/work", "session-1"));
    assert!(!resumable_conversation(AgentKind::Claude, "C:/work", "not-a-uuid"));
    assert!(!resumable_conversation(
        AgentKind::Claude,
        "C:/definitely-not-a-project",
        "11111111-1111-4111-8111-111111111111"
    ));
}

#[test]
fn live_worker_tab_attaches_to_running_process_without_restarting() {
    let session = "613b98dd-daf2-4565-bca5-e8fffb3aadf3";
    let plan = plan_bot_thread_open(
        AgentKind::Pi,
        "C:/work/wrk-d3b2e2715dbf",
        session,
        true,
        true,
        false,
    );
    assert_eq!(plan.action, BotThreadProcessAction::Open);
    assert_eq!(plan.session_id, session);
    assert!(plan.bound);
    assert_eq!(plan.history_session_id.as_deref(), Some(session));
    assert!(plan.resume_spec);
}

#[test]
fn live_worker_keeps_session_binding_before_transcript_reaches_disk() {
    let session = "11111111-1111-4111-8111-111111111111";
    let plan = plan_bot_thread_open(
        AgentKind::Claude,
        "C:/definitely-not-a-project",
        session,
        true,
        false,
        false,
    );
    assert_eq!(plan.action, BotThreadProcessAction::Open);
    assert_eq!(plan.session_id, session);
    assert!(plan.bound);
    assert_eq!(plan.history_session_id.as_deref(), Some(session));
    assert!(!plan.resume_spec);
}

#[test]
fn stale_bot_thread_slot_restarts_but_live_worker_reopens() {
    let stored = "11111111-1111-4111-8111-111111111111";
    let restart = plan_bot_thread_open(
        AgentKind::Claude,
        "C:/definitely-not-a-project",
        stored,
        false,
        true,
        false,
    );
    assert_eq!(restart.action, BotThreadProcessAction::Restart);
    assert!(!restart.bound);
    assert_ne!(restart.session_id, stored);
    assert!(restart.history_session_id.is_none());

    let pi = plan_bot_thread_open(
        AgentKind::Pi,
        "C:/work/wrk",
        "613b98dd-daf2-4565-bca5-e8fffb3aadf3",
        false,
        false,
        false,
    );
    assert_eq!(pi.action, BotThreadProcessAction::Open);
    assert_eq!(
        pi.session_id,
        "613b98dd-daf2-4565-bca5-e8fffb3aadf3"
    );
    assert!(pi.history_session_id.is_some());
    assert!(pi.resume_spec);
}

#[test]
fn smoke_mode_skips_bot_thread_process_work() {
    let plan = plan_bot_thread_open(
        AgentKind::Pi,
        "C:/work",
        "613b98dd-daf2-4565-bca5-e8fffb3aadf3",
        true,
        false,
        true,
    );
    assert_eq!(plan.action, BotThreadProcessAction::Skip);
}

#[test]
fn ledger_has_open_sends_guards_redundant_transcript_reads() {
    assert!(!ledger_has_open_sends(&json!({})));
    assert!(!ledger_has_open_sends(&json!({ "open": [] })));
    assert!(ledger_has_open_sends(&json!({ "open": [{ "id": "s1" }] })));
}

#[test]
fn composer_controls_reflect_agent_pickers() {
    let mut pi = ChatSessionState::new("t-pi", AgentKind::Pi, "C:/w");
    pi.thinking_levels = vec!["low".into(), "high".into()];
    pi.thinking_level = Some("high".into());
    let pi_ctrl = composer_controls_for(&pi);
    assert_eq!(pi_ctrl.model_label.as_deref(), Some("Default model"));
    assert_eq!(pi_ctrl.thinking_label.as_deref(), Some("Thinking: high"));
    assert!(pi_ctrl.effort_label.is_none());
    assert!(pi_ctrl.permission_label.is_none());

    let claude = ChatSessionState::new("t-cl", AgentKind::Claude, "C:/w");
    let cl_ctrl = composer_controls_for(&claude);
    assert!(cl_ctrl.thinking_label.is_none());
    assert!(cl_ctrl.effort_label.is_some());
    assert!(cl_ctrl.permission_label.is_some());
}
#[test]
fn lazy_chat_start_resumes_only_with_a_resumable_conversation() {
    assert_eq!(
        lazy_start_plan(AgentKind::Pi, "C:/work", Some("session-1")),
        LazyStartPlan::Resume("session-1".into())
    );
    assert_eq!(
        lazy_start_plan(AgentKind::Pi, "C:/work", Some("  ")),
        LazyStartPlan::Fresh
    );
    assert_eq!(
        lazy_start_plan(AgentKind::Pi, "C:/work", None),
        LazyStartPlan::Fresh
    );
    assert_eq!(
        lazy_start_plan(
            AgentKind::Claude,
            "C:/definitely-not-a-project",
            Some("11111111-1111-4111-8111-111111111111")
        ),
        LazyStartPlan::Fresh
    );
}
#[test]
fn deferred_restore_only_enables_focused_lazy_start() {
    assert!(!lazy_start_allowed(false, false, false, false, false));
    assert!(lazy_start_allowed(true, false, false, false, false));
    assert!(!lazy_start_allowed(true, true, false, false, false));
    assert!(!lazy_start_allowed(true, false, true, false, false));
    assert!(!lazy_start_allowed(true, false, false, true, false));
    assert!(!lazy_start_allowed(true, false, false, false, true));
}

#[test]
fn workflow_step_archived_session_keeps_history_restore_id() {
    let mut request = workflow_request(
        Some("11111111-1111-4111-8111-111111111111"),
        None,
    );
    request.resume = false;
    let (tab_id, _agent, state, spec) = workflow_step_launch(&request);
    assert_eq!(tab_id, "wfview_wfr_1_plan");
    assert!(spec.is_none());
    assert!(state.archived);
    assert_eq!(
        state.conversation_id.as_deref(),
        Some("11111111-1111-4111-8111-111111111111")
    );
    assert!(!workflow_step_live_tab(&request));
    let request = workflow_request(None, Some("wf-not-running"));
    assert!(!workflow_step_live_tab(&request));
}

#[test]
fn side_chat_picker_stays_visible_while_its_panel_is_open() {
    use super::workspace_render::picker_tab_visible;
    assert!(picker_tab_visible(Some("side-1"), Some("main"), Some("side-1")));
    assert!(picker_tab_visible(Some("side-1"), Some("side-1"), None));
    assert!(!picker_tab_visible(Some("side-1"), Some("main"), None));
    assert!(picker_tab_visible(None, Some("main"), None));
}

#[test]
fn picker_toggle_takes_priority_over_deferred_dismissal_cleanup() {
    use super::workspace_events::{apply_picker_toggle, PickerToggle};
    use super::workspace_render::clear_dismissed_popup_flags;
    let mut picker = Some(PickerMenu::Model);
    let mut anchor = Some((12, 40));
    let mut picker_tab = Some("main".to_string());
    let mut cap_open = true;
    let mut cap_anchor = Some((8, 8));
    let mut cap_tab = Some("main".to_string());
    let mut dismissed_picker = Some((PickerMenu::Model, "main".to_string()));
    let mut dismissed_cap = None;
    // Outside mouse-down stored the dismissal; OpenPicker must consume it and
    // close instead of reopening the same menu.
    apply_picker_toggle(&mut PickerToggle {
        picker: &mut picker,
        picker_anchor: &mut anchor,
        picker_tab_id: &mut picker_tab,
        cap_open: &mut cap_open,
        cap_anchor: &mut cap_anchor,
        cap_tab_id: &mut cap_tab,
        dismissed_picker: &mut dismissed_picker,
        target: PickerMenu::Model,
        tab_id: "main",
        x: 12,
        y: 40,
    });
    assert_eq!(picker, None);
    assert!(dismissed_picker.is_none());
    // The deferred mouse-up cleanup then sees nothing to clear.
    assert!(!clear_dismissed_popup_flags(&mut dismissed_picker, &mut dismissed_cap));
    // A second click opens normally.
    apply_picker_toggle(&mut PickerToggle {
        picker: &mut picker,
        picker_anchor: &mut anchor,
        picker_tab_id: &mut picker_tab,
        cap_open: &mut cap_open,
        cap_anchor: &mut cap_anchor,
        cap_tab_id: &mut cap_tab,
        dismissed_picker: &mut dismissed_picker,
        target: PickerMenu::Model,
        tab_id: "main",
        x: 12,
        y: 40,
    });
    assert_eq!(picker, Some(PickerMenu::Model));
}

#[test]
fn escape_dismisses_picker_and_capability_popups() {
    let mut picker = Some(PickerMenu::Model);
    let mut picker_anchor = Some((1, 2));
    let mut picker_tab = Some("main".to_string());
    let mut cap_open = true;
    let mut cap_anchor = Some((3, 4));
    let mut cap_tab = Some("main".to_string());
    let mut dismissed_picker = Some((PickerMenu::Effort, "main".to_string()));
    let mut dismissed_cap = Some("main".to_string());
    let cleared = {
        let mut popups = TransientPopups {
            picker: &mut picker,
            picker_anchor: &mut picker_anchor,
            picker_tab_id: &mut picker_tab,
            cap_open: &mut cap_open,
            cap_anchor: &mut cap_anchor,
            cap_tab_id: &mut cap_tab,
            dismissed_picker: &mut dismissed_picker,
            dismissed_cap: &mut dismissed_cap,
        };
        clear_transient_popups(&mut popups)
    };
    assert!(cleared);
    assert!(picker.is_none() && picker_anchor.is_none() && picker_tab.is_none());
    assert!(!cap_open && cap_anchor.is_none() && cap_tab.is_none());
    assert!(dismissed_picker.is_none() && dismissed_cap.is_none());
    let cleared_again = {
        let mut popups = TransientPopups {
            picker: &mut picker,
            picker_anchor: &mut picker_anchor,
            picker_tab_id: &mut picker_tab,
            cap_open: &mut cap_open,
            cap_anchor: &mut cap_anchor,
            cap_tab_id: &mut cap_tab,
            dismissed_picker: &mut dismissed_picker,
            dismissed_cap: &mut dismissed_cap,
        };
        clear_transient_popups(&mut popups)
    };
    assert!(!cleared_again);
}

#[test]
fn startup_card_reports_agent_version_model_and_pi_resources() {
    let mut state = ChatSessionState::new("s1", AgentKind::Pi, "/work/repo");
    assert!(startup_card_for_session(&state).is_none());
    state.set_started();
    state.agent_status = Some(mt_core::agents::AgentStatus {
        version: "1.10.0".into(),
        ..Default::default()
    });
    state.model = Some("deepseek-flash".into());
    state.models = vec![ModelChoice {
        provider: "deepseek".into(),
        id: "deepseek-flash".into(),
        name: "DeepSeek Flash".into(),
        context_window: None,
        effort_levels: None,
    }];
    state.apply_resources(&serde_json::json!({
        "cwd": "/work/repo",
        "home": "/home/me",
        "context": ["/work/repo/AGENTS.md"],
        "skills": ["review"],
        "prompts": [],
        "extensions": [],
        "mcpServers": []
    }));
    let card = startup_card_for_session(&state).expect("started session has card");
    assert_eq!(card.title(), "Pi v1.10.0 ready");
    assert_eq!(card.model.as_deref(), Some("DeepSeek Flash"));
    assert_eq!(card.groups_summary().as_deref(), Some("Context 1 · Skills 1"));
    assert!(card.updates.is_empty());
}

#[test]
fn side_panel_main_index_stays_on_active_main_or_navigates_to_side_parent() {
    let sessions = [
        (false, None, "gpui_1"),
        (false, None, "gpui_2"),
        (true, Some("gpui_2"), "gpui_2-side-1"),
    ];
    assert_eq!(side_panel_main_index(1, &sessions), 1);
    assert_eq!(side_panel_main_index(2, &sessions), 1);
    let derived_parent = [
        (false, None, "gpui_1"),
        (false, None, "gpui_2"),
        (true, None, "gpui_2-side-3"),
    ];
    assert_eq!(side_panel_main_index(2, &derived_parent), 1);
    assert_eq!(side_panel_main_index(0, &[]), 0);
}

#[test]
fn side_parent_matching_uses_parent_id_and_tab_suffix() {
    assert!(side_belongs_to_parent(
        "gpui_2",
        Some("gpui_2"),
        "gpui_2-side-1",
        1
    ));
    assert!(side_belongs_to_parent("gpui_2", None, "gpui_2-side-3", 3));
    assert!(!side_belongs_to_parent(
        "gpui_1",
        Some("gpui_2"),
        "gpui_2-side-1",
        1
    ));
}

#[test]
fn resume_sessions_for_lists_claude_transcripts_in_directory() {
    let mut home = std::env::temp_dir();
    home.push(format!("mt-resume-home-{}-{}", std::process::id(), 1));
    let _ = std::fs::remove_dir_all(&home);
    let cwd_dir = home.join("work");
    std::fs::create_dir_all(&cwd_dir).unwrap();
    let cwd = cwd_dir.to_string_lossy().to_string();
    let home_text = home.to_string_lossy().to_string();
    let id = "33333333-3333-4333-8333-333333333333";
    let path = mt_core::agent_session::transcript_path_for(&home_text, &cwd, id).unwrap();
    std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
    let lines = [
        serde_json::json!({"type":"user","uuid":"u1","message":{"role":"user","content":"resume me"}}),
        serde_json::json!({"type":"assistant","uuid":"a1","message":{"role":"assistant","content":[{"type":"text","text":"ok"}]}}),
    ]
    .iter()
    .map(|v| v.to_string())
    .collect::<Vec<_>>()
    .join("\n");
    std::fs::write(&path, format!("{lines}\n")).unwrap();
    let sessions = session_rules::resume_sessions_for(AgentKind::Claude, &cwd, &home_text);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, id);
    assert_eq!(sessions[0].title, "resume me");
    let _ = std::fs::remove_dir_all(&home);
}

fn resume_state(agent: AgentKind) -> ChatSessionState {
    let mut state = ChatSessionState::new("tab1", agent, "C:/work");
    state.set_started();
    state
}

fn resume_lines(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::SendLine(line) => Some(line.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn resume_target_clears_transcript_and_builds_resume_spec() {
    let mut state = resume_state(AgentKind::Claude);
    state.conversation_id = Some("11111111-1111-4111-8111-111111111111".into());
    state
        .messages
        .push(ChatMessage::new(Role::User, "old prompt"));
    state.add_system("Use the chat session tabs to switch sessions.");
    let target = "22222222-2222-4222-8222-222222222222";
    state.apply_resume_target(target, None);
    assert_eq!(state.conversation_id.as_deref(), Some(target));
    assert!(state.messages.is_empty());
    assert!(state.pending_history_replay);
    let spec = state.restart_spec("tab1", Some(target));
    assert_eq!(spec.agent.as_deref(), Some("claude"));
    assert_eq!(spec.session_id.as_deref(), Some(target));
    assert_eq!(spec.fresh, Some(false));
}

#[test]
fn pi_resume_switches_live_session_without_rewind_notice() {
    let mut state = resume_state(AgentKind::Pi);
    state.conversation_id = Some("old-id".into());
    state.session_file = Some("/tmp/old.jsonl".into());
    state
        .messages
        .push(ChatMessage::new(Role::User, "old prompt"));
    let effects = state.resume_pi_session("new-id", "/tmp/new.jsonl");
    let lines = resume_lines(&effects);
    assert_eq!(lines.len(), 1);
    let request: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(request["type"], "switch_session");
    assert_eq!(request["sessionPath"], "/tmp/new.jsonl");
    assert_eq!(
        state.messages.len(),
        1,
        "live switch only clears after the agent confirms"
    );
    let request_id = request["id"].as_str().unwrap();
    let answer = state.apply_pi_response(&json!({
        "type": "response",
        "id": request_id,
        "command": "switch_session",
        "success": true,
        "data": {}
    }));
    assert_eq!(state.conversation_id.as_deref(), Some("new-id"));
    assert_eq!(state.session_file.as_deref(), Some("/tmp/new.jsonl"));
    assert!(state.messages.is_empty());
    assert!(state.pending_history_replay);
    assert!(!state
        .messages
        .iter()
        .any(|m| m.text.contains("Rewound to before this message")));
    let answer_lines = resume_lines(&answer);
    assert!(answer_lines.iter().any(|line| line.contains("get_state")));
    assert!(answer_lines
        .iter()
        .any(|line| line.contains("get_session_stats")));
}

#[test]
fn pi_handshake_requests_and_applies_available_models_without_clearing_on_empty() {
    let mut state = resume_state(AgentKind::Pi);
    let handshake = resume_lines(&state.pi_handshake_requests());
    assert!(handshake.iter().any(|line| line.contains("\"get_available_models\"")));

    let effects = state.apply_pi_response(&json!({
        "type": "response",
        "command": "get_available_models",
        "success": true,
        "data": {
            "models": [{
                "provider": "codemaker",
                "id": "deepseek-flash",
                "name": "DeepSeek Flash",
                "contextWindow": 1000000
            }]
        }
    }));
    assert!(effects.is_empty());
    assert_eq!(state.models.len(), 1);
    assert_eq!(state.models[0].provider, "codemaker");
    assert_eq!(state.models[0].id, "deepseek-flash");
    assert_eq!(state.models[0].context_window, Some(1000000));

    let _ = state.apply_pi_response(&json!({
        "type": "response",
        "command": "get_available_models",
        "success": true,
        "data": { "models": [] }
    }));
    assert_eq!(state.models.len(), 1);

    let _ = state.apply_pi_response(&json!({
        "type": "response",
        "command": "get_available_models",
        "success": false,
        "error": "Unknown command"
    }));
    assert_eq!(state.models.len(), 1);
    assert!(!state.messages.iter().any(|m| m.text.contains("Request failed")));
}

#[test]
fn codex_live_resume_replays_turns_from_thread_resume() {
    let mut state = resume_state(AgentKind::Codex);
    state.conversation_id = Some("old-thread".into());
    state
        .messages
        .push(ChatMessage::new(Role::User, "old prompt"));
    let target = "11111111-1111-4111-8111-111111111111";
    let effects = state.resume_codex_thread(target);
    assert!(state.messages.is_empty());
    let lines = resume_lines(&effects);
    assert_eq!(lines.len(), 1);
    let request: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(request["method"], "thread/resume");
    assert_eq!(request["params"]["threadId"], target);
    assert_eq!(request["params"]["excludeTurns"], false);
    let request_id = request["id"].as_u64().unwrap();
    state.apply_codex_response(&json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "result": {
            "thread": {
                "id": target,
                "turns": [
                    {
                        "id": "turn-1",
                        "status": "completed",
                        "startedAt": 1_700_000_000,
                        "completedAt": 1_700_000_002,
                        "items": [
                            {
                                "id": "u1",
                                "type": "userMessage",
                                "content": [{"type": "text", "text": "earlier question"}]
                            },
                            {
                                "id": "a1",
                                "type": "agentMessage",
                                "text": "earlier answer"
                            }
                        ]
                    }
                ]
            }
        }
    }));
    assert_eq!(state.codex_thread_id.as_deref(), Some(target));
    assert_eq!(state.conversation_id.as_deref(), Some(target));
    assert!(state
        .messages
        .iter()
        .any(|m| m.role == Role::User && m.text.contains("earlier question")));
    assert!(state
        .messages
        .iter()
        .any(|m| m.role == Role::Assistant && m.text.contains("earlier answer")));
}

#[test]
fn resume_selected_history_updates_tab_and_persisted_title_for_all_agents() {
    let old_title = "unslop skill 全局安装与手动触发";
    let cases = [
        (AgentKind::Claude, "话说这里的works with是什么意思"),
        (AgentKind::Pi, "话说这里的works with是什么意思"),
        (AgentKind::Codex, "恢复历史会话标题"),
    ];
    for (agent, target_title) in cases {
        let mut state = resume_state(agent);
        state.title = old_title.to_string();
        state.title_auto = Some(true);
        state.conversation_id = Some("old-conversation".into());
        state
            .messages
            .push(ChatMessage::new(Role::User, "old prompt"));
        assert!(state.apply_resume_title(Some(target_title)));
        match agent {
            AgentKind::Claude => {
                state.apply_resume_target("22222222-2222-4222-8222-222222222222", None);
                assert_eq!(
                    state.apply_loaded_history(vec![ChatMessage::new(
                        Role::User,
                        "earlier question"
                    )]),
                    1
                );
            }
            AgentKind::Pi => {
                let effects = state.resume_pi_session("new-pi-session", "/tmp/new-pi.jsonl");
                let line = resume_lines(&effects).remove(0);
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                let _ = state.apply_pi_response(&json!({
                    "type": "response",
                    "id": request["id"],
                    "command": "switch_session",
                    "success": true,
                    "data": {}
                }));
            }
            AgentKind::Codex => {
                let target = "11111111-1111-4111-8111-111111111111";
                let effects = state.resume_codex_thread(target);
                let line = resume_lines(&effects).remove(0);
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                let _ = state.apply_codex_response(&json!({
                    "jsonrpc": "2.0",
                    "id": request["id"],
                    "result": {
                        "thread": {
                            "id": target,
                            "turns": [{
                                "id": "turn-1",
                                "status": "completed",
                                "items": [{
                                    "id": "u1",
                                    "type": "userMessage",
                                    "content": [{"type": "text", "text": "earlier question"}]
                                }]
                            }]
                        }
                    }
                }));
            }
        }
        assert_eq!(state.header_title(), target_title);
        assert_eq!(state.title, target_title);
        assert_eq!(state.title_auto, Some(true));
        let persisted = state.to_persisted();
        assert_eq!(persisted.title, target_title);
        assert_eq!(persisted.title_auto, Some(true));
    }

    // A hand-renamed session also adopts the picked history title and resets
    // title_auto so subsequent agent-reported names can refine it.
    let mut manual = resume_state(AgentKind::Claude);
    manual.title = "旧的自定义标题".into();
    manual.title_auto = Some(false);
    assert!(manual.apply_resume_title(Some("新历史会话标题")));
    assert_eq!(manual.title, "新历史会话标题");
    assert_eq!(manual.title_auto, Some(true));
    manual.apply_claude_system(&json!({
        "subtype": "session_title_changed",
        "title": "Claude 更准确标题"
    }));
    assert_eq!(manual.title, "Claude 更准确标题");
}

#[test]
fn resumed_title_can_be_refined_by_agent_session_info() {
    let mut pi = resume_state(AgentKind::Pi);
    pi.title = "旧标题".into();
    pi.title_auto = Some(false);
    pi.apply_resume_title(Some("历史标题"));
    pi.apply_record(&json!({"type": "session_info_changed", "name": "Pi 更准确标题"}));
    assert_eq!(pi.title, "Pi 更准确标题");
    assert_eq!(pi.title_auto, Some(true));

    let mut claude = resume_state(AgentKind::Claude);
    claude.title = "旧标题".into();
    claude.title_auto = Some(false);
    claude.apply_resume_title(Some("历史标题"));
    claude.apply_claude_system(&json!({
        "subtype": "session_title_changed",
        "title": "Claude 更准确标题"
    }));
    assert_eq!(claude.title, "Claude 更准确标题");

    let mut codex = resume_state(AgentKind::Codex);
    codex.title = "旧标题".into();
    codex.title_auto = Some(false);
    codex.apply_resume_title(Some("历史标题"));
    codex.apply_record(&json!({
        "method": "thread/name/updated",
        "params": {"threadName": "Codex 更准确标题"}
    }));
    assert_eq!(codex.title, "Codex 更准确标题");
}

#[test]
fn resume_title_clips_long_chinese_at_unicode_boundaries() {
    let mut state = resume_state(AgentKind::Claude);
    state.title = "旧标题".into();
    state.title_auto = Some(true);
    let long = format!("{} tail", "中文历史会话标题".repeat(30));
    assert!(long.chars().count() > 120);
    assert!(state.apply_resume_title(Some(&long)));
    assert_eq!(state.title.chars().count(), 120);
    assert!(state.title.ends_with('…'));
    assert_eq!(
        state.title.chars().take(119).collect::<String>(),
        long.chars().take(119).collect::<String>()
    );
    assert_eq!(state.to_persisted().title, state.title);
    assert!(!state.header_title().is_empty());

    state.apply_resume_title(Some("   \n\t "));
    assert_eq!(state.title, "Chat");
    assert_eq!(state.header_title(), "Chat");
    assert!(!state.to_persisted().title.is_empty());
}

#[test]
fn resume_title_keeps_fixed_bot_main_thread_locked() {
    let mut main = resume_state(AgentKind::Pi);
    main.bot_id = Some("bot_alpha".into());
    main.title = "Main".into();
    main.title_auto = Some(false);
    assert!(main.is_fixed_main());
    assert!(!main.apply_resume_title(Some("另一条历史会话")));
    assert_eq!(main.title, "Main");
    assert_eq!(main.title_auto, Some(false));
    assert_eq!(main.to_persisted().title, "Main");
    main.apply_record(&json!({"type": "session_info_changed", "name": "自动改名尝试"}));
    assert_eq!(main.title, "Main");
    assert_eq!(main.title_auto, Some(false));

    // A non-Main bot chat still adopts the picked history title.
    let mut bot_chat = resume_state(AgentKind::Claude);
    bot_chat.bot_id = Some("bot_alpha".into());
    bot_chat.title = "旧会话".into();
    bot_chat.title_auto = Some(false);
    assert!(!bot_chat.is_fixed_main());
    assert!(bot_chat.apply_resume_title(Some("新历史会话")));
    assert_eq!(bot_chat.title, "新历史会话");
    assert_eq!(bot_chat.title_auto, Some(true));
    assert_eq!(bot_chat.to_persisted().title, "新历史会话");
}

#[test]
fn pi_chat_auto_title_seeds_from_first_prompt_and_refines_from_agent_events() {
    // Fresh `+` -> Pi chat starts with agent label "Pi" and unnamed title_auto = None.
    let mut state = resume_state(AgentKind::Pi);
    state.apply_persisted(&PersistedChatSession {
        id: "s_pi_fresh".into(),
        agent: "pi".into(),
        title: "Pi".into(),
        title_auto: None,
        cwd: "G:/Projects/MahjongAI".into(),
        surface: Some("chat".into()),
        ..Default::default()
    });
    // Leading slash commands do not produce a bogus title.
    state.echo_user("/compact");
    assert_eq!(state.title, "Pi");
    assert_eq!(state.title_auto, None);

    // First real prompt immediately seeds a fallback title.
    state.echo_user("测试一下，你好");
    assert_eq!(state.title, "测试一下，你好");
    assert_eq!(state.header_title(), "测试一下，你好");
    assert_eq!(state.title_auto, Some(true));

    // A later turn prompt must not overwrite the seeded auto title.
    state.echo_user("诶，pi的标题没有更新");
    assert_eq!(state.title, "测试一下，你好");

    // Pi's `session_info_changed` refines the auto title and persists cleanly.
    state.apply_record(&json!({"type": "session_info_changed", "name": "会话测试"}));
    assert_eq!(state.title, "会话测试");
    assert_eq!(state.header_title(), "会话测试");
    assert_eq!(state.title_auto, Some(true));
    let persisted = state.to_persisted();
    assert_eq!(persisted.title, "会话测试");
    assert_eq!(persisted.title_auto, Some(true));

    // Pi's `get_state` response also adopts `sessionName` for auto-titled sessions.
    let _ = state.apply_pi_response(&json!({
        "type": "response",
        "command": "get_state",
        "success": true,
        "data": { "sessionId": "pi-conv-1", "sessionName": "麻将 AI 对话测试" }
    }));
    assert_eq!(state.title, "麻将 AI 对话测试");
    assert_eq!(state.title_auto, Some(true));

    // Legacy v1.0.9 Pi chats persisted with `title: "Pi", title_auto: Some(true)` heal on next prompt.
    let mut legacy = resume_state(AgentKind::Pi);
    legacy.apply_persisted(&PersistedChatSession {
        id: "s_pi_legacy".into(),
        agent: "pi".into(),
        title: "Pi".into(),
        title_auto: Some(true),
        cwd: "G:/Projects/MahjongAI".into(),
        surface: Some("chat".into()),
        ..Default::default()
    });
    legacy.echo_user("排查渲染管线卡顿");
    assert_eq!(legacy.title, "排查渲染管线卡顿");
    assert_eq!(legacy.title_auto, Some(true));
}

#[test]
fn pi_chat_title_respects_manual_rename_and_bot_main_lock() {
    // Hand-renamed Pi chat is never overwritten by prompts, session_info_changed, or get_state.
    let mut manual = resume_state(AgentKind::Pi);
    manual.rename("自定义标题");
    assert_eq!(manual.title_auto, Some(false));
    manual.echo_user("测试一下，你好");
    manual.apply_record(&json!({"type": "session_info_changed", "name": "自动标题"}));
    let _ = manual.apply_pi_response(&json!({
        "type": "response",
        "command": "get_state",
        "success": true,
        "data": { "sessionId": "pi-conv-2", "sessionName": "状态标题" }
    }));
    assert_eq!(manual.title, "自定义标题");
    assert_eq!(manual.title_auto, Some(false));

    // Even if the user explicitly renamed a Pi session to "Pi", title_auto == Some(false) keeps it locked.
    manual.rename("Pi");
    manual.echo_user("不要覆盖手动名字");
    assert_eq!(manual.title, "Pi");
    assert_eq!(manual.title_auto, Some(false));

    // Bot Main coordinator thread stays "Main" across prompts, session_info_changed, and get_state.
    let mut main = resume_state(AgentKind::Pi);
    main.bot_id = Some("bot_alpha".into());
    main.title = "Main".into();
    main.title_auto = Some(false);
    main.echo_user("今天安排什么任务");
    main.apply_record(&json!({"type": "session_info_changed", "name": "任务安排"}));
    let _ = main.apply_pi_response(&json!({
        "type": "response",
        "command": "get_state",
        "success": true,
        "data": { "sessionId": "pi-main-1", "sessionName": "状态改名" }
    }));
    assert_eq!(main.title, "Main");
    assert_eq!(main.title_auto, Some(false));
}


#[test]
fn toolbar_keeps_session_actions_plus_history() {
    assert_eq!(
        TOOLBAR_BUTTONS,
        [
            ToolbarButton::Find,
            ToolbarButton::History,
            ToolbarButton::Review,
            ToolbarButton::SideChat,
            ToolbarButton::Capabilities,
            ToolbarButton::PptxReviewer,
            ToolbarButton::Continue,
        ]
    );
    // The trim dropped the message-queue, Pi-resource, and background-workers
    // panels; none is reachable from the bar any more.
    assert!(TOOLBAR_BUTTONS.iter().all(|button| !matches!(
        button.panel(),
        Some(SidePanel::Queue) | Some(SidePanel::Resources)
    )));
    assert!(TOOLBAR_BUTTONS.iter().all(|button| {
        button.icon() != IconName::Bot && !button.tooltip().to_lowercase().contains("worker")
    }));
    // Verify remaining toolbar buttons keep their expected order, ids, icons, tooltips, and panels.
    assert_eq!(ToolbarButton::Find.id(), "chat-find-open");
    assert_eq!(ToolbarButton::Find.icon(), IconName::Search);
    assert_eq!(ToolbarButton::Find.tooltip(), "Find in chat (Ctrl+F)");
    assert_eq!(ToolbarButton::Find.panel(), None);
    // The history button is the `/resume` entry point.
    assert_eq!(ToolbarButton::History.id(), "chat-history");
    assert_eq!(ToolbarButton::History.icon(), IconName::Clock);
    assert_eq!(ToolbarButton::History.tooltip(), "Resume a past session");
    assert_eq!(ToolbarButton::History.panel(), None);
    // The review button opens the shared git review surface for the active project chat.
    assert_eq!(ToolbarButton::Review.id(), "chat-review");
    assert_eq!(ToolbarButton::Review.icon(), IconName::GitPullRequest);
    assert_eq!(ToolbarButton::Review.tooltip(), "Review git changes");
    assert_eq!(ToolbarButton::Review.panel(), None);
    // Side chat remains the only toolbar button bound to a side panel.
    assert_eq!(ToolbarButton::SideChat.id(), "chat-panel-Side");
    assert_eq!(ToolbarButton::SideChat.icon(), IconName::PanelRight);
    assert_eq!(ToolbarButton::SideChat.tooltip(), "Side chat");
    assert_eq!(ToolbarButton::SideChat.panel(), Some(SidePanel::Side));
    // MCP and skills share one entry: the capability pill, which opens the
    // merged panel instead of a side panel of its own.
    assert_eq!(
        TOOLBAR_BUTTONS
            .iter()
            .filter(|button| button.tooltip().to_lowercase().contains("mcp"))
            .count(),
        1
    );
    assert_eq!(
        ToolbarButton::Capabilities.tooltip(),
        "MCP servers and skills"
    );
    assert_eq!(ToolbarButton::Capabilities.panel(), None);
    // The presentation reviewer button is gated by the plugin setting.
    assert_eq!(ToolbarButton::PptxReviewer.id(), "chat-pptx-reviewer");
    assert_eq!(ToolbarButton::PptxReviewer.icon(), IconName::FileText);
    assert_eq!(
        ToolbarButton::PptxReviewer.tooltip(),
        "Review presentation (Ctrl+Shift+O)"
    );
    assert_eq!(ToolbarButton::PptxReviewer.panel(), None);
    assert_eq!(ToolbarButton::Continue.id(), "chat-continue");
    assert_eq!(ToolbarButton::Continue.icon(), IconName::CornerUpRight);
    assert_eq!(ToolbarButton::Continue.tooltip(), "Continue in a new session…");
    assert_eq!(ToolbarButton::Continue.panel(), None);
}


#[test]
fn merged_mcp_panel_filters_its_server_rows() {
    use mt_gpui_chat::model::capabilities_panel::filter_panel_servers;
    use mt_gpui_chat::model::mcp_panel::{McpPanelServer, McpPanelStatus};
    let server = |name: &str, status, error: Option<&str>| McpPanelServer {
        name: name.to_string(),
        status,
        source: None,
        tool_count: None,
        error: error.map(str::to_string),
        can_sign_in: false,
        can_reconnect: false,
        can_toggle: false,
        enabled: true,
    };
    let servers = vec![
        server("docs", McpPanelStatus::Connected, None),
        server("browser", McpPanelStatus::Failed, Some("spawn failed")),
    ];
    let names = |query: &str| {
        filter_panel_servers(query, &servers)
            .iter()
            .map(|row| row.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(""), vec!["docs", "browser"]);
    assert_eq!(names("  "), vec!["docs", "browser"]);
    assert_eq!(names("DOC"), vec!["docs"]);
    assert_eq!(names("failed"), vec!["browser"]);
    assert_eq!(names("spawn"), vec!["browser"]);
    assert!(names("nothing").is_empty());
}

#[test]
fn one_filter_narrows_both_the_panel_rows_and_the_skills() {
    use mt_gpui_chat::model::capabilities::{
        filter_capabilities, ChatMcpServerInfo, ChatMcpServerStatus, ChatSkillInfo,
    };
    use mt_gpui_chat::model::capabilities_panel::filter_panel_servers;
    use mt_gpui_chat::model::mcp_panel::{McpPanelServer, McpPanelStatus};

    let panel_rows = vec![
        McpPanelServer {
            name: "tracy-mcp-profiler".to_string(),
            status: McpPanelStatus::Connected,
            source: Some("local".to_string()),
            tool_count: Some(28),
            error: None,
            can_sign_in: false,
            can_reconnect: true,
            can_toggle: true,
            enabled: true,
        },
        McpPanelServer {
            name: "vsdebug".to_string(),
            status: McpPanelStatus::NeedsAuth,
            source: None,
            tool_count: None,
            error: None,
            can_sign_in: true,
            can_reconnect: true,
            can_toggle: true,
            enabled: true,
        },
    ];
    let reported = vec![
        ChatMcpServerInfo::new("tracy-mcp-profiler", ChatMcpServerStatus::Connected),
        ChatMcpServerInfo::new("vsdebug", ChatMcpServerStatus::AuthRequired),
    ];
    let skills = vec![
        ChatSkillInfo {
            name: "code-simplifier".into(),
            description: Some("Simplify the current diff".into()),
            scope: None,
        },
        ChatSkillInfo {
            name: "commit-work".into(),
            description: None,
            scope: None,
        },
    ];

    // An empty filter shows everything on both sides.
    let (all_reported, all_skills) = filter_capabilities("", &reported, &skills);
    assert_eq!(all_reported.len(), 2);
    assert_eq!(all_skills.len(), 2);
    assert_eq!(filter_panel_servers("", &panel_rows).len(), 2);

    // One query narrows the live rows and the skill list together.
    let visible = filter_panel_servers("tracy", &panel_rows);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].name, "tracy-mcp-profiler");
    let (_, narrowed_skills) = filter_capabilities("tracy", &reported, &skills);
    assert!(narrowed_skills.is_empty());

    let (_, commit) = filter_capabilities("commit", &reported, &skills);
    assert_eq!(commit.len(), 1);
    assert_eq!(commit[0].name, "commit-work");
    assert!(filter_panel_servers("commit", &panel_rows).is_empty());

    // A status word reaches the panel rows even though it names no server.
    assert_eq!(filter_panel_servers("sign-in", &panel_rows).len(), 1);
}

#[test]
fn history_button_picker_lists_the_active_tab_folder_sessions() {
    let mut home = std::env::temp_dir();
    home.push(format!("mt-history-home-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let cwd_dir = home.join("work");
    std::fs::create_dir_all(&cwd_dir).unwrap();
    let cwd = cwd_dir.to_string_lossy().to_string();
    let home_text = home.to_string_lossy().to_string();
    let id = "44444444-4444-4444-8444-444444444444";
    let path = mt_core::agent_session::transcript_path_for(&home_text, &cwd, id).unwrap();
    std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
    let lines = [
        serde_json::json!({"type":"user","uuid":"u1","message":{"role":"user","content":"earlier chat"}}),
        serde_json::json!({"type":"assistant","uuid":"a1","message":{"role":"assistant","content":[{"type":"text","text":"ok"}]}}),
    ]
    .iter()
    .map(|v| v.to_string())
    .collect::<Vec<_>>()
    .join("\n");
    std::fs::write(&path, format!("{lines}\n")).unwrap();

    let mut state = ChatSessionState::new("gpui_7", AgentKind::Claude, &cwd);
    state.conversation_id = Some("55555555-5555-4555-8555-555555555555".into());
    let picker = resume_picker_for("gpui_7", &state, &home_text);
    assert_eq!(picker.tab_id, "gpui_7");
    assert_eq!(picker.agent, AgentKind::Claude);
    assert_eq!(
        picker.current_id.as_deref(),
        Some("55555555-5555-4555-8555-555555555555")
    );
    assert_eq!(picker.sessions.len(), 1);
    assert_eq!(picker.sessions[0].id, id);
    assert_eq!(picker.sessions[0].title, "earlier chat");
    assert!(picker.bot_id.is_none());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn bot_history_picker_lists_completed_and_archived_bot_threads() {
    let entries = vec![
        mt_gpui_bots::BotHistoryEntry {
            thread_id: "orch-done".into(),
            title: "Task: old migration".into(),
            meta: "Task · completed · Pi".into(),
            updated_at: 30,
            archived: false,
        },
        mt_gpui_bots::BotHistoryEntry {
            thread_id: "orch-arch".into(),
            title: "Task: archived".into(),
            meta: "Task · completed · Pi".into(),
            updated_at: 20,
            archived: true,
        },
        mt_gpui_bots::BotHistoryEntry {
            thread_id: "bsess_main".into(),
            title: "Main".into(),
            meta: "Main coordinator · Pi".into(),
            updated_at: 10,
            archived: false,
        },
    ];
    let picker = resume_picker_for_bot("bsess_main", "bot_alpha", AgentKind::Pi, entries);
    assert_eq!(picker.bot_id.as_deref(), Some("bot_alpha"));
    assert_eq!(picker.current_id.as_deref(), Some("bsess_main"));
    assert_eq!(picker.sessions.len(), 3);
    assert_eq!(picker.sessions[0].id, "orch-done");
    assert!(picker.sessions[1].path.contains("Archived"));
    let completed = super::resume::filter_resume_sessions("completed", &picker.sessions);
    assert_eq!(completed.len(), 2);
    let archived = super::resume::filter_resume_sessions("archived", &picker.sessions);
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0].id, "orch-arch");
}

#[test]
fn empty_new_chat_slots_export_but_terminal_follow_faces_do_not() {
    // Regression: `+` creates an untouched empty `Chat N`; export_sessions used
    // to drop every pristine empty session, so the shell never saw the tab.
    let mut empty = ChatSessionState::new("gpui_9", AgentKind::Pi, "C:\\Users\\alice\\projects\\Demo");
    empty.title = "Chat 9".to_string();
    assert!(!empty.started);
    assert!(empty.conversation_id.is_none());
    assert!(empty.messages.is_empty());
    assert!(chat_slot_is_persisted(&empty, None, false));
    let record = empty.to_persisted();
    assert_eq!(record.id, "gpui_9");
    assert_eq!(record.title, "Chat 9");
    assert_eq!(record.cwd, "C:\\Users\\alice\\projects\\Demo");
    assert_eq!(record.surface.as_deref(), Some("chat"));

    // The terminal-follow face and other ephemeral faces stay shell-owned.
    let mut follow = ChatSessionState::new("t_demo", AgentKind::Pi, "C:\\Users\\alice\\projects\\Demo");
    follow.follow.follow("session-1");
    assert!(follow.following_terminal());
    assert!(!chat_slot_is_persisted(&follow, None, false));

    let mut bot = ChatSessionState::new("bot-tab", AgentKind::Pi, "C:/work");
    bot.bot_id = Some("bot-1".to_string());
    assert!(!chat_slot_is_persisted(&bot, None, false));
    assert!(!chat_slot_is_persisted(&empty, Some("worker-1"), false));
    assert!(!chat_slot_is_persisted(&empty, None, true));
}

#[test]
fn chat_toolbar_keeps_context_and_actions_without_title_or_agent_switcher() {
    // The top-bar Pi/Claude/Codex pills were removed: agent choice comes from
    // the session/project/default settings and the + / Settings paths. The
    // continuation dialog's target picker is a separate explicit choice.
    let render = include_str!("workspace_render.rs");
    let actions = include_str!("workspace_actions.rs");
    assert!(!render.contains("chat-agent-"));
    assert!(!render.contains("this.select_agent"));
    assert!(!actions.contains("fn select_agent"));
    assert!(render.contains("continuation-agent-"));
    // The session tabs moved to the window title bar; the chat toolbar keeps
    // only context and actions, and never repeats the tab's title.
    assert!(!render.contains("chat-session-tab-"));
    assert!(!render.contains("header_title()"));
    assert!(!render.contains("slot.state.header_title()"));
    assert!(render.contains("slot.state.cwd_label()"));
    // The Bot Main quick Reset entry stays.
    assert!(render.contains("chat-reset-bot-main"));
}

fn matrix_conversation_id(agent: AgentKind) -> String {
    match agent {
        AgentKind::Pi => "session-1".to_string(),
        AgentKind::Claude => "11111111-1111-4111-8111-111111111111".to_string(),
        AgentKind::Codex => "thread-1".to_string(),
    }
}

fn matrix_session_id(agent: AgentKind) -> String {
    match agent {
        AgentKind::Pi => "session-matrix".to_string(),
        AgentKind::Claude => "66666666-6666-4666-8666-666666666666".to_string(),
        AgentKind::Codex => "thread-matrix".to_string(),
    }
}

fn assert_effort_launch(spec: &ChatProcessSpec, agent: AgentKind, level: &str) {
    assert!(
        mt_core::chat_process::validate(spec).is_ok(),
        "{agent:?}/{level}: {spec:?}"
    );
    let args = mt_core::chat_process::build_args(spec);
    match agent {
        AgentKind::Claude => {
            assert_eq!(spec.extra_args, vec![format!("--effort={level}")]);
            assert!(args.iter().any(|arg| arg == &format!("--effort={level}")));
            assert!(!args.iter().any(|arg| arg == "--effort"));
        }
        AgentKind::Pi => {
            assert_eq!(
                spec.extra_args,
                vec!["--thinking".to_string(), level.to_string()]
            );
            assert!(args.windows(2).any(|pair| pair == ["--thinking", level]));
        }
        AgentKind::Codex => {
            assert!(
                spec.extra_args.is_empty(),
                "codex launch must not carry effort flags: {:?}",
                spec.extra_args
            );
            assert!(!args.iter().any(|arg| arg.starts_with("--effort")));
            assert!(!args.iter().any(|arg| arg.starts_with("--thinking")));
        }
    }
}

#[test]
fn launch_paths_matrix_validates_for_all_agents_and_effort_levels() {
    for agent in AgentKind::ALL {
        for level in mt_core::chat_process::effort_levels(agent.command()) {
            let level = *level;
            let mut state = ChatSessionState::new("matrix-tab", agent, "C:/work");
            state.effort = Some(level.to_string());
            if agent == AgentKind::Pi {
                state.thinking_level = Some(level.to_string());
            }
            state.conversation_id = Some(matrix_conversation_id(agent));

            // fresh
            let mut fresh = fresh_spec("matrix-tab", agent, "C:/work", &matrix_session_id(agent));
            apply_state_to_launch_spec(&state, &mut fresh);
            assert_effort_launch(&fresh, agent, level);

            // restart / resume
            let restart = state.restart_spec("matrix-tab", None);
            assert_effort_launch(&restart, agent, level);

            // side chat
            let side = side_spec(&fresh, 1, &matrix_session_id(agent));
            assert_effort_launch(&side, agent, level);

            // fork
            let target = match agent {
                AgentKind::Pi => ForkTarget::pi_branched("fork-pi-session", "q", false),
                AgentKind::Claude => {
                    ForkTarget::claude("77777777-7777-4777-8777-777777777777", "q")
                }
                AgentKind::Codex => ForkTarget::codex("thread-fork", "q"),
            };
            let fork = fork_target_spec_from_state(&target, "fork-tab", &state);
            assert_effort_launch(&fork, agent, level);

            // bot thread
            let bot_launch = BotChatLaunch {
                bot_id: "bot-1".into(),
                bot_name: "Bot".into(),
                agent: agent.command().into(),
                cwd: "C:/work".into(),
                title: "Bot thread".into(),
                title_auto: None,
                thread_id: "bot-thread".into(),
                conversation_id: String::new(),
                provider: None,
                model: None,
                effort: Some(level.to_string()),
                permission: "full".into(),
                initial_prompt: None,
                persona: None,
                worker_id: None,
                is_main: false,
            };
            let (bot_state, bot_spec) = bot_thread_launch(
                &bot_launch,
                agent,
                "bot-thread",
                "C:/work",
                &matrix_session_id(agent),
                false,
                false,
            );
            assert_eq!(bot_spec.bot_id.as_deref(), Some("bot-1"));
            assert_effort_launch(&bot_spec, agent, level);
            if agent == AgentKind::Codex {
                assert_eq!(bot_state.effort.as_deref(), Some(level));
            }
            if agent != AgentKind::Pi {
                assert_eq!(bot_spec.permission.as_deref(), Some("bypassPermissions"));
            }

            // workflow step / worker viewer
            let mut request = workflow_request(None, None);
            request.agent = agent.command().into();
            request.cwd = "C:/work".into();
            request.model = None;
            request.provider = None;
            request.effort = Some(level.to_string());
            request.permission = "full".into();
            request.resume = false;
            let (wf_tab, _wf_agent, wf_state, _) = workflow_step_launch(&request);
            let wf_spec = workflow_resume_spec(
                &wf_tab,
                agent,
                "C:/work",
                &matrix_session_id(agent),
                &wf_state,
            );
            assert_effort_launch(&wf_spec, agent, level);
            if agent == AgentKind::Codex {
                assert_eq!(wf_state.effort.as_deref(), Some(level));
            }
            if agent != AgentKind::Pi {
                assert_eq!(wf_state.permission, ChatPermission::BypassPermissions);
                assert_eq!(wf_spec.permission.as_deref(), Some("bypassPermissions"));
            }

            // persisted restore
            let record = PersistedChatSession {
                id: "restored-tab".into(),
                cwd: "C:/work".into(),
                agent: agent.command().into(),
                conversation_id: Some(matrix_conversation_id(agent)),
                chat_effort: Some(level.to_string()),
                ..Default::default()
            };
            let mut restored = ChatSessionState::new("restored-tab", agent, "C:/work");
            restored.apply_persisted(&record);
            let restored_spec = restored.restart_spec("restored-tab", None);
            assert_effort_launch(&restored_spec, agent, level);
        }
    }
}

#[test]
fn fork_from_state_preserves_effort_without_copying_bad_parent_args() {
    for (agent, level, target) in [
        (
            AgentKind::Claude,
            "max",
            ForkTarget::claude("88888888-8888-4888-8888-888888888888", "q"),
        ),
        (
            AgentKind::Codex,
            "high",
            ForkTarget::codex("thread-fork-legacy", "q"),
        ),
        (
            AgentKind::Pi,
            "max",
            ForkTarget::pi_branched("fork-pi-legacy", "q", false),
        ),
    ] {
        let mut state = ChatSessionState::new("parent-tab", agent, "C:/work");
        state.effort = Some(level.to_string());
        state.extra_args = vec![
            "--effort".into(),
            "low".into(),
            "--effort=medium".into(),
            "--thinking".into(),
            "high".into(),
        ];
        let spec = fork_target_spec_from_state(&target, "fork-legacy", &state);
        assert!(
            mt_core::chat_process::validate(&spec).is_ok(),
            "{agent:?}: {spec:?}"
        );
        match agent {
            AgentKind::Claude => {
                assert_eq!(spec.extra_args, vec![format!("--effort={level}")]);
            }
            AgentKind::Codex => {
                assert!(spec.extra_args.is_empty());
                assert_eq!(state.effort.as_deref(), Some(level));
            }
            AgentKind::Pi => {
                assert_eq!(
                    spec.extra_args,
                    vec!["--thinking".to_string(), level.to_string()]
                );
            }
        }
    }
}

#[test]
fn workflow_and_bot_permission_tiers_map_to_cli_modes() {
    for (tier, expected, expected_str) in [
        ("full", ChatPermission::BypassPermissions, "bypassPermissions"),
        ("default", ChatPermission::AcceptEdits, "acceptEdits"),
    ] {
        for agent in [AgentKind::Claude, AgentKind::Codex] {
            let mut request = workflow_request(None, None);
            request.agent = agent.command().into();
            request.cwd = "C:/work".into();
            request.model = None;
            request.provider = None;
            request.effort = Some("high".into());
            request.permission = tier.into();
            request.resume = false;
            let (tab, _agent, state, _) = workflow_step_launch(&request);
            assert_eq!(state.permission, expected, "workflow {agent:?} {tier}");
            let spec = workflow_resume_spec(
                &tab,
                agent,
                "C:/work",
                &matrix_session_id(agent),
                &state,
            );
            assert_eq!(spec.permission.as_deref(), Some(expected_str));
            assert!(
                mt_core::chat_process::validate(&spec).is_ok(),
                "workflow {agent:?} {tier}: {spec:?}"
            );

            let launch = BotChatLaunch {
                bot_id: "bot-1".into(),
                bot_name: "Bot".into(),
                agent: agent.command().into(),
                cwd: "C:/work".into(),
                title: "Bot".into(),
                title_auto: None,
                thread_id: "bot-tier".into(),
                conversation_id: String::new(),
                provider: None,
                model: None,
                effort: Some("high".into()),
                permission: tier.into(),
                initial_prompt: None,
                persona: None,
                worker_id: None,
                is_main: false,
            };
            let (bot_state, bot_spec) = bot_thread_launch(
                &launch,
                agent,
                "bot-tier",
                "C:/work",
                &matrix_session_id(agent),
                false,
                false,
            );
            assert_eq!(bot_spec.bot_id.as_deref(), Some("bot-1"));
            assert_eq!(bot_state.permission, expected, "bot {agent:?} {tier}");
            assert_eq!(bot_spec.permission.as_deref(), Some(expected_str));
            assert!(
                mt_core::chat_process::validate(&bot_spec).is_ok(),
                "bot {agent:?} {tier}: {bot_spec:?}"
            );
        }
    }
}

#[test]
fn codex_turn_start_params_keep_ui_effort() {
    let params = mt_gpui_chat::model::protocol::codex_turn_start_params(
        "thread-1",
        None,
        Vec::new(),
        ChatPermission::AcceptEdits,
        Some("gpt-5"),
        Some("high"),
    );
    assert_eq!(params["effort"], "high");
}

#[test]
fn workflow_codex_max_effort_is_normalized_away_and_spec_still_validates() {
    let mut request = workflow_request(None, None);
    request.agent = "codex".into();
    request.cwd = "C:/work".into();
    request.model = None;
    request.provider = None;
    request.effort = Some("max".into());
    request.permission = "default".into();
    request.resume = false;
    let (tab, _agent, state, _) = workflow_step_launch(&request);
    assert!(state.effort.is_none(), "Codex max is not a valid ladder value");
    assert_eq!(state.permission, ChatPermission::AcceptEdits);
    let spec = workflow_resume_spec(&tab, AgentKind::Codex, "C:/work", "wf-codex", &state);
    assert!(spec.extra_args.is_empty());
    assert_eq!(spec.permission.as_deref(), Some("acceptEdits"));
    assert!(mt_core::chat_process::validate(&spec).is_ok());
}

#[test]
fn fork_target_spec_normalizes_legacy_claude_and_codex_args() {
    let claude_target = ForkTarget::claude("99999999-9999-4999-8999-999999999999", "q");
    let claude = fork_target_spec(
        &claude_target,
        "fork-claude",
        "C:/work",
        Some("plan"),
        None,
        None,
        &["--effort".into(), " high ".into(), "--thinking=low".into()],
    );
    assert_eq!(claude.extra_args, vec!["--effort=high".to_string()]);
    assert!(mt_core::chat_process::validate(&claude).is_ok());

    let codex_target = ForkTarget::codex("thread-fork-args", "q");
    let codex = fork_target_spec(
        &codex_target,
        "fork-codex",
        "C:/work",
        Some("acceptEdits"),
        None,
        None,
        &["--effort".into(), "high".into(), "--thinking=low".into()],
    );
    assert!(codex.extra_args.is_empty());
    assert!(mt_core::chat_process::validate(&codex).is_ok());
}

#[test]
fn with_effort_and_thinking_args_are_idempotent() {
    use mt_core::agent_policy::{with_effort_args, with_thinking_args};
    let once = with_effort_args(&["--effort".into(), "low".into(), "--x".into()], " high ");
    assert_eq!(once, vec!["--x".to_string(), "--effort=high".to_string()]);
    assert_eq!(with_effort_args(&once, "high"), once);
    let once = with_thinking_args(&["--thinking=low".into(), "--x".into()], " max ");
    assert_eq!(once, vec!["--x".to_string(), "--thinking".to_string(), "max".to_string()]);
    assert_eq!(with_thinking_args(&once, "max"), once);
}

#[test]
fn quick_reset_visibility_only_for_bot_main_chat() {
    assert_eq!(bot_main_reset_bot_id(Some("bot-1"), true), Some("bot-1"));

    // Normal Bot Chat thread.
    assert_eq!(bot_main_reset_bot_id(Some("bot-1"), false), None);

    // Task thread (bot-bound, not Main).
    assert_eq!(bot_main_reset_bot_id(Some("bot-1"), false), None);

    // Project Chat (not bot-bound).
    assert_eq!(bot_main_reset_bot_id(None, false), None);
}

#[test]
fn ssot_tables_have_zero_drift_across_core_plugins_and_ui() {
    use mt_core::agent_policy::{
        CHAT_PERMISSIONS, CLAUDE_EFFORT_LEVELS, CODEX_EFFORT_LEVELS, PI_EFFORT_LEVELS,
    };

    assert_eq!(mt_core::chat_process::PI_EFFORT_LEVELS, PI_EFFORT_LEVELS);
    assert_eq!(mt_core::chat_process::CLAUDE_EFFORT_LEVELS, CLAUDE_EFFORT_LEVELS);
    assert_eq!(mt_core::chat_process::CODEX_EFFORT_LEVELS, CODEX_EFFORT_LEVELS);
    assert_eq!(mt_core::chat_process::CHAT_PERMISSIONS, CHAT_PERMISSIONS);

    assert_eq!(mt_plugin_bots::types::BOT_PERMISSIONS, CHAT_PERMISSIONS);
    assert_eq!(mt_plugin_bots::types::BotAgent::Pi.allowed_efforts(), PI_EFFORT_LEVELS);
    assert_eq!(mt_plugin_bots::types::BotAgent::Claude.allowed_efforts(), CLAUDE_EFFORT_LEVELS);
    assert_eq!(mt_plugin_bots::types::BotAgent::Codex.allowed_efforts(), CODEX_EFFORT_LEVELS);

    assert_eq!(mt_plugin_workflows::templates::PI_EFFORTS, PI_EFFORT_LEVELS);
    assert_eq!(mt_plugin_workflows::templates::CLAUDE_EFFORTS, CLAUDE_EFFORT_LEVELS);
    assert_eq!(mt_plugin_workflows::templates::CODEX_EFFORTS, CODEX_EFFORT_LEVELS);

    let chat_perms: Vec<&str> = ChatPermission::ALL.iter().map(|p| p.as_str()).collect();
    assert_eq!(chat_perms.as_slice(), CHAT_PERMISSIONS);
}

#[test]
fn all_upstream_launch_entries_produce_validated_specs_and_handle_legacy_data() {
    use mt_core::chat_process::{LaunchSpecInput, LaunchSurface, ValidatedLaunchSpec};

    // 1. Every interactive + headless upstream entry passes ValidatedLaunchSpec.
    for agent in AgentKind::ALL {
        let mut state = ChatSessionState::new("ssot-tab", agent, "C:/work");
        state.model = Some("   ".into());
        state.provider = Some("stale-provider".into());
        state.permission = parse_permission("full");
        state.conversation_id = Some(matrix_conversation_id(agent));
        match agent {
            AgentKind::Pi => {
                // Legacy chatThinking-only + foreign Claude flag + malformed --thinking=low.
                state.effort = None;
                state.thinking_level = Some("max".into());
                state.extra_args = vec!["--effort".into(), "high".into(), "--thinking=low".into()];
            }
            AgentKind::Claude => {
                // Legacy two-token `--effort max` with no explicit state.effort.
                state.effort = None;
                state.extra_args = vec!["--effort".into(), "max".into(), "--thinking".into(), "high".into()];
            }
            AgentKind::Codex => {
                // Invalid effort "max" for Codex + stale flags.
                state.effort = Some("max".into());
                state.extra_args = vec!["--effort=high".into(), "--thinking".into(), "low".into()];
            }
        }

        let fresh = session_rules::fresh_spec_from_state(&state, "ssot-fresh", &matrix_session_id(agent));
        let fresh_v = ValidatedLaunchSpec::try_from_spec(fresh).expect("fresh validated");
        let restart = state.restart_spec("ssot-restart", None);
        let restart_v = ValidatedLaunchSpec::try_from_spec(restart).expect("restart validated");
        let side = side_spec(fresh_v.spec(), 1, &matrix_session_id(agent));
        let side_v = ValidatedLaunchSpec::try_from_spec(side).expect("side validated");
        let validated_state = session_rules::build_validated_state_spec(
            &state,
            "ssot-direct",
            Some(matrix_session_id(agent)),
            None,
            None,
            Some(true),
        )
        .expect("direct ValidatedLaunchSpec::build");

        let target = match agent {
            AgentKind::Pi => ForkTarget::pi_branched("pi-fork-id", "q", false),
            AgentKind::Claude => ForkTarget::claude("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", "q"),
            AgentKind::Codex => ForkTarget::codex("codex-fork-thread", "q"),
        };
        let fork = fork_target_spec_from_state(&target, "ssot-fork", &state);
        let fork_v = ValidatedLaunchSpec::try_from_spec(fork).expect("fork validated");

        let wf = workflow_resume_spec("ssot-wf", agent, "C:/work", &matrix_session_id(agent), &state);
        let wf_v = ValidatedLaunchSpec::try_from_spec(wf).expect("workflow resume validated");

        for spec in [
            fresh_v.spec(),
            restart_v.spec(),
            side_v.spec(),
            validated_state.spec(),
            fork_v.spec(),
            wf_v.spec(),
        ] {
            assert_eq!(spec.model, None, "empty model cleared for {agent:?}");
            assert_eq!(spec.provider, None, "provider cleared for {agent:?}");
            match agent {
                AgentKind::Pi => {
                    assert_eq!(spec.permission, None);
                    assert_eq!(spec.extra_args, vec!["--thinking".to_string(), "max".to_string()]);
                }
                AgentKind::Claude => {
                    assert_eq!(spec.permission.as_deref(), Some("bypassPermissions"));
                    assert_eq!(spec.extra_args, vec!["--effort=max".to_string()]);
                }
                AgentKind::Codex => {
                    assert_eq!(spec.permission.as_deref(), Some("bypassPermissions"));
                    assert!(spec.extra_args.is_empty());
                }
            }
        }

        // Pi `/resume` by session_file path also validates cleanly.
        if agent == AgentKind::Pi {
            let pi_file = state.restart_spec_with_session_file("ssot-pi-file", "C:/work/session.jsonl");
            let pi_file_v = ValidatedLaunchSpec::try_from_spec(pi_file).expect("pi session_file validated");
            assert_eq!(pi_file_v.session_id, None);
            assert_eq!(pi_file_v.session_file.as_deref(), Some("C:/work/session.jsonl"));
        }

        // Headless worker spec passes ValidatedLaunchSpec and emits Codex reasoning config.
        let worker_launch = mt_core::orchestration::WorkerLaunch {
            worker_id: "wrk-ssot".into(),
            parent_session_id: "parent-ssot".into(),
            tab_id: "orch-wrk-ssot".into(),
            session_id: matrix_session_id(agent),
            agent: agent.command().into(),
            cwd: "C:/work".into(),
            provider: Some("stale".into()),
            model: Some("  ".into()),
            effort: Some("high".into()),
            permission: "default".into(),
            resume: false,
        };
        let worker_v = mt_core::orchestration::build_worker_spec(&worker_launch)
            .expect("worker spec validated");
        assert_eq!(worker_v.model, None);
        assert_eq!(worker_v.provider, None);
        match agent {
            AgentKind::Pi => {
                assert_eq!(worker_v.permission, None);
                assert_eq!(worker_v.extra_args, vec!["--thinking".to_string(), "high".to_string()]);
            }
            AgentKind::Claude => {
                assert_eq!(worker_v.permission.as_deref(), Some("acceptEdits"));
                assert_eq!(worker_v.extra_args, vec!["--effort=high".to_string()]);
            }
            AgentKind::Codex => {
                assert_eq!(worker_v.permission.as_deref(), Some("acceptEdits"));
                assert_eq!(
                    worker_v.extra_args,
                    vec!["--config=model_reasoning_effort=high".to_string()]
                );
            }
        }
    }

    // 2. Invalid raw specs and bad worker launches are explicitly rejected.
    let bad_worker = mt_core::orchestration::WorkerLaunch {
        worker_id: "wrk-bad".into(),
        parent_session_id: "parent".into(),
        tab_id: "tab-bad".into(),
        session_id: "not-a-uuid".into(),
        agent: "claude".into(),
        cwd: "C:/work".into(),
        provider: None,
        model: None,
        effort: None,
        permission: "default".into(),
        resume: false,
    };
    assert!(mt_core::orchestration::build_worker_spec(&bad_worker).is_err());

    let bad_input = LaunchSpecInput {
        tab_id: "tab-bad".into(),
        cwd: "C:/work".into(),
        agent: Some("unknown-agent".into()),
        surface: LaunchSurface::Interactive,
        session_id: Some("sess".into()),
        ..Default::default()
    };
    assert!(ValidatedLaunchSpec::build(bad_input).is_err());
    assert!(mt_core::chat_process::validate_effort("codex", "max").is_err());
    assert!(mt_core::chat_process::validate_effort("claude", "off").is_err());
    assert!(mt_core::chat_process::validate_effort("pi", "none").is_err());
}

fn resume_summary(id: &str, title: &str, path: &str, updated_at: u64) -> mt_core::chat::ChatSessionSummary {
    mt_core::chat::ChatSessionSummary {
        id: id.into(),
        path: path.into(),
        title: title.into(),
        updated_at,
    }
}

#[test]
fn resume_filter_requires_every_word_and_keeps_order() {
    let sessions = vec![
        resume_summary("aaaa1111", "Fix parser bug", "C:/work/a.jsonl", 30),
        resume_summary("bbbb2222", "Docs cleanup", "C:/work/b.jsonl", 20),
        resume_summary("cccc3333", "Parser rewrite", "C:/work/fix.jsonl", 10),
    ];
    let all = super::resume::filter_resume_sessions("  ", &sessions);
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].id, "aaaa1111");

    // "fix" also lives in the transcript path of the third session, so both stay.
    let narrowed = super::resume::filter_resume_sessions("fix PARSER", &sessions);
    assert_eq!(narrowed.len(), 2);
    assert_eq!(narrowed[0].id, "aaaa1111");
    assert_eq!(narrowed[1].id, "cccc3333");

    let by_id = super::resume::filter_resume_sessions("bbbb", &sessions);
    assert_eq!(by_id.len(), 1);
    assert_eq!(by_id[0].title, "Docs cleanup");

    assert!(super::resume::filter_resume_sessions("fix parser docs", &sessions).is_empty());
}

#[test]
fn resume_count_badge_switches_to_visible_over_total() {
    assert_eq!(super::resume::resume_count_badge("", 3, 3), "3");
    assert_eq!(super::resume::resume_count_badge("   ", 3, 3), "3");
    assert_eq!(super::resume::resume_count_badge("fix", 3, 1), "1 / 3");
    assert_eq!(super::resume::resume_count_badge("fix", 3, 0), "0 / 3");
}

#[test]
fn resume_empty_state_covers_no_sessions_and_no_match() {
    assert_eq!(super::resume::resume_empty_state("", 2, AgentKind::Pi), None);
    assert_eq!(
        super::resume::resume_empty_state("fix", 2, AgentKind::Pi),
        Some("No session matches “fix”.".to_string())
    );
    let none = super::resume::resume_empty_state("", 0, AgentKind::Claude).unwrap_or_default();
    assert!(none.contains("No "), "unexpected empty state: {none}");
    assert!(none.contains("resume"), "unexpected empty state: {none}");
}

#[test]
fn resume_selection_stays_inside_the_visible_list() {
    assert_eq!(super::resume::clamp_selection(4, 0), 0);
    assert_eq!(super::resume::clamp_selection(4, 3), 2);
    assert_eq!(super::resume::clamp_selection(1, 3), 1);
}

#[test]
fn resume_relative_time_label_reads_as_a_short_age() {
    let now = 1_000_000_000u64;
    assert_eq!(super::resume::relative_time_label(now, now), "just now");
    assert_eq!(super::resume::relative_time_label(now + 60_000, now), "just now");
    assert_eq!(super::resume::relative_time_label(now - 5 * 60_000, now), "5m ago");
    assert_eq!(super::resume::relative_time_label(now - 3 * 3_600_000, now), "3h ago");
    assert_eq!(super::resume::relative_time_label(now - 2 * 86_400_000, now), "2d ago");
    assert_eq!(super::resume::relative_time_label(0, now), "—");
}

#[test]
fn resume_row_meta_shows_short_id_and_transcript_file() {
    let session = resume_summary("0123456789abcdef", "Fix parser", "C:/work/chat/0123.jsonl", 1);
    assert_eq!(
        super::resume::resume_row_meta(&session),
        "01234567 · 0123.jsonl"
    );
}

#[test]
fn chat_toolbar_shows_brand_agent_icon_and_neutral_name_between_status_dot_and_cwd() {
    let render = include_str!("workspace_render.rs");
    assert!(render.contains("agent.label()"));
    assert!(render.contains("svg_icon(active_agent.map_or_else(|| IconName::Bot.path(), |agent| agent.icon())"));
    assert!(render.contains("active_agent.map_or(fg_dim, |agent| agent.icon_color(&theme).to_hsla())"));
    assert!(render.contains(".text_color(fg_dim).child(agent.label())"));
    assert!(!render.contains("glyph_color"));
    let agent_icon = render.find("agent.icon()").expect("agent icon");
    let dot = render.find("rounded_full().bg(dot_color.to_hsla())").expect("status dot");
    let label = render.find("agent.label()").expect("agent label");
    let cwd = render.find(".child(cwd)").expect("cwd");
    assert!(agent_icon < dot && dot < label && label < cwd, "agent name must sit between the status dot and cwd");
    for (agent, expected) in [(AgentKind::Pi, "Pi"), (AgentKind::Claude, "Claude"), (AgentKind::Codex, "Codex")] {
        assert_eq!(agent.label(), expected);
    }
}

fn sample_bot_launch(conversation_id: &str, worker_id: Option<&str>) -> BotChatLaunch {
    BotChatLaunch {
        bot_id: "bot_b2".into(),
        bot_name: "Bot B2".into(),
        agent: "claude".into(),
        cwd: "C:/work/b2".into(),
        title: "Thread".into(),
        title_auto: None,
        thread_id: "thread_b2".into(),
        conversation_id: conversation_id.to_string(),
        provider: None,
        model: None,
        effort: None,
        permission: "default".into(),
        initial_prompt: None,
        persona: None,
        worker_id: worker_id.map(str::to_string),
        is_main: false,
    }
}

#[test]
fn b2_live_worker_with_empty_stored_conversation_never_mints_uuid_or_restarts() {
    let plan = plan_bot_thread_open(
        AgentKind::Claude,
        "C:/work/b2",
        "   ",
        true,
        true,
        false,
    );
    assert_ne!(plan.action, BotThreadProcessAction::Restart);
    assert_eq!(plan.action, BotThreadProcessAction::Open);
    assert_eq!(plan.session_id, "", "live worker must not get a random fake UUID");
    assert!(!plan.bound);
    assert!(plan.history_session_id.is_none());

    let (_state, spec) = bot_thread_launch(
        &sample_bot_launch("", Some("worker-1")),
        AgentKind::Claude,
        "thread_b2",
        "C:/work/b2",
        &plan.session_id,
        plan.bound,
        plan.resume_spec,
    );
    assert_eq!(spec.session_id, None, "empty session id must not serialize as Some(empty)");
}

#[test]
fn b2_live_worker_with_replaced_flag_still_attaches_to_real_session_id() {
    let real_session = "613b98dd-daf2-4565-bca5-e8fffb3aadf3";
    let plan = plan_bot_thread_open(
        AgentKind::Pi,
        "C:/work/b2",
        real_session,
        true,
        true,
        false,
    );
    assert_eq!(plan.action, BotThreadProcessAction::Open);
    assert_eq!(plan.session_id, real_session);
    assert!(plan.bound);
    assert_eq!(plan.history_session_id.as_deref(), Some(real_session));

    let (state, spec) = bot_thread_launch(
        &sample_bot_launch(real_session, Some("worker-1")),
        AgentKind::Pi,
        "thread_b2",
        "C:/work/b2",
        &plan.session_id,
        plan.bound,
        plan.resume_spec,
    );
    assert_eq!(state.conversation_id.as_deref(), Some(real_session));
    assert_eq!(spec.session_id.as_deref(), Some(real_session));
}

#[test]
fn b2_resolved_slot_binding_keeps_live_session_id_in_plan() {
    // Simulates `open_bot_chat_inner`: stored thread binding drifted to a stale
    // value while the slot/process still runs the real session id.
    let real_session = "11111111-1111-4111-8111-111111111111";
    let resolved = super::session_liveness::resolve_live_conversation(
        Some(real_session),
        "stale-stored-id",
    );
    let plan = plan_bot_thread_open(
        AgentKind::Claude,
        "C:/work/b2",
        &resolved,
        true,
        true,
        false,
    );
    assert_eq!(plan.session_id, real_session);
    assert!(plan.bound);
    assert_eq!(plan.action, BotThreadProcessAction::Open);
}

#[test]
fn reset_main_replaces_old_main_slot_messages_and_composer_model() {
    let old_launch = BotChatLaunch {
        bot_id: "bot_reset".into(),
        bot_name: "MultiTerminalManger".into(),
        agent: "pi".into(),
        cwd: "C:/work".into(),
        title: "Main".into(),
        title_auto: Some(false),
        thread_id: "bsess_old_main".into(),
        conversation_id: "conv-old".into(),
        provider: Some("google".into()),
        model: Some("gemini-helium".into()),
        effort: None,
        permission: "full".into(),
        initial_prompt: None,
        persona: None,
        worker_id: None,
        is_main: true,
    };
    let (mut old_state, _) = bot_thread_launch(
        &old_launch,
        AgentKind::Pi,
        "bsess_old_main",
        "C:/work",
        "conv-old",
        true,
        true,
    );
    old_state
        .messages
        .push(ChatMessage::new(Role::User, "old topic b022513").with_status(MessageStatus::Complete));
    let old_model = composer_controls_for(&old_state).model_label;
    assert!(
        old_model.as_deref().unwrap_or("").to_lowercase().contains("gemini"),
        "old composer must reflect the archived Main model: {old_model:?}"
    );

    let old_desc = SlotCloseDescriptor {
        tab_id: "bsess_old_main",
        side: false,
        side_parent: None,
        side_ordinal: 0,
        bot_is_main: true,
    };
    let task_desc = SlotCloseDescriptor {
        tab_id: "orch-task",
        side: false,
        side_parent: None,
        side_ordinal: 0,
        bot_is_main: false,
    };
    let slots = [old_desc, task_desc];
    assert_eq!(
        plan_tab_close(&slots, 0, false),
        TabClosePlan::BlockedMain,
        "user-initiated close must still protect Main"
    );
    assert_eq!(
        plan_tab_close(&slots, 0, true),
        TabClosePlan::Remove { target_index: 0, side_indices: Vec::new() },
        "backend-archived Main must be removable on reset"
    );
    assert!(matches!(
        plan_tab_close(&slots[..1], 0, true),
        TabClosePlan::ResetLastSlot { .. }
    ));

    let new_launch = BotChatLaunch {
        bot_id: "bot_reset".into(),
        bot_name: "MultiTerminalManger".into(),
        agent: "pi".into(),
        cwd: "C:/work".into(),
        title: "Main".into(),
        title_auto: Some(false),
        thread_id: "bsess_new_main".into(),
        conversation_id: "bsess_new_main".into(),
        provider: None,
        model: Some("kimi-k3.2-flash".into()),
        effort: None,
        permission: "full".into(),
        initial_prompt: None,
        persona: None,
        worker_id: None,
        is_main: true,
    };
    let (mut new_state, _) = bot_thread_launch(
        &new_launch,
        AgentKind::Pi,
        "bsess_new_main",
        "C:/work",
        "bsess_new_main",
        false,
        false,
    );
    assert_eq!(new_state.tab_id, "bsess_new_main");
    assert!(new_state.messages.is_empty(), "fresh Main starts without old messages");
    let new_model = composer_controls_for(&new_state).model_label;
    assert!(
        new_model.as_deref().unwrap_or("").to_lowercase().contains("kimi"),
        "new composer must use the fresh Main model: {new_model:?}"
    );
    assert_ne!(old_model, new_model);

    // The old ChatState transcript is replaced by the fresh empty Main, then
    // new Main messages append normally.
    let mut chat_state = mt_gpui_chat::view::state::ChatState::new();
    chat_state.set_messages(old_state.messages.clone());
    assert_eq!(chat_state.messages().len(), 1);
    chat_state.set_messages(new_state.messages.clone());
    assert!(chat_state.messages().is_empty());
    new_state
        .messages
        .push(ChatMessage::new(Role::User, "new main message").with_status(MessageStatus::Complete));
    chat_state.set_messages(new_state.messages.clone());
    assert_eq!(chat_state.messages().len(), 1);
    assert_eq!(chat_state.messages()[0].text, "new main message");
}

#[test]
fn bot_chat_slot_renderer_requires_exact_requested_session() {
    let bindings = vec![
        (
            "bot_reset".to_string(),
            "bsess_old_main".to_string(),
            Some("conv-old".to_string()),
            "Main".to_string(),
            Some(false),
        ),
        (
            "bot_reset".to_string(),
            "bsess_new_main".to_string(),
            Some("conv-new".to_string()),
            "Main".to_string(),
            Some(false),
        ),
    ];
    let matches = super::workspace_sessions::bot_chat_slot_matches;
    assert!(matches(Some("bsess_new_main"), &bindings, "bot_reset", "bsess_new_main"));
    assert!(matches(Some("bsess_old_main"), &bindings, "bot_reset", "bsess_old_main"));
    assert!(
        !matches(Some("bsess_old_main"), &bindings, "bot_reset", "bsess_new_main"),
        "old active Main must never render under the new Main session banner"
    );
    assert!(!matches(Some("bsess_new_main"), &bindings, "other_bot", "bsess_new_main"));
    assert!(!matches(None, &bindings, "bot_reset", "bsess_new_main"));
}
