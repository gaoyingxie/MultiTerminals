use super::*;
use crate::actions::ActionOutcome;
use crate::headless::fixture_snapshot;


#[test]
fn chat_slot_visible_requires_selected_bot_and_no_ops_overlay() {
    let mut state = BotsUiState::new(fixture_snapshot());
    let first = state
        .snapshot
        .bots
        .first()
        .expect("fixture snapshot has a bot")
        .id
        .clone();
    state.selected_bot_id = Some(first.clone());
    state.center_ops_open = false;
    assert!(state.chat_slot_visible(Some(&first)));
    assert!(!state.chat_slot_visible(Some("another-bot")));
    assert!(!state.chat_slot_visible(None));
    state.center_ops_open = true;
    assert!(!state.chat_slot_visible(Some(&first)));
}


#[test]
fn escape_closes_topmost_bots_modal_in_priority_order() {
    let mut state = BotsUiState::new(fixture_snapshot());
    assert!(!state.close_any_modal());
    state.create_open = true;
    state.edit_open = true;
    assert!(state.close_any_modal());
    assert!(!state.create_open && state.edit_open);
    assert!(state.close_any_modal());
    assert!(!state.edit_open);
    state.delete_modal = Some(crate::forms::DeleteBotModal {
        bot_id: "b1".into(),
        bot_name: "Bot".into(),
        delete_files: false,
    });
    assert!(state.close_any_modal());
    assert!(state.delete_modal.is_none());
    state.import.open = true;
    assert!(state.close_any_modal());
    assert!(!state.import.open);
    state.export_open = true;
    assert!(state.close_any_modal());
    assert!(!state.export_open);
    state.takeover = Some(crate::forms::TakeoverDraft {
        bot_id: "b1".into(),
        project_path: "C:/work".into(),
        project_name: None,
        goal: String::new(),
        source_tab_id: None,
        fresh: false,
    });
    assert!(state.close_any_modal());
    assert!(state.takeover.is_none());
    state.run_transcript = Some(crate::forms::RunTranscriptState {
        bot_id: "b1".into(),
        run_id: "r1".into(),
        offset: 0,
        limit: 10,
        total: 0,
        truncated: false,
        lines: Vec::new(),
    });
    assert!(state.close_any_modal());
    assert!(state.run_transcript.is_none());
    assert!(!state.close_any_modal());
}
fn item(bot_id: &str, status: BotItemStatus, title: &str) -> BotItem {
    BotItem {
        id: format!("item-{title}"),
        bot_id: bot_id.into(),
        session_id: None,
        title: title.into(),
        description: String::new(),
        status,
        priority: BotItemPriority::Normal,
        question: None,
        owner_answer: None,
        answer_delivery: None,
        artifacts: vec![],
        updates: vec![],
        created_at: 1,
        updated_at: 1,
        resolved_at: None,
        source_bot_id: None,
        source_bot_name: None,
        wait_kind: None,
        wait_reason: None,
        resume_at: None,
        links: vec![],
        kind: Default::default(),
        snoozed_until: None,
        waiting_check_back_at: None,
        extra: Default::default(),
    }
}

#[test]
fn new_state_selects_first_bot_and_visible_bots_sort() {
    let state = BotsUiState::new(fixture_snapshot());
    assert_eq!(state.selected_bot_id.as_deref(), Some("bot_alpha"));
    let visible = state.visible_bots();
    // The host sidebar has no search box, so every bot stays visible.
    assert_eq!(visible.len(), state.snapshot.bots.len());
    assert_eq!(visible.len(), 2);
    // Active bots sort first.
    assert!(visible.windows(2).all(|w| w[0].status == BotStatus::Active || w[1].status != BotStatus::Active));
}

