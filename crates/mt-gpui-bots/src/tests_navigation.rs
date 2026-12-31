//! Headless navigation-click tests for Bots right panel, sidebar, items,
//! automations, triggers and observability entries.

use std::collections::VecDeque;
use std::sync::Arc;

use mt_plugin_bots::types::BotItemLinkKind;

use crate::actions::BotsAction;
use mt_plugin_bots::BotsService;

use crate::backend::SilentAutomationRunner;
use crate::events::BotsViewEvent;
use crate::headless::{fixture_service, fixture_snapshot};
use crate::state::BotsUiState;

const NOW: u64 = 1_700_000_000_000;

fn drain(backend: &Arc<BotsService>, state: &mut BotsUiState, actions: Vec<BotsAction>) {
    let mut q: VecDeque<BotsAction> = actions.into();
    let mut guard = 0;
    while let Some(a) = q.pop_front() {
        guard += 1;
        assert!(guard < 100, "followup loop detected");
        let follow = state.run_sync(backend, a, NOW);
        q.extend(follow);
    }
}

fn loaded() -> (Arc<BotsService>, BotsUiState) {
    let backend = fixture_service();
    let snap = backend.snapshot();
    let mut state = BotsUiState::new(snap);
    drain(&backend, &mut state, vec![BotsAction::Refresh]);
    (backend, state)
}

fn worker_for_nav(id: &str, bot_id: &str, item_id: Option<&str>) -> crate::forms::BotWorker {
    crate::forms::BotWorker {
        id: id.into(),
        bot_id: bot_id.into(),
        bot_item_id: item_id.map(str::to_string),
        title: format!("Worker {id}"),
        status: "running".into(),
        waiting_approval: false,
        created_at: 1,
        stalled: false,
        approval_tool: None,
        pending_question: None,
    }
}

fn task_session_for(
    state: &BotsUiState,
    id: &str,
    worker_id: &str,
) -> mt_plugin_bots::types::BotSessionRecord {
    let bot = state
        .snapshot
        .bots
        .iter()
        .find(|bot| bot.id == "bot_alpha")
        .expect("fixture bot");
    let mut session = bot.sessions[0].clone();
    session.id = id.into();
    session.bot_id = "bot_alpha".into();
    session.title = format!("Task {id}");
    session.session_id = format!("conv-{id}");
    session.source = mt_plugin_bots::types::BotSessionSource::Task;
    session.worker_id = Some(worker_id.into());
    session.worker_status = Some("running".into());
    session.archived = false;
    session.worktree_path = None;
    session.cwd = None;
    session
}

fn state_with_task_thread(id: &str, worker_id: &str) -> BotsUiState {
    let mut snapshot = fixture_snapshot();
    let base = BotsUiState::new(snapshot.clone());
    let task = task_session_for(&base, id, worker_id);
    let bot = snapshot
        .bots
        .iter_mut()
        .find(|bot| bot.id == "bot_alpha")
        .expect("fixture bot");
    bot.sessions.push(task);
    BotsUiState::new(snapshot)
}

#[test]
fn click_session_opens_thread_slot_id_and_selects_chat_tab() {
    let mut state = BotsUiState::new(fixture_snapshot());
    let session = state.selected_bot().unwrap().sessions[0].clone();
    assert_ne!(session.id, session.session_id, "fixture distinguishes slot and conversation ids");
    state.select_workspace_tab(crate::state::BotWorkspaceTab::Items);

    let action = state.click_session("bot_alpha", &session);
    match action {
        BotsAction::SelectSession { bot_id, session_id } => {
            assert_eq!(bot_id, "bot_alpha");
            assert_eq!(session_id, session.id);
        }
        other => panic!("unexpected action: {other:?}"),
    }
    assert_eq!(state.workspace_tab, crate::state::BotWorkspaceTab::Chat);
    let events = state.take_events();
    match events.as_slice() {
        [BotsViewEvent::OpenBotChat { bot_id, session_id }] => {
            assert_eq!(bot_id, "bot_alpha");
            assert_eq!(session_id, &session.id, "OpenBotChat must carry the thread slot id");
        }
        other => panic!("unexpected events: {other:?}"),
    }
}

#[test]
fn click_worker_opens_matching_task_thread_conversation() {
    let mut state = state_with_task_thread("orch-wrk-e2e-a", "wrk-e2e-a");
    state.set_workers(vec![worker_for_nav("wrk-e2e-a", "bot_alpha", None)]);
    state.select_workspace_tab(crate::state::BotWorkspaceTab::Items);

    let target = state.click_worker("bot_alpha", "wrk-e2e-a");
    match target {
        crate::state::BotClickTarget::Chat(BotsAction::SelectSession { bot_id, session_id }) => {
            assert_eq!(bot_id, "bot_alpha");
            assert_eq!(session_id, "orch-wrk-e2e-a");
        }
        other => panic!("expected task thread chat target, got {other:?}"),
    }
    assert_eq!(state.workspace_tab, crate::state::BotWorkspaceTab::Chat);
    let events = state.take_events();
    match events.as_slice() {
        [BotsViewEvent::OpenBotChat { bot_id, session_id }] => {
            assert_eq!(bot_id, "bot_alpha");
            assert_eq!(session_id, "orch-wrk-e2e-a");
        }
        other => panic!("unexpected events: {other:?}"),
    }
    let resolved = state
        .session_for_worker_or_thread("bot_alpha", "wrk-e2e-a")
        .expect("worker id maps to task thread");
    assert_eq!(resolved.id, "orch-wrk-e2e-a");
    assert_eq!(resolved.session_id, "conv-orch-wrk-e2e-a");
    assert_eq!(resolved.worker_id.as_deref(), Some("wrk-e2e-a"));
}

#[test]
fn click_worker_without_task_thread_falls_back_to_worker_overlay() {
    let mut state = BotsUiState::new(fixture_snapshot());
    state.set_workers(vec![worker_for_nav("wrk-free", "bot_alpha", None)]);
    state.select_workspace_tab(crate::state::BotWorkspaceTab::Chat);

    let target = state.click_worker("bot_alpha", "wrk-free");
    assert!(matches!(target, crate::state::BotClickTarget::Worker));
    assert_eq!(state.workspace_tab, crate::state::BotWorkspaceTab::Chat);
    let events = state.take_events();
    match events.as_slice() {
        [BotsViewEvent::OpenWorker { worker_id }] => assert_eq!(worker_id, "wrk-free"),
        other => panic!("unexpected events: {other:?}"),
    }
}