#[test]
fn select_bot_clears_cached_data_and_rejects_unknown_ids() {
    let mut state = BotsUiState::new(fixture_snapshot());
    state.mcp_servers.push(BotMcpServerSummary {
        name: "x".into(),
        transport: mt_plugin_bots::mcp_tools::BotMcpTransport::Stdio,
        enabled: true,
        url: None,
        command: Some("npx".into()),
        args: vec![],
        credential_id: None,
        env_credential_id: None,
        header_names: vec![],
        env_names: vec![],
        has_credentials: false,
    });
    state.skills.push(BotSkillSummary {
        key: "k".into(),
        slug: "s".into(),
        name: "S".into(),
        description: String::new(),
        scope: mt_plugin_bots::skills_manage::BotSkillScope::Bot,
        enabled: true,
        editable: true,
        toggleable: true,
        mounted: false,
        mount_mode: None,
        mount_name: None,
        project_name: None,
        project_path: None,
        source_label: None,
        source_path: String::new(),
        file_count: 1,
        updated_at: None,
    });
    assert!(!state.select_bot("bot_alpha"));
    assert!(state.select_bot("bot_beta"));
    assert_eq!(state.selected_bot_id.as_deref(), Some("bot_beta"));
    assert!(state.mcp_servers.is_empty());
    assert!(state.skills.is_empty());
    assert!(!state.select_bot("missing"));
}

#[test]
fn apply_snapshot_keeps_selection_when_present_and_falls_back_when_removed() {
    let mut state = BotsUiState::new(fixture_snapshot());
    assert!(state.select_bot("bot_beta"));
    let same = fixture_snapshot();
    assert!(!state.apply_snapshot(same));
    assert_eq!(state.selected_bot_id.as_deref(), Some("bot_beta"));
    let mut reduced = fixture_snapshot();
    reduced.bots.retain(|b| b.id != "bot_beta");
    assert!(state.apply_snapshot(reduced));
    assert_eq!(state.selected_bot_id.as_deref(), Some("bot_alpha"));
}

#[test]
fn right_tabs_and_item_filters_have_stable_labels() {
    let tabs: Vec<&str> = RightTab::ALL.iter().map(|t| t.label()).collect();
    assert_eq!(
        tabs,
        vec!["Profile", "Memory", "Tasks", "Runs", "MCP", "Skills", "Triggers", "Stats"]
    );
    let mut state = BotsUiState::new(fixture_snapshot());
    state.select_tab(RightTab::Mcp);
    assert_eq!(state.right_tab, RightTab::Mcp);
    state.set_item_filter(BotItemFilter::NeedsYou);
    assert_eq!(state.item_filter, BotItemFilter::NeedsYou);
    assert_eq!(
        state.bot_items(1000).iter().map(|i| i.title.as_str()).collect::<Vec<_>>(),
        vec!["Need approval"]
    );
    state.set_item_filter(BotItemFilter::All);
    assert_eq!(state.bot_items(1000).len(), 3);
}

#[test]
fn profile_save_actions_combine_update_and_purpose_diffs() {
    let mut state = BotsUiState::new(fixture_snapshot());
    let backend = crate::headless::fixture_service();
    state.loading += 1;
    let outcome = execute_action(&backend, &BotsAction::LoadProfile { bot_id: "bot_alpha".into() });
    state.apply_outcome(outcome, 1000);
    assert!(state.profile.is_some());
    assert!(state.profile_save_actions().is_err());
    let bundle = state.profile.as_mut().unwrap();
    bundle.draft.name = "Alpha Renamed".into();
    bundle.draft.model.clear();
    bundle.purpose_drafts.set("proj_a", "ship releases".into());
    let actions = state.profile_save_actions().unwrap();
    assert_eq!(actions.len(), 1);
    match &actions[0] {
        BotsAction::SaveProfile { bot_id, update, purposes } => {
            assert_eq!(bot_id, "bot_alpha");
            let update = update.as_ref().unwrap();
            assert_eq!(update.name.as_deref(), Some("Alpha Renamed"));
            assert_eq!(update.model, Some(None));
            assert_eq!(purposes, &vec![("proj_a".to_string(), "ship releases".to_string())]);
        }
        other => panic!("unexpected action {other:?}"),
    }
}