#[test]
fn click_item_with_linked_worker_opens_that_conversation() {
    let mut state = state_with_task_thread("orch-wrk-e2e-a", "wrk-e2e-a");
    state.set_workers(vec![worker_for_nav("wrk-e2e-a", "bot_alpha", Some("item_work"))]);
    let mut item = state
        .snapshot
        .items
        .iter()
        .find(|item| item.id == "item_work")
        .cloned()
        .expect("fixture item");
    item.links.push(mt_plugin_bots::types::BotItemLink {
        kind: BotItemLinkKind::Worker,
        r#ref: "wrk-e2e-a".into(),
        label: None,
        url: None,
        linked_at: 1,
    });
    state.select_workspace_tab(crate::state::BotWorkspaceTab::Automations);

    let target = state.click_item(&item);
    match target {
        crate::state::BotClickTarget::Chat(BotsAction::SelectSession { bot_id, session_id }) => {
            assert_eq!(bot_id, "bot_alpha");
            assert_eq!(session_id, "orch-wrk-e2e-a");
        }
        other => panic!("expected linked worker conversation target, got {other:?}"),
    }
    assert_eq!(state.workspace_tab, crate::state::BotWorkspaceTab::Chat);
    assert!(state.selected_item_id.is_none(), "linked item click skips item detail");
    let events = state.take_events();
    match events.as_slice() {
        [BotsViewEvent::OpenBotChat { bot_id, session_id }] => {
            assert_eq!(bot_id, "bot_alpha");
            assert_eq!(session_id, "orch-wrk-e2e-a");
        }
        other => panic!("unexpected events: {other:?}"),
    }
}

#[test]
fn click_item_linked_worker_without_thread_opens_worker_overlay() {
    let mut state = BotsUiState::new(fixture_snapshot());
    state.set_workers(vec![worker_for_nav("wrk-free", "bot_alpha", None)]);
    let mut item = state
        .snapshot
        .items
        .iter()
        .find(|item| item.id == "item_work")
        .cloned()
        .expect("fixture item");
    item.links.push(mt_plugin_bots::types::BotItemLink {
        kind: BotItemLinkKind::Worker,
        r#ref: "wrk-free".into(),
        label: None,
        url: None,
        linked_at: 1,
    });

    let target = state.click_item(&item);
    assert!(matches!(target, crate::state::BotClickTarget::Worker));
    assert!(state.selected_item_id.is_none());
    let events = state.take_events();
    match events.as_slice() {
        [BotsViewEvent::OpenWorker { worker_id }] => assert_eq!(worker_id, "wrk-free"),
        other => panic!("unexpected events: {other:?}"),
    }
}

#[test]
fn click_item_without_links_opens_item_detail() {
    let mut state = BotsUiState::new(fixture_snapshot());
    let item = state
        .snapshot
        .items
        .iter()
        .find(|item| item.id == "item_work")
        .cloned()
        .expect("fixture item");
    assert!(item.links.is_empty());
    state.select_workspace_tab(crate::state::BotWorkspaceTab::Chat);

    let target = state.click_item(&item);
    assert!(matches!(target, crate::state::BotClickTarget::ItemDetail));
    assert_eq!(state.workspace_tab, crate::state::BotWorkspaceTab::Items);
    assert_eq!(state.selected_item_id.as_deref(), Some("item_work"));
    assert_eq!(state.item_edit.title, item.title);
    assert_eq!(state.item_edit.description, item.description);
    assert!(state.take_events().is_empty());
}

#[test]
fn click_item_with_direct_thread_link_opens_chat_before_item_detail() {
    let mut state = state_with_task_thread("orch-wrk-e2e-a", "wrk-e2e-a");
    let mut item = state
        .snapshot
        .items
        .iter()
        .find(|item| item.id == "item_work")
        .cloned()
        .expect("fixture item");
    item.session_id = Some("conv-orch-wrk-e2e-a".into());

    let target = state.click_item(&item);
    match target {
        crate::state::BotClickTarget::Chat(BotsAction::SelectSession { session_id, .. }) => {
            assert_eq!(session_id, "orch-wrk-e2e-a");
        }
        other => panic!("expected direct thread link target, got {other:?}"),
    }
    assert!(state.selected_item_id.is_none());
    let events = state.take_events();
    match events.as_slice() {
        [BotsViewEvent::OpenBotChat { session_id, .. }] => {
            assert_eq!(session_id, "orch-wrk-e2e-a");
        }
        other => panic!("unexpected events: {other:?}"),
    }
}

#[test]
fn click_automation_opens_automations_tab_and_edit_draft() {
    let mut state = BotsUiState::new(fixture_snapshot());
    let auto = state
        .snapshot
        .automations
        .iter()
        .find(|auto| auto.id == "auto_1")
        .cloned()
        .expect("fixture automation");
    state.select_workspace_tab(crate::state::BotWorkspaceTab::Chat);
    state.start_new_automation();

    state.click_automation(&auto);
    assert_eq!(state.workspace_tab, crate::state::BotWorkspaceTab::Automations);
    assert_eq!(state.automation_draft.editing_id.as_deref(), Some("auto_1"));
    assert_eq!(state.automation_draft.title, auto.title);
    assert_eq!(state.automation_draft.prompt, auto.prompt);
    assert_eq!(state.automation_draft.expr, auto.schedule_expr);
    assert_eq!(state.automation_draft.enabled, auto.enabled);
}

#[test]
fn click_run_opens_run_transcript_detail() {
    let mut state = BotsUiState::new(fixture_snapshot());
    let run = state
        .snapshot
        .runs
        .iter()
        .find(|run| run.id == "run_sched")
        .cloned()
        .expect("fixture run");
    state.select_workspace_tab(crate::state::BotWorkspaceTab::Chat);

    let action = state.click_run(&run);
    assert_eq!(state.workspace_tab, crate::state::BotWorkspaceTab::Automations);
    match action {
        BotsAction::RunTranscriptRead { bot_id, run_id, offset, limit } => {
            assert_eq!(bot_id, "bot_alpha");
            assert_eq!(run_id, "run_sched");
            assert_eq!((offset, limit), (0, 50));
        }
        other => panic!("unexpected action: {other:?}"),
    }
}