#[test]
fn form_action_builders_validate_and_use_selected_bot() {
    let mut state = BotsUiState::new(fixture_snapshot());
    assert!(state.item_create_action("  ", "", None).is_err());
    let action = state
        .item_create_action(" Follow up ", " details ", Some(BotItemPriority::High))
        .unwrap();
    match action {
        BotsAction::CreateItem(input) => {
            assert_eq!(input.bot_id, "bot_alpha");
            assert_eq!(input.title, "Follow up");
            assert_eq!(input.description.as_deref(), Some("details"));
            assert_eq!(input.priority, Some(BotItemPriority::High));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(state.item_answer_action("i", "  ").is_err());
    assert!(state.memory_append_action("   ").is_err());
    match state.memory_append_action("remember this").unwrap() {
        BotsAction::AppendMemory { bot_id, text } => {
            assert_eq!(bot_id, "bot_alpha");
            assert_eq!(text, "remember this");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(state.mcp_form_action().is_err());
    state.mcp_form.name = "github".into();
    state.mcp_form.command = "npx".into();
    state.mcp_form.args = "-y server".into();
    assert!(state.mcp_form_action().is_ok());
    assert!(state.trigger_form_action().is_err());
    state.trigger_form.title = "Watch".into();
    state.trigger_form.prompt_template = "Check".into();
    assert!(state.trigger_form_action().is_ok());
    assert!(state.skill_form_action("bad slug", "# x").is_err());
    assert!(state.skill_form_action("good-slug", "   ").is_err());
    assert!(state.skill_form_action("good-slug", "# Skill").is_ok());
    assert!(state.create_bot_action("  ", BotAgent::Pi).is_err());
    assert!(state.create_bot_action("New Bot", BotAgent::Claude).is_ok());
    assert!(state
        .create_automation_action("Nightly", "Check", BotScheduleKind::Interval, "30m")
        .is_ok());
    assert!(state
        .create_automation_action("Nightly", "Check", BotScheduleKind::Interval, "2s")
        .is_err());
}

#[test]
fn apply_outcome_surfaces_errors_and_notices_and_triggers_followups() {
    let mut state = BotsUiState::new(BotSnapshot {
        bots: vec![],
        items: vec![],
        automations: vec![],
        runs: vec![],
        templates: vec![],
        handoffs: vec![],
        queued_deliveries: vec![],
        usage_limits: vec![],
        suggestions: vec![],
        groups: vec![],
        triggers: vec![],
        memory_history: Default::default(),
        needs_you_count: 0,
    });
    let backend = crate::headless::fixture_service();
    state.loading += 1;
    let outcome = execute_action(&backend, &BotsAction::Refresh);
    let followups = state.apply_outcome(outcome, 1000);
    assert_eq!(state.selected_bot_id.as_deref(), Some("bot_alpha"));
    assert_eq!(followups.len(), 4);
    assert!(state.loading == 0);
    state.loading += 1;
    let err = ActionOutcome {
        action: BotsAction::DeleteBot { bot_id: "missing".into(), delete_files: false },
        result: Err("bot not found".into()),
        snapshot: None,
        snapshot_error: None,
    };
    state.apply_outcome(err, 1000);
    assert!(state.error.unwrap_or_default().contains("Delete bot: bot not found"));
}

#[test]
fn refresh_with_pending_wake_notifies_host_snapshot_updated() {
    let backend = crate::headless::fixture_service();
    let mut state = BotsUiState::new(fixture_snapshot());
    let _ = state.take_events();
    let followups = state.apply_external_event(
        crate::events::BotsExternalEvent::Wake(mt_plugin_bots::types::BotWakeEvent {
            bot_id: "bot_alpha".into(),
            session_id: "missing_thread".into(),
            item_id: "item-1".into(),
            prompt: "continue".into(),
            delivered: false,
        }),
        1000,
    );
    assert!(matches!(followups.as_slice(), [BotsAction::Refresh]));
    state.loading += 1;
    let outcome = execute_action(&backend, &BotsAction::Refresh);
    let _ = state.apply_outcome(outcome, 1020);
    assert!(
        state
            .take_events()
            .iter()
            .any(|event| matches!(event, crate::events::BotsViewEvent::SnapshotUpdated)),
        "a Refresh snapshot must wake the host so pending wakes retry"
    );
}

#[test]
fn run_status_counts_and_summaries_work() {
    let runs = fixture_snapshot().runs;
    let counts = run_status_counts(&runs);
    assert_eq!(counts.0, 1);
    assert_eq!(counts.1, 2);
    assert!(run_summary_line(&runs[0]).contains("Schedule"));
    let mut snap = fixture_snapshot();
    let item = item("bot_alpha", BotItemStatus::Planned, "Fresh");
    snap.items.push(item.clone());
    let state = BotsUiState::new(snap);
    assert_eq!(
        state.needs_you_count(Some("bot_alpha"), 1000),
        1
    );
}

#[test]
fn workspace_tabs_default_switching_and_chat_slot_visibility() {
    let mut state = BotsUiState::new(fixture_snapshot());
    let labels: Vec<&str> = BotWorkspaceTab::ALL.iter().map(|t| t.label()).collect();
    assert_eq!(labels, vec!["Chat", "Items", "Automations", "Profile"]);
    assert_eq!(state.workspace_tab, BotWorkspaceTab::Chat);
    assert!(state.chat_slot_visible(Some("bot_alpha")));

    state.select_workspace_tab(BotWorkspaceTab::Items);
    assert_eq!(state.workspace_tab, BotWorkspaceTab::Items);
    assert!(!state.chat_slot_visible(Some("bot_alpha")));

    state.select_workspace_tab(BotWorkspaceTab::Automations);
    assert_eq!(state.workspace_tab, BotWorkspaceTab::Automations);
    assert!(!state.chat_slot_visible(Some("bot_alpha")));

    state.select_workspace_tab(BotWorkspaceTab::Profile);
    assert_eq!(state.workspace_tab, BotWorkspaceTab::Profile);
    assert!(!state.chat_slot_visible(Some("bot_alpha")));

    state.select_workspace_tab(BotWorkspaceTab::Chat);
    assert!(state.chat_slot_visible(Some("bot_alpha")));
}

#[test]
fn workspace_tab_badges_follow_old_099_priority_rules() {
    let mut snap = fixture_snapshot();
    snap.suggestions.push(mt_plugin_bots::look_around::BotSuggestion {
        id: "sug-1".into(),
        bot_id: "bot_alpha".into(),
        title: "Check flaky test".into(),
        rationale: "Failed twice".into(),
        fingerprint: "fp-1".into(),
        priority: BotItemPriority::High,
        status: mt_plugin_bots::look_around::BotSuggestionStatus::Open,
        project_path: None,
        created_at: 1000,
        updated_at: 1000,
        resolved_at: None,
        started_item_id: None,
        extra: Default::default(),
    });
    let mut state = BotsUiState::new(snap);
    // Fixture bot_alpha has 1 needs_you item -> warn badge takes precedence over suggestions.
    assert_eq!(
        state.workspace_tab_badge(BotWorkspaceTab::Items, "bot_alpha", 1000),
        Some((1, true))
    );
    assert_eq!(
        state.workspace_tab_badge(BotWorkspaceTab::Chat, "bot_alpha", 1000),
        None
    );
    assert_eq!(
        state.workspace_tab_badge(BotWorkspaceTab::Profile, "bot_alpha", 1000),
        None
    );
    // Clear needs_you -> Items badge falls back to open suggestions (muted).
    for it in &mut state.snapshot.items {
        if it.bot_id == "bot_alpha" && it.status == BotItemStatus::NeedsYou {
            it.status = BotItemStatus::Done;
        }
    }
    assert_eq!(
        state.workspace_tab_badge(BotWorkspaceTab::Items, "bot_alpha", 1000),
        Some((1, false))
    );
    // Automations badge counts only enabled automations for this bot.
    let enabled_before = state
        .snapshot
        .automations
        .iter()
        .filter(|a| a.bot_id == "bot_alpha" && a.enabled)
        .count();
    assert_eq!(
        state.workspace_tab_badge(BotWorkspaceTab::Automations, "bot_alpha", 1000),
        (enabled_before > 0).then_some((enabled_before, false))
    );
    for a in &mut state.snapshot.automations {
        if a.bot_id == "bot_alpha" {
            a.enabled = false;
        }
    }
    assert_eq!(
        state.workspace_tab_badge(BotWorkspaceTab::Automations, "bot_alpha", 1000),
        None
    );
}

#[test]
fn right_panel_cards_collapse_and_visibility() {
    let mut state = BotsUiState::new(fixture_snapshot());

    // Collapse toggles cleanly
    assert!(!state.is_right_panel_card_collapsed(RightPanelCardKey::Automations));
    state.toggle_right_panel_card(RightPanelCardKey::Automations);
    assert!(state.is_right_panel_card_collapsed(RightPanelCardKey::Automations));
    state.toggle_right_panel_card(RightPanelCardKey::Automations);
    assert!(!state.is_right_panel_card_collapsed(RightPanelCardKey::Automations));

    // Card visibility for fixture bot_alpha
    let vis = state.right_panel_card_visibility("bot_alpha", 1000);
    assert!(vis.show_needs);
    assert_eq!(vis.needs_count, 1);
    assert_eq!(vis.working_title, "Open items");
    assert!(vis.show_recent);
    assert_eq!(vis.recent_title, "Recent runs");
    assert_eq!(vis.linked_projects_count, 1);

    // Adding an active worker flips title to "Working on"
    state.set_workers(vec![BotWorker {
        id: "w-1".into(),
        bot_id: "bot_alpha".into(),
        bot_item_id: None,
        title: "Build release".into(),
        status: "running".into(),
        waiting_approval: false,
        created_at: 1,
        stalled: false,
        approval_tool: None,
        pending_question: None,
    }]);
    let vis_w = state.right_panel_card_visibility("bot_alpha", 1000);
    assert_eq!(vis_w.active_workers_count, 1);
    assert_eq!(vis_w.working_title, "Working on");
}
fn chat_session(
    id: &str,
    title: &str,
    source: mt_plugin_bots::types::BotSessionSource,
    archived: bool,
    worker_status: Option<&str>,
    updated_at: u64,
) -> BotSessionRecord {
    BotSessionRecord {
        id: id.into(),
        bot_id: "bot_alpha".into(),
        title: title.into(),
        agent: BotAgent::Pi,
        session_id: format!("sess_{id}"),
        created_at: updated_at,
        updated_at,
        source,
        title_auto: None,
        automation_id: None,
        archived,
        worker_id: worker_status.map(|_| format!("wrk_{id}")),
        worker_status: worker_status.map(str::to_string),
        parent_session_id: None,
        worktree_path: None,
        cwd: None,
        extra: Default::default(),
    }
}

/// Fixture bot with Main, a live task thread, an open chat and four
/// finished/archived threads — the shape Bot history has to keep clean.
fn chats_bot() -> BotRecord {
    use mt_plugin_bots::types::BotSessionSource::{Chat, Task};
    let mut bot = fixture_snapshot()
        .bots
        .into_iter()
        .find(|b| b.id == "bot_alpha")
        .expect("fixture bot");
    bot.sessions = vec![
        chat_session("bsess_alpha", "Main", Chat, false, None, 2_000),
        chat_session(
            "task_running",
            "Task: ship the badge fix",
            Task,
            false,
            Some("running"),
            5_000,
        ),
        chat_session("chat_open", "Design notes", Chat, false, None, 4_000),
        chat_session(
            "task_done",
            "Task: old migration",
            Task,
            false,
            Some("completed"),
            3_000,
        ),
        chat_session(
            "task_cancelled",
            "Task: dropped idea",
            Task,
            false,
            Some("cancelled"),
            2_500,
        ),
        chat_session(
            "task_archived",
            "Task: archived thread",
            Task,
            true,
            Some("completed"),
            2_200,
        ),
        chat_session("chat_archived", "Old chat", Chat, true, None, 1_000),
    ];
    bot.main_session_id = Some("bsess_alpha".into());
    bot.active_session_id = Some("bsess_alpha".into());
    bot
}

#[test]
fn bot_history_entries_include_completed_and_archived_but_not_cancelled() {
    let mut state = BotsUiState::new(fixture_snapshot());
    let bot = chats_bot();
    assert_eq!(bot.sessions.len(), 7);
    state
        .snapshot
        .bots
        .iter_mut()
        .find(|b| b.id == "bot_alpha")
        .expect("fixture bot")
        .sessions = bot.sessions.clone();

    let entries = state.bot_history_entries("bot_alpha", 1000);
    let ids: Vec<&str> = entries.iter().map(|e| e.thread_id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "task_running",
            "chat_open",
            "task_done",
            "task_archived",
            "bsess_alpha",
            "chat_archived",
        ]
    );
    assert!(!ids.contains(&"task_cancelled"));
    let done = entries
        .iter()
        .find(|e| e.thread_id == "task_done")
        .expect("completed task in history");
    assert_eq!(done.title, "Task: old migration");
    assert!(done.meta.contains("Task · completed"));
    assert!(done.meta.contains("Pi"));
    assert!(!done.archived);
    assert!(entries
        .iter()
        .any(|e| e.thread_id == "task_archived" && e.archived));
    assert!(entries
        .iter()
        .any(|e| e.thread_id == "chat_archived" && e.archived));

    // Live and unknown worker states stay active; stopped ones are history.
    use mt_plugin_bots::types::BotSessionSource::Task;
    assert!(!is_history_session(&chat_session(
        "t_wait",
        "Task: needs answer",
        Task,
        false,
        Some("waiting_answer"),
        1
    )));
    assert!(!is_history_session(&chat_session(
        "t_unknown",
        "Task: syncing",
        Task,
        false,
        Some("queued"),
        1
    )));
    assert!(is_history_session(&chat_session(
        "t_interrupted",
        "Task: restarted",
        Task,
        false,
        Some("interrupted"),
        1
    )));
}

#[test]
fn right_panel_renders_activity_only_without_chats_tab() {
    let panel = include_str!("../right_panel.rs");
    assert!(!panel.contains("RightPanelMode"));
    assert!(!panel.contains("bots-rp-mode-"));
    assert!(!panel.contains("render_rp_chats_body"));
    assert!(!panel.contains("bots-rp-chats"));
    assert!(!panel.contains("Chats"));
    assert!(panel.contains("render_rp_activity_body"));
    // The workspace top bar owns the single sidebar toggle; the panel must not add a second one.
    assert!(!panel.contains("bots-rp-close"));
    assert!(!panel.contains("bots-rp-topbar"));
    let bar = include_str!("../workspace_bar.rs");
    assert!(bar.contains("bots-topbar-toggle-right-panel"));
    let view = include_str!("../view.rs");
    assert!(!view.contains("rp_chats_search"));
    assert!(!view.contains("RightPanelMode"));
    let state = include_str!("mod.rs");
    assert!(!state.contains("RightPanelMode"));
    assert!(!state.contains("right_panel_chats"));
}

#[test]
fn automation_controls_match_between_main_tab_and_right_panel() {
    let tab = include_str!("../panels/automations.rs");
    let panel = include_str!("../right_panel.rs");
    // Wide Automations tab keeps text buttons, the narrow right panel keeps icons + tooltips,
    // but both dispatch the same actions with the same enable/pause wording.
    assert!(tab.contains("\"Run now\""));
    assert!(panel.contains("IconName::Play, \"Run now\""));
    assert!(tab.contains("if enabled { \"Pause\" } else { \"Enable\" }"));
    assert!(panel.contains("if enabled { \"Pause automation\" } else { \"Enable automation\" }"));
    assert!(tab.contains("BotsAction::RunAutomation { automation_id: id }"));
    assert!(panel.contains("BotsAction::RunAutomation { automation_id: id }"));
    assert!(tab.contains("this.state.automation_toggle_action(&a)"));
    assert!(panel.contains("this.state.automation_toggle_action(&a)"));
}

#[test]
fn profile_subnav_defaults_and_switching() {
    let mut state = BotsUiState::new(fixture_snapshot());
    assert_eq!(state.profile_section, ProfileSection::Overview);
    let labels: Vec<&str> = ProfileSection::ALL.iter().map(|s| s.label()).collect();
    assert_eq!(labels, vec!["Overview", "Skills", "MCP"]);

    state.select_profile_section(ProfileSection::Skills);
    assert_eq!(state.profile_section, ProfileSection::Skills);
    state.select_profile_section(ProfileSection::Mcp);
    assert_eq!(state.profile_section, ProfileSection::Mcp);
    state.select_profile_section(ProfileSection::Overview);
    assert_eq!(state.profile_section, ProfileSection::Overview);
}

fn worker_for(id: &str, status: &str, bot_item_id: Option<&str>) -> BotWorker {
    BotWorker {
        id: id.into(),
        bot_id: "bot_alpha".into(),
        bot_item_id: bot_item_id.map(str::to_string),
        title: format!("Worker {id}"),
        status: status.into(),
        waiting_approval: false,
        created_at: 1,
        stalled: false,
        approval_tool: None,
        pending_question: None,
    }
}

#[test]
fn working_on_dedupes_active_worker_linked_item_and_keeps_unlinked_item() {
    let mut state = BotsUiState::new(fixture_snapshot());
    let mut unlinked = item("bot_alpha", BotItemStatus::Working, "Unlinked task");
    unlinked.id = "item_unlinked".into();
    state.snapshot.items.push(unlinked);
    state.set_workers(vec![worker_for("w-linked", "running", Some("item_work"))]);

    let active = state.active_workers_for_bot("bot_alpha");
    let open = state.open_items_for_bot("bot_alpha", &active, 1000);
    let open_ids: Vec<&str> = open.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(active.len(), 1);
    assert_eq!(open_ids, vec!["item_unlinked"]);
    let vis = state.right_panel_card_visibility("bot_alpha", 1000);
    assert_eq!(vis.active_workers_count, 1);
    assert_eq!(vis.open_items_count, 1);
    assert_eq!(vis.working_title, "Working on");
}

#[test]
fn working_on_keeps_unlinked_active_worker_and_item() {
    let mut state = BotsUiState::new(fixture_snapshot());
    state.set_workers(vec![worker_for("w-free", "running", None)]);
    let active = state.active_workers_for_bot("bot_alpha");
    let open = state.open_items_for_bot("bot_alpha", &active, 1000);
    assert_eq!(active.len(), 1);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].id, "item_work");
    let vis = state.right_panel_card_visibility("bot_alpha", 1000);
    assert_eq!(vis.active_workers_count, 1);
    assert_eq!(vis.open_items_count, 1);
}

#[test]
fn working_on_shows_item_once_linked_worker_finished() {
    let mut state = BotsUiState::new(fixture_snapshot());
    state.set_workers(vec![worker_for("w-done", "done", Some("item_work"))]);
    let active = state.active_workers_for_bot("bot_alpha");
    let open = state.open_items_for_bot("bot_alpha", &active, 1000);
    assert!(active.is_empty());
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].id, "item_work");
    let vis = state.right_panel_card_visibility("bot_alpha", 1000);
    assert_eq!(vis.active_workers_count, 0);
    assert_eq!(vis.open_items_count, 1);
    assert_eq!(vis.working_title, "Open items");
}