#[test]
fn click_knowledge_file_opens_profile_overview_and_read_action() {
    let mut state = BotsUiState::new(fixture_snapshot());
    state.select_workspace_tab(crate::state::BotWorkspaceTab::Items);
    state.select_profile_section(crate::state::ProfileSection::Skills);

    let action = state
        .click_knowledge_file("MEMORY.md")
        .expect("HomeRead action");
    assert_eq!(state.workspace_tab, crate::state::BotWorkspaceTab::Profile);
    assert_eq!(state.profile_section, crate::state::ProfileSection::Overview);
    assert_eq!(state.home_selected.as_deref(), Some("MEMORY.md"));
    match action {
        BotsAction::HomeRead { bot_id, rel_path } => {
            assert_eq!(bot_id, "bot_alpha");
            assert_eq!(rel_path, "MEMORY.md");
        }
        other => panic!("unexpected action: {other:?}"),
    }
}

#[test]
fn click_trigger_loads_trigger_editor_draft() {
    let mut state = BotsUiState::new(fixture_snapshot());
    let trigger = state
        .snapshot
        .triggers
        .iter()
        .find(|trigger| trigger.id == "trig_1")
        .cloned()
        .expect("fixture trigger");

    state.click_trigger(&trigger);
    assert_eq!(state.trigger_edit_id.as_deref(), Some("trig_1"));
    assert_eq!(state.trigger_form.title, trigger.title);
    assert_eq!(state.trigger_form.prompt_template, trigger.prompt_template);
    assert_eq!(state.trigger_form.cooldown, trigger.cooldown_secs.to_string());
}

#[test]
fn click_transcript_hit_opens_run_detail_or_automation_edit() {
    let mut state = BotsUiState::new(fixture_snapshot());
    let run_hit = mt_plugin_bots::observability::BotTranscriptSearchHit {
        source: "run".into(),
        bot_id: Some("bot_alpha".into()),
        bot_name: Some("Alpha Bot".into()),
        group_id: None,
        group_name: None,
        run_id: Some("run_sched".into()),
        automation_id: Some("auto_1".into()),
        role: "user".into(),
        timestamp: 1,
        line_index: 0,
        snippet: "deployment".into(),
    };
    state.open_insights_modal(Some("bot_alpha".into()));
    let action = state
        .click_transcript_hit(&run_hit)
        .expect("run transcript action");
    assert!(!state.insights_open);
    assert_eq!(state.workspace_tab, crate::state::BotWorkspaceTab::Automations);
    match action {
        BotsAction::RunTranscriptRead { bot_id, run_id, .. } => {
            assert_eq!(bot_id, "bot_alpha");
            assert_eq!(run_id, "run_sched");
        }
        other => panic!("unexpected action: {other:?}"),
    }

    let auto_hit = mt_plugin_bots::observability::BotTranscriptSearchHit {
        source: "group".into(),
        bot_id: Some("bot_alpha".into()),
        bot_name: Some("Alpha Bot".into()),
        group_id: Some("grp_1".into()),
        group_name: Some("Release Room".into()),
        run_id: None,
        automation_id: Some("auto_1".into()),
        role: "assistant".into(),
        timestamp: 2,
        line_index: 1,
        snippet: "summary".into(),
    };
    state.start_new_automation();
    state.open_insights_modal(None);
    assert!(state.click_transcript_hit(&auto_hit).is_none());
    assert!(!state.insights_open);
    assert_eq!(state.workspace_tab, crate::state::BotWorkspaceTab::Automations);
    assert_eq!(state.automation_draft.editing_id.as_deref(), Some("auto_1"));
}

#[test]
fn filter_observability_to_bot_targets_that_bot_row() {
    let mut state = BotsUiState::new(fixture_snapshot());
    state.open_insights_modal(None);
    state.filter_observability_to_bot("bot_beta");
    assert_eq!(state.obs_bot_filter.as_deref(), Some("bot_beta"));
    let rows = state.observability_rows();
    assert!(rows.is_empty() || rows.iter().all(|row| row.bot_id == "bot_beta"));
}
fn fixture_backend_on_disk(label: &str) -> (std::path::PathBuf, Arc<BotsService>) {
    let dir = crate::headless::temp_fixture_dir(label).expect("create fixture dir");
    crate::headless::write_fixture(&dir).expect("write fixture store");
    let service = mt_plugin_bots::BotsService::new_for_test(
        dir.clone(),
        Arc::new(SilentAutomationRunner),
    );
    (dir, service)
}

fn fixture_backend_with_task_thread(
    label: &str,
    task_id: &str,
    worker_id: &str,
) -> (std::path::PathBuf, Arc<BotsService>) {
    let dir = crate::headless::temp_fixture_dir(label).expect("create fixture dir");
    crate::headless::write_fixture(&dir).expect("write fixture store");
    let registry_path = dir.join("bots").join("registry.json");
    let text = std::fs::read_to_string(&registry_path).expect("read registry");
    let mut registry: serde_json::Value =
        serde_json::from_str(&text).expect("parse registry json");
    let bots = registry
        .get_mut("bots")
        .and_then(|value| value.as_array_mut())
        .expect("bots array");
    let alpha = bots
        .iter_mut()
        .find(|bot| bot.get("id").and_then(|value| value.as_str()) == Some("bot_alpha"))
        .expect("bot_alpha");
    let sessions = alpha
        .get_mut("sessions")
        .and_then(|value| value.as_array_mut())
        .expect("sessions array");
    let mut task = sessions[0].clone();
    let obj = task.as_object_mut().expect("session object");
    obj.insert("id".into(), task_id.into());
    obj.insert("botId".into(), "bot_alpha".into());
    obj.insert("title".into(), "Task: close me".into());
    obj.insert("sessionId".into(), format!("conv-{task_id}").into());
    obj.insert("source".into(), "task".into());
    obj.insert("workerId".into(), worker_id.into());
    obj.insert("workerStatus".into(), "running".into());
    obj.insert("parentSessionId".into(), "sess_alpha".into());
    sessions.push(task);
    alpha
        .as_object_mut()
        .expect("bot object")
        .insert("activeSessionId".into(), task_id.into());
    std::fs::write(
        &registry_path,
        serde_json::to_string_pretty(&registry).expect("serialize registry"),
    )
    .expect("write registry");
    let service = mt_plugin_bots::BotsService::new_for_test(
        dir.clone(),
        Arc::new(SilentAutomationRunner),
    );
    (dir, service)
}
#[test]
fn main_thread_is_not_closable_while_chat_and_task_rows_are() {
    let snap = fixture_snapshot();
    let bot = snap
        .bots
        .iter()
        .find(|bot| bot.id == "bot_alpha")
        .expect("bot_alpha");
    let main = bot.main_session().expect("Main thread");
    assert!(!crate::thread_tab::session_is_closable(bot, main));

    let mut chat = main.clone();
    chat.id = "bsess_chat".into();
    chat.session_id = "conv-chat".into();
    chat.title = "Chat thread".into();
    chat.source = mt_plugin_bots::types::BotSessionSource::Chat;
    assert!(crate::thread_tab::session_is_closable(bot, &chat));

    let mut task = main.clone();
    task.id = "orch-task".into();
    task.session_id = "conv-task".into();
    task.title = "Task thread".into();
    task.source = mt_plugin_bots::types::BotSessionSource::Task;
    assert!(crate::thread_tab::session_is_closable(bot, &task));
}

#[test]
fn sidebar_close_rejects_main_and_never_opens_or_selects_another_thread() {
    let (backend, mut state) = loaded();
    let (main_id, main_conv) = {
        let bot = state.selected_bot().expect("selected bot");
        let main = bot.main_session().expect("Main thread");
        (main.id.clone(), main.session_id.clone())
    };
    state.select_workspace_tab(crate::state::BotWorkspaceTab::Items);
    let _ = state.take_events();

    assert!(state.is_main_thread_session("bot_alpha", &main_id));
    assert!(state.is_main_thread_session("bot_alpha", &main_conv));
    assert!(state.close_session_by_id("bot_alpha", &main_id).is_none());
    assert!(state.close_session_by_id("bot_alpha", &main_conv).is_none());
    assert!(
        state.take_events().is_empty(),
        "Main close must not emit CloseBotChat or OpenBotChat"
    );
    assert_eq!(state.workspace_tab, crate::state::BotWorkspaceTab::Items);

    // Even a hand-constructed DeleteSession action is refused by the real
    // service and leaves Main active/selected.
    drain(
        &backend,
        &mut state,
        vec![BotsAction::DeleteSession {
            bot_id: "bot_alpha".into(),
            session_id: main_id.clone(),
        }],
    );
    assert!(
        state
            .error
            .as_deref()
            .unwrap_or("")
            .contains("Main thread cannot be closed"),
        "expected refusal deleting Main, got {:?}",
        state.error
    );
    assert!(state
        .selected_bot()
        .unwrap()
        .sessions
        .iter()
        .any(|s| s.id == main_id));
    assert_eq!(
        state.selected_bot().unwrap().active_session_id.as_deref(),
        Some(main_id.as_str())
    );
    assert!(backend.session_delete("bot_alpha", &main_conv).is_err());
}