#[test]
fn working_on_dedupes_legacy_item_worker_link_without_bot_item_id() {
    let mut state = BotsUiState::new(fixture_snapshot());
    let target = state
        .snapshot
        .items
        .iter_mut()
        .find(|i| i.id == "item_work")
        .expect("fixture working item");
    target.links.push(mt_plugin_bots::types::BotItemLink {
        kind: mt_plugin_bots::types::BotItemLinkKind::Worker,
        r#ref: "w-legacy".into(),
        label: None,
        url: None,
        linked_at: 1,
    });
    state.set_workers(vec![worker_for("w-legacy", "running", None)]);
    let active = state.active_workers_for_bot("bot_alpha");
    let open = state.open_items_for_bot("bot_alpha", &active, 1000);
    assert_eq!(active.len(), 1);
    assert!(open.is_empty());
}

#[test]
fn profile_avatar_popover_toggles_closes_on_select_and_switches_avatar() {
    let mut state = BotsUiState::new(fixture_snapshot());
    assert!(!state.profile_avatar_open);
    state.toggle_profile_avatar_popover();
    assert!(state.profile_avatar_open);
    state.toggle_profile_avatar_popover();
    assert!(!state.profile_avatar_open);
    state.toggle_profile_avatar_popover();
    assert!(state.close_profile_avatar_popover());
    assert!(!state.profile_avatar_open);
    assert!(!state.close_profile_avatar_popover());
    state.toggle_profile_avatar_popover();
    let other = state.snapshot.bots.iter().find(|b| Some(&b.id) != state.selected_bot_id.as_ref()).map(|b| b.id.clone()).expect("second bot");
    assert!(state.select_bot(&other));
    assert!(!state.profile_avatar_open);
    let action = state.set_bot_avatar_action(&other, "🦊").expect("avatar action");
    assert!(matches!(action, crate::actions::BotsAction::UpdateBot(_)));
}

#[test]
fn model_catalog_event_caches_agent_models_and_clears_loading() {
    let mut state = BotsUiState::new(fixture_snapshot());
    state.model_catalog_loading.insert(BotAgent::Pi);
    let models = vec![mt_gpui_chat::model::types::ModelChoice {
        provider: "anthropic".into(), id: "sonnet".into(), name: "Claude Sonnet".into(),
        context_window: None, effort_levels: None,
    }];
    let follow = state.apply_external_event(crate::events::BotsExternalEvent::ModelCatalog { agent: BotAgent::Pi, models: models.clone() }, 0);
    assert!(follow.is_empty());
    assert!(!state.model_catalog_loading.contains(&BotAgent::Pi));
    assert_eq!(state.model_catalogs.get(&BotAgent::Pi), Some(&models));
}