#[test]
fn sidebar_close_chat_removes_thread_updates_fallbacks_and_persists() {
    let (dir, backend) = fixture_backend_on_disk("chat-close");
    let mut state = BotsUiState::new(backend.snapshot());
    drain(&backend, &mut state, vec![BotsAction::Refresh]);
    let main_id = state
        .selected_bot()
        .unwrap()
        .main_session_id_resolved()
        .expect("Main id")
        .to_string();

    drain(
        &backend,
        &mut state,
        vec![BotsAction::CreateSession {
            bot_id: "bot_alpha".into(),
            title: Some("Side thread".into()),
            agent: None,
        }],
    );
    let (side_id, side_conv) = {
        let side = state
            .selected_bot()
            .unwrap()
            .sessions
            .iter()
            .find(|s| s.title == "Side thread")
            .expect("new chat thread");
        (side.id.clone(), side.session_id.clone())
    };
    assert_eq!(
        state.selected_bot().unwrap().active_session_id.as_deref(),
        Some(side_id.as_str()),
        "new chat thread becomes active"
    );
    state.select_workspace_tab(crate::state::BotWorkspaceTab::Items);
    let _ = state.take_events();

    // The x click / middle-click close helper resolves a conversation alias,
    // queues only CloseBotChat and returns DeleteSession without selecting.
    let action = state
        .close_session_by_id("bot_alpha", &side_conv)
        .expect("chat thread is closable");
    match &action {
        BotsAction::DeleteSession { bot_id, session_id } => {
            assert_eq!(bot_id, "bot_alpha");
            assert_eq!(session_id, &side_id);
        }
        other => panic!("unexpected close action: {other:?}"),
    }
    assert_eq!(
        state.take_events(),
        vec![BotsViewEvent::CloseBotChat {
            session_id: side_id.clone()
        }],
        "x/middle-click close must not also emit OpenBotChat"
    );
    assert_eq!(state.workspace_tab, crate::state::BotWorkspaceTab::Items);

    drain(&backend, &mut state, vec![action]);
    let bot = state.selected_bot().unwrap();
    assert!(bot.sessions.iter().all(|s| s.id != side_id));
    assert_eq!(bot.active_session_id.as_deref(), Some(main_id.as_str()));
    assert!(state.bot_tab_sessions().iter().all(|s| s.id != side_id));
    assert!(state.bot_sessions().iter().all(|s| s.id != side_id));
    assert!(crate::thread_tab::sorted_active_sessions(bot)
        .iter()
        .all(|s| s.id != side_id));
    let history = state.bot_history_entries("bot_alpha", 1000);
    assert!(history.iter().all(|e| e.thread_id != side_id));
    let snap = backend.snapshot();
    let backend_bot = snap.bots.iter().find(|b| b.id == "bot_alpha").unwrap();
    assert!(backend_bot.sessions.iter().all(|s| s.id != side_id));

    // Reloading the persisted registry must not resurrect the deleted chat.
    let reloaded_service = mt_plugin_bots::BotsService::new_for_test(
        dir.clone(),
        Arc::new(SilentAutomationRunner),
    );
    let reloaded_snap = reloaded_service.snapshot();
    let reloaded_bot = reloaded_snap
        .bots
        .iter()
        .find(|b| b.id == "bot_alpha")
        .expect("reloaded bot");
    assert!(reloaded_bot.sessions.iter().all(|s| s.id != side_id));
    assert_eq!(
        reloaded_bot.active_session_id.as_deref(),
        Some(main_id.as_str())
    );
    let reloaded_state = BotsUiState::new(reloaded_snap);
    assert!(reloaded_state
        .bot_tab_sessions()
        .iter()
        .all(|s| s.id != side_id));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sidebar_close_task_archives_hides_everywhere_and_does_not_resurrect() {
    let task_id = "orch-close-task";
    let worker_id = "wrk-close-task";
    let (dir, backend) =
        fixture_backend_with_task_thread("task-close", task_id, worker_id);
    let mut state = BotsUiState::new(backend.snapshot());
    drain(&backend, &mut state, vec![BotsAction::Refresh]);
    let main_id = state
        .selected_bot()
        .unwrap()
        .main_session_id_resolved()
        .expect("Main id")
        .to_string();
    assert_eq!(
        state.selected_bot().unwrap().active_session_id.as_deref(),
        Some(task_id),
        "fixture selects the running Task thread"
    );
    let make_worker = || crate::forms::BotWorker {
        id: worker_id.into(),
        bot_id: "bot_alpha".into(),
        bot_item_id: None,
        title: "Task: close me".into(),
        status: "running".into(),
        waiting_approval: false,
        created_at: 5,
        stalled: false,
        approval_tool: None,
        pending_question: None,
    };
    state.set_workers(vec![make_worker()]);
    let bot = state.selected_bot().unwrap().clone();
    assert!(crate::thread_tab::sorted_active_sessions(&bot)
        .iter()
        .any(|s| s.id == task_id));
    assert!(state.bot_tab_sessions().iter().any(|s| s.id == task_id));
    assert!(state
        .bot_history_entries("bot_alpha", 1000)
        .iter()
        .any(|e| e.thread_id == task_id));
    assert!(
        state.sidebar_workers_for_bot("bot_alpha").is_empty(),
        "live worker is represented by its Task thread, not a duplicate row"
    );

    state.select_workspace_tab(crate::state::BotWorkspaceTab::Items);
    let _ = state.take_events();
    let action = state
        .close_session_by_id("bot_alpha", task_id)
        .expect("task thread is closable");
    match &action {
        BotsAction::DeleteSession { bot_id, session_id } => {
            assert_eq!(bot_id, "bot_alpha");
            assert_eq!(session_id, task_id);
        }
        other => panic!("unexpected close action: {other:?}"),
    }
    assert_eq!(
        state.take_events(),
        vec![BotsViewEvent::CloseBotChat {
            session_id: task_id.into()
        }],
        "x/middle-click close must not also emit OpenBotChat"
    );
    assert_eq!(state.workspace_tab, crate::state::BotWorkspaceTab::Items);

    drain(&backend, &mut state, vec![action]);
    let snap = backend.snapshot();
    let backend_bot = snap.bots.iter().find(|b| b.id == "bot_alpha").unwrap();
    let archived_task = backend_bot
        .sessions
        .iter()
        .find(|s| s.id == task_id)
        .expect("closing a Task archives it into history");
    assert!(archived_task.archived);

    let bot = state.selected_bot().unwrap().clone();
    assert_eq!(bot.active_session_id.as_deref(), Some(main_id.as_str()));
    assert!(bot.sessions.iter().any(|s| s.id == main_id && !s.archived));
    assert!(state.bot_tab_sessions().iter().all(|s| s.id != task_id));
    assert!(crate::thread_tab::sorted_active_sessions(&bot)
        .iter()
        .all(|s| s.id != task_id));
    let history = state.bot_history_entries("bot_alpha", 1000);
    assert!(history
        .iter()
        .any(|e| e.thread_id == task_id && e.archived));

    // The still-running worker must not reappear as a live sidebar row after
    // its Task thread is closed, and the archived session must stay hidden.
    state.set_workers(vec![make_worker()]);
    assert!(state.sidebar_workers_for_bot("bot_alpha").is_empty());

    // Reloading the persisted registry keeps the Task archived, keeps Main
    // active, and never revives the closed thread in active lists.
    let reloaded_service = mt_plugin_bots::BotsService::new_for_test(
        dir.clone(),
        Arc::new(SilentAutomationRunner),
    );
    let reloaded_snap = reloaded_service.snapshot();
    let reloaded_bot = reloaded_snap
        .bots
        .iter()
        .find(|b| b.id == "bot_alpha")
        .expect("reloaded bot");
    assert!(reloaded_bot
        .sessions
        .iter()
        .any(|s| s.id == task_id && s.archived));
    assert_eq!(
        reloaded_bot.active_session_id.as_deref(),
        Some(main_id.as_str())
    );
    let reloaded_state = BotsUiState::new(reloaded_snap);
    assert!(reloaded_state
        .bot_tab_sessions()
        .iter()
        .all(|s| s.id != task_id));
    let reloaded_selected = reloaded_state.selected_bot().unwrap();
    assert!(crate::thread_tab::sorted_active_sessions(reloaded_selected)
        .iter()
        .all(|s| s.id != task_id));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn thread_context_marks_only_main_thread_as_main() {
    let mut state = state_with_task_thread("orch-wrk-e2e-a", "wrk-e2e-a");
    let bot = state
        .snapshot
        .bots
        .iter_mut()
        .find(|b| b.id == "bot_alpha")
        .expect("fixture bot");
    let mut chat = bot
        .sessions
        .iter()
        .find(|s| s.id == "bsess_alpha")
        .expect("fixture Main")
        .clone();
    chat.id = "bsess_chat".into();
    chat.session_id = "sess_chat".into();
    chat.title = "Side chat".into();
    chat.archived = false;
    bot.sessions.push(chat);

    let main = state
        .thread_context("bot_alpha", "bsess_alpha")
        .expect("Main context");
    assert!(main.is_main);
    let normal_chat = state
        .thread_context("bot_alpha", "bsess_chat")
        .expect("normal chat context");
    assert!(!normal_chat.is_main);
    let task = state
        .thread_context("bot_alpha", "orch-wrk-e2e-a")
        .expect("Task context");
    assert!(!task.is_main);
}

#[test]
fn quick_reset_main_action_switches_to_new_main_and_closes_old_chat_tab() {
    let (backend, mut state) = loaded();
    let old_main_id = state
        .selected_bot()
        .unwrap()
        .main_session_id
        .clone()
        .expect("fixture Main id");
    let _ = state.take_events();
    state.select_workspace_tab(crate::state::BotWorkspaceTab::Items);
    let action = state.reset_main_action("bot_alpha");
    assert!(matches!(
        &action,
        BotsAction::ResetMainSession { bot_id } if bot_id == "bot_alpha"
    ));
    assert_eq!(state.workspace_tab, crate::state::BotWorkspaceTab::Chat);
    drain(&backend, &mut state, vec![action]);
    assert!(state.error.is_none(), "{:?}", state.error);
    let bot = state.selected_bot().unwrap();
    let new_main_id = bot.main_session_id.clone().expect("new Main id");
    assert_ne!(new_main_id, old_main_id);
    assert_eq!(
        bot.active_session_id.as_deref(),
        Some(new_main_id.as_str()),
        "quick reset switches to the new Main thread"
    );
    let old_main = bot
        .sessions
        .iter()
        .find(|s| s.id == old_main_id)
        .expect("archived old Main");
    assert!(old_main.archived);
    assert_eq!(old_main.title, "Main (archived)");
    let events = state.take_events();
    let close_at = events
        .iter()
        .position(|event| {
            matches!(
                event,
                BotsViewEvent::CloseBotChat { session_id } if session_id == &old_main_id
            )
        })
        .expect("old Main host chat tab must close");
    let open_at = events
        .iter()
        .position(|event| {
            matches!(
                event,
                BotsViewEvent::OpenBotChat { bot_id, session_id }
                    if bot_id == "bot_alpha" && session_id == &new_main_id
            )
        })
        .expect("new Main host chat tab must open");
    assert!(close_at < open_at, "close old Main before opening new Main: {events:?}");
}

#[test]
fn bot_threads_live_in_the_window_titlebar_and_main_stays_unclosable() {
    // The thread strip is drawn by the host in the window title bar, next to
    // the project's session tabs; the second bar only switches sub-views.
    let bar = include_str!("workspace_bar.rs");
    let tab = include_str!("thread_tab.rs");
    assert!(bar.contains("pub fn render_titlebar_threads"));
    assert!(
        !bar.contains("bots-topbar-thread-list"),
        "the sub-view bar must not carry a second thread strip"
    );
    // Middle-click close stays bound to closable chips only, and Main is never
    // closable (pinned first, no `x`, no middle-click).
    assert!(tab.contains("MouseButton::Middle"));
    assert!(tab.contains("let closable = args.closable && !is_main;"));
    // The shared chip keeps every strip identical.
    assert!(tab.contains("tab_chip("));
    assert!(bar.contains("tab_strip("));
}

#[test]
fn bot_titlebar_has_a_single_plus_that_opens_the_agent_menu() {
    let bar = include_str!("workspace_bar.rs");
    let strip = bar
        .split("pub fn render_titlebar_threads")
        .nth(1)
        .and_then(|rest| rest.split("pub(crate) fn render_workspace_topbar").next())
        .unwrap_or_default();
    assert!(!strip.is_empty(), "bot titlebar strip source not found");
    assert_eq!(
        strip.matches("tab_chip_new_button").count(),
        1,
        "the bot titlebar has one + button, never + and ▾"
    );
    assert!(
        !bar.contains("tab_chip_menu_button"),
        "the separate dropdown button is removed from the bot titlebar"
    );
    assert!(
        !bar.contains("bots-topbar-new-thread-agent"),
        "the old ▾ button id is gone"
    );
    assert!(
        !strip.contains("BotsAction::CreateSession"),
        "the + button opens the agent picker instead of bypassing it"
    );
    assert!(strip.contains("TopBarMenu::NewThreadAgent"));
    assert!(
        strip.contains("Some(TopBarMenu::NewThreadAgent(_, _)) => None"),
        "clicking + again closes the agent menu"
    );
    assert!(
        strip.contains("_ => Some(TopBarMenu::NewThreadAgent(x, y))"),
        "clicking + opens the agent menu at the pointer"
    );
    // The popup keeps its anchor, per-agent rows and session creation.
    assert!(bar.contains("TopBarMenu::NewThreadAgent(x, y) => (x, y, Anchor::TopLeft)"));
    for id in ["topbar-new-agent-pi", "topbar-new-agent-claude", "topbar-new-agent-codex"] {
        assert!(bar.contains(id), "agent menu row {id} missing");
    }
    assert!(bar.contains("format!(\"New {} chat\", agent_display_name(agent))"));
    assert!(bar.contains("agent: Some(agent)"));
}

#[test]
fn failed_worker_stopped_and_cli_thread_close_hide_from_all_surfaces_and_emit_close_bot_chat() {
    let mut snap = fixture_snapshot();
    let base = snap
        .bots
        .iter()
        .find(|b| b.id == "bot_alpha")
        .unwrap()
        .sessions[0]
        .clone();
    let mut side_chat = base.clone();
    side_chat.id = "bsess_side".into();
    side_chat.session_id = "conv_side".into();
    side_chat.title = "Side chat".into();
    side_chat.source = mt_plugin_bots::types::BotSessionSource::Chat;
    side_chat.worker_id = None;
    side_chat.worker_status = None;

    let make_task = |id: &str, worker_id: &str, status: &str| {
        let mut s = base.clone();
        s.id = id.into();
        s.session_id = format!("conv-{id}");
        s.title = format!("Task {id}");
        s.source = mt_plugin_bots::types::BotSessionSource::Task;
        s.worker_id = Some(worker_id.into());
        s.worker_status = Some(status.into());
        s.archived = false;
        s
    };

    let running_task = make_task("orch-wrk-run", "wrk-run", "running");
    let failed_task = make_task("orch-wrk-fail", "wrk-fail", "failed");
    {
        let bot = snap.bots.iter_mut().find(|b| b.id == "bot_alpha").unwrap();
        bot.sessions.push(side_chat);
        bot.sessions.push(running_task);
        bot.sessions.push(failed_task);
        bot.active_session_id = Some("orch-wrk-fail".into());
    }

    let mut state = BotsUiState::new(snap);
    let _ = state.take_events();

    // 1. Both running and failed workers are stopped (`mt-orch stop`): backend removes both Task
    //    sessions and set_workers drops cancelled workers (even if waiting_approval).
    state.set_workers(vec![
        crate::forms::BotWorker {
            id: "wrk-run".into(),
            bot_id: "bot_alpha".into(),
            bot_item_id: None,
            title: "Stopped running".into(),
            status: "cancelled".into(),
            waiting_approval: true,
            created_at: 10,
            stalled: false,
            approval_tool: None,
            pending_question: None,
        },
        crate::forms::BotWorker {
            id: "wrk-fail".into(),
            bot_id: "bot_alpha".into(),
            bot_item_id: None,
            title: "Stopped failed".into(),
            status: "stopped".into(),
            waiting_approval: false,
            created_at: 11,
            stalled: false,
            approval_tool: None,
            pending_question: None,
        },
    ]);
    let mut after_stop = state.snapshot.clone();
    {
        let bot = after_stop.bots.iter_mut().find(|b| b.id == "bot_alpha").unwrap();
        bot.sessions
            .retain(|s| s.id != "orch-wrk-run" && s.id != "orch-wrk-fail");
        bot.active_session_id = Some("bsess_alpha".into());
    }
    state.apply_snapshot_at(after_stop, 1_700_000_000_000);
    let stop_close_ids: Vec<String> = state
        .take_events()
        .into_iter()
        .filter_map(|ev| match ev {
            BotsViewEvent::CloseBotChat { session_id } => Some(session_id),
            _ => None,
        })
        .collect();
    assert!(stop_close_ids.iter().any(|id| id == "orch-wrk-run"));
    assert!(stop_close_ids.iter().any(|id| id == "orch-wrk-fail"));

    // Verify neither stopped worker appears in sidebar, titlebar tabs, Working on, or History entries.
    let bot = state.selected_bot().unwrap().clone();
    assert!(crate::thread_tab::sorted_active_sessions(&bot)
        .iter()
        .all(|s| s.id != "orch-wrk-run" && s.id != "orch-wrk-fail"));
    assert!(state.sidebar_workers_for_bot("bot_alpha").is_empty());
    assert!(state
        .bot_tab_sessions()
        .iter()
        .all(|s| s.id != "orch-wrk-run" && s.id != "orch-wrk-fail"));
    assert!(state.active_workers_for_bot("bot_alpha").is_empty());
    assert!(state.workers_for_bot("bot_alpha").is_empty());
    let history = state.bot_history_entries("bot_alpha", 1000);
    assert!(history
        .iter()
        .all(|e| e.thread_id != "orch-wrk-run" && e.thread_id != "orch-wrk-fail"));

    // 2. External CLI close (`mt-bot thread close --id bsess_side`) removes a normal Chat thread:
    //    `apply_snapshot_at` must also emit `CloseBotChat` for the closed Chat tab.
    let mut after_cli_close = state.snapshot.clone();
    {
        let bot = after_cli_close
            .bots
            .iter_mut()
            .find(|b| b.id == "bot_alpha")
            .unwrap();
        bot.sessions.retain(|s| s.id != "bsess_side");
    }
    state.apply_snapshot_at(after_cli_close, 1_700_000_000_001);
    let cli_close_ids: Vec<String> = state
        .take_events()
        .into_iter()
        .filter_map(|ev| match ev {
            BotsViewEvent::CloseBotChat { session_id } => Some(session_id),
            _ => None,
        })
        .collect();
    assert_eq!(cli_close_ids, vec!["bsess_side".to_string()]);
}


#[test]
fn opened_completed_task_tab_stays_visible_after_switching_away_until_closed() {
    let mut state = state_with_task_thread("orch-wrk-done", "wrk-done");
    let (main_id, task_id) = {
        let bot = state
            .snapshot
            .bots
            .iter_mut()
            .find(|b| b.id == "bot_alpha")
            .unwrap();
        let main = bot.main_session_id_resolved().unwrap().to_string();
        if let Some(task) = bot.sessions.iter_mut().find(|s| s.id == "orch-wrk-done") {
            task.worker_status = Some("completed".into());
        }
        bot.active_session_id = Some(main.clone());
        (main, "orch-wrk-done".to_string())
    };
    assert!(
        state.bot_tab_sessions().iter().all(|s| s.id != task_id),
        "completed task stays hidden until the owner opens it"
    );

    // Opening it from History/sidebar reports it as the active session.
    let mut opened = state.snapshot.clone();
    opened
        .bots
        .iter_mut()
        .find(|b| b.id == "bot_alpha")
        .unwrap()
        .active_session_id = Some(task_id.clone());
    state.apply_snapshot_at(opened, NOW);
    assert!(state.bot_tab_sessions().iter().any(|s| s.id == task_id));

    // Switching to another tab must not make the opened tab disappear.
    let mut back = state.snapshot.clone();
    back.bots
        .iter_mut()
        .find(|b| b.id == "bot_alpha")
        .unwrap()
        .active_session_id = Some(main_id.clone());
    state.apply_snapshot_at(back, NOW + 1);
    assert!(
        state.bot_tab_sessions().iter().any(|s| s.id == task_id),
        "opened completed task tab must stay in the strip after switching away"
    );
    let proj = state.bot_projection("bot_alpha", NOW + 1).unwrap();
    assert!(proj
        .sidebar_threads
        .iter()
        .any(|t| t.session.id == task_id));
    assert!(state.bot_tab_sessions().iter().any(|s| s.id == main_id));

    // Closing (archiving) the task hides it and forgets the opened mark.
    let mut closed = state.snapshot.clone();
    let bot = closed
        .bots
        .iter_mut()
        .find(|b| b.id == "bot_alpha")
        .unwrap();
    bot.sessions
        .iter_mut()
        .find(|s| s.id == task_id)
        .unwrap()
        .archived = true;
    bot.active_session_id = Some(main_id.clone());
    state.apply_snapshot_at(closed, NOW + 2);
    assert!(state.bot_tab_sessions().iter().all(|s| s.id != task_id));
    assert!(!state.opened_history_threads.contains(&task_id));
}

#[test]
fn completed_task_stays_in_history_and_only_appears_in_sidebar_and_tabs_while_active() {
    let mut state = state_with_task_thread("orch-wrk-done", "wrk-done");
    let main_id = {
        let bot = state
            .snapshot
            .bots
            .iter_mut()
            .find(|b| b.id == "bot_alpha")
            .unwrap();
        let main = bot.main_session_id_resolved().unwrap().to_string();
        if let Some(task) = bot.sessions.iter_mut().find(|s| s.id == "orch-wrk-done") {
            task.worker_status = Some("completed".into());
        }
        bot.active_session_id = Some(main.clone());
        main
    };

    // Default (Main active): completed task is hidden from sidebar & tab strip, present in History.
    let bot = state.selected_bot().unwrap().clone();
    assert!(crate::thread_tab::sorted_active_sessions(&bot)
        .iter()
        .all(|s| s.id != "orch-wrk-done"));
    assert!(state.bot_tab_sessions().iter().all(|s| s.id != "orch-wrk-done"));
    let history = state.bot_history_entries("bot_alpha", 1000);
    assert!(history.iter().any(|e| e.thread_id == "orch-wrk-done"));
    assert!(history.iter().all(|e| e.thread_id != "orch-wrk-done" || !e.archived));

    // User opens completed task from History: appears in sidebar & tabs while active.
    state
        .snapshot
        .bots
        .iter_mut()
        .find(|b| b.id == "bot_alpha")
        .unwrap()
        .active_session_id = Some("orch-wrk-done".into());
    let bot = state.selected_bot().unwrap().clone();
    assert!(crate::thread_tab::sorted_active_sessions(&bot)
        .iter()
        .any(|s| s.id == "orch-wrk-done"));
    assert!(state.bot_tab_sessions().iter().any(|s| s.id == "orch-wrk-done"));
    assert!(state
        .bot_history_entries("bot_alpha", 1000)
        .iter()
        .any(|e| e.thread_id == "orch-wrk-done"));

    // Navigating back to Main hides completed task from sidebar & tabs again.
    state
        .snapshot
        .bots
        .iter_mut()
        .find(|b| b.id == "bot_alpha")
        .unwrap()
        .active_session_id = Some(main_id);
    let bot = state.selected_bot().unwrap().clone();
    assert!(crate::thread_tab::sorted_active_sessions(&bot)
        .iter()
        .all(|s| s.id != "orch-wrk-done"));
    assert!(state.bot_tab_sessions().iter().all(|s| s.id != "orch-wrk-done"));
}

#[test]
fn external_main_reset_snapshot_closes_old_main_and_opens_new_main_once() {
    let (backend, mut state) = loaded();
    let old_main = state
        .selected_bot()
        .unwrap()
        .main_session_id_resolved()
        .expect("old Main")
        .to_string();
    let _ = state.take_events();

    // Simulates `mt-bot main reset` / plugin changed refresh: no UI
    // ResetMainSession outcome, only a fresh snapshot arrives.
    let new_main = backend.session_reset_main("bot_alpha").unwrap();
    state.apply_snapshot_at(backend.snapshot(), NOW + 10);

    let events = state.take_events();
    let close_at = events
        .iter()
        .position(|e| matches!(e, BotsViewEvent::CloseBotChat { session_id } if session_id == &old_main))
        .unwrap_or_else(|| panic!("old Main chat must close on external reset: {events:?}"));
    let open_at = events
        .iter()
        .position(|e| matches!(e, BotsViewEvent::OpenBotChat { bot_id, session_id } if bot_id == "bot_alpha" && session_id == &new_main.id))
        .unwrap_or_else(|| panic!("new Main chat must open on external reset: {events:?}"));
    assert!(close_at < open_at, "close old Main before opening new Main: {events:?}");
    assert_eq!(
        events.iter().filter(|e| matches!(e, BotsViewEvent::CloseBotChat { session_id } if session_id == &old_main)).count(),
        1,
        "old Main close emitted once: {events:?}"
    );
    assert_eq!(
        events.iter().filter(|e| matches!(e, BotsViewEvent::OpenBotChat { session_id, .. } if session_id == &new_main.id)).count(),
        1,
        "new Main open emitted once: {events:?}"
    );

    let bot = state.selected_bot().unwrap();
    assert_eq!(bot.main_session_id_resolved(), Some(new_main.id.as_str()));
    assert_eq!(bot.active_session_id.as_deref(), Some(new_main.id.as_str()));
    let proj = state.selected_bot_projection(NOW + 10).unwrap();
    let sidebar: Vec<&str> = proj
        .sidebar_threads
        .iter()
        .map(|t| t.session.id.as_str())
        .collect();
    assert_eq!(sidebar, vec![new_main.id.as_str()]);
    let history = state.bot_history_entries("bot_alpha", NOW + 10);
    assert!(history.iter().any(|e| e.thread_id == old_main && e.archived));
}

#[test]
fn continuation_session_uses_source_cwd_and_sends_prompt() {
    let (backend, mut state) = loaded();
    let cwd = "C:/work/project-a".to_string();
    drain(
        &backend,
        &mut state,
        vec![BotsAction::CreateContinuationSession {
            bot_id: "bot_alpha".into(),
            title: Some("Continued work".into()),
            agent: Some(mt_plugin_bots::types::BotAgent::Claude),
            cwd: Some(cwd.clone()),
            prompt: "handoff prompt".into(),
        }],
    );
    assert!(state.error.is_none(), "{:?}", state.error);
    let session = state
        .selected_bot()
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.title == "Continued work")
        .expect("continuation thread")
        .clone();
    assert_eq!(session.cwd.as_deref(), Some(cwd.as_str()));
    let ctx = state.thread_context("bot_alpha", &session.id).unwrap();
    assert_eq!(ctx.cwd, cwd);
    let events = state.take_events();
    let prompt = events
        .iter()
        .find_map(|e| match e {
            BotsViewEvent::ContinueInChat { session_id, text, .. } if session_id == &session.id => {
                text.clone()
            }
            _ => None,
        })
        .expect("ContinueInChat carries the handoff prompt");
    assert_eq!(prompt, "handoff prompt");
    assert!(events.iter().any(|e| matches!(
        e,
        BotsViewEvent::OpenBotChat { session_id, .. } if session_id == &session.id
    )));
}
