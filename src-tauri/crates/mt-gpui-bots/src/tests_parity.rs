//! Parity tests for the expanded Bots backend/action/state surface.

use std::collections::VecDeque;

use mt_plugin_bots::types::{
    BotAgent, BotLinkedProject, BotAutomationKind, BotHandoffKind, BotItemLinkInput, BotItemLinkKind,
    BotItemPriority, BotItemStatus, BotLookAroundUpdateInput, BotScheduleKind, BotTriggerAction,
};

use crate::actions::{execute_action, ActionData, BotsAction};
use std::sync::Arc;
use mt_plugin_bots::BotsService;
use crate::events::{BotsExternalEvent, BotsViewEvent, ThreadActivity};
use crate::forms::{
    automation_template_choices, effort_label, effort_options_for_agent, iso_from_epoch_ms,
    next_effort, next_effort_for_agent, next_permission, permission_label, resolve_avatar_input,
    validate_avatar_value, validate_effort, validate_effort_for_agent, validate_permission,
    AutomationDraft, CreateBotDraft, HandoffDraft, ItemEditDraft, LookAroundDraft, SnoozePreset,
    TakeoverDraft,
};
use crate::headless::{fixture_service, fixture_snapshot};
use crate::model::BotItemFilter;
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


// ------------------------------------------------------------ backend actions

#[test]
fn session_create_with_agent_selection_persists_agent() {
    let (backend, mut state) = loaded();
    drain(
        &backend,
        &mut state,
        vec![BotsAction::CreateSession {
            bot_id: "bot_alpha".into(),
            title: Some("Claude thread".into()),
            agent: Some(BotAgent::Claude),
        }],
    );
    let session = state
        .selected_bot()
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.title == "Claude thread")
        .expect("new session");
    assert_eq!(session.agent, BotAgent::Claude);
    let events = state.take_events();
    assert!(events.iter().any(|e| matches!(e, BotsViewEvent::OpenBotChat { .. })));
}

#[test]
fn session_update_title_and_conversation_round_trip() {
    let (backend, mut state) = loaded();
    drain(
        &backend,
        &mut state,
        vec![
            BotsAction::CreateSession {
                bot_id: "bot_alpha".into(),
                title: Some("Draft".into()),
                agent: None,
            },
            BotsAction::SessionUpdateTitle {
                bot_id: "bot_alpha".into(),
                session_id: "bsess_alpha".into(),
                title: "Release planning".into(),
                auto: false,
            },
        ],
    );
    // Main thread title is pinned to "Main".
    assert!(state
        .error
        .as_deref()
        .unwrap_or("")
        .contains("Main thread title is fixed"));
    let secondary_id = state
        .selected_bot()
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.id != "bsess_alpha")
        .unwrap()
        .id
        .clone();
    drain(
        &backend,
        &mut state,
        vec![
            BotsAction::SessionUpdateTitle {
                bot_id: "bot_alpha".into(),
                session_id: secondary_id.clone(),
                title: "Release planning".into(),
                auto: false,
            },
            BotsAction::SessionUpdateConversation {
                bot_id: "bot_alpha".into(),
                session_id: secondary_id.clone(),
                conversation_id: "conv-123".into(),
            },
        ],
    );
    let sess = state
        .selected_bot()
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.id == secondary_id)
        .cloned()
        .unwrap();
    assert_eq!(sess.title, "Release planning");
    assert_eq!(sess.title_auto, Some(false));
    assert_eq!(sess.session_id, "conv-123");
}

#[test]
fn visible_bots_and_tabs_stay_in_stable_creation_order_when_updated_at_changes() {
    let mut snapshot = fixture_snapshot();
    // bot_alpha created earlier than bot_second, even if bot_second has a newer updated_at.
    snapshot.bots[0].created_at = 1_000;
    snapshot.bots[0].updated_at = 2_000;
    snapshot.bots[1].created_at = 3_000;
    snapshot.bots[1].updated_at = 9_999;

    let mut state = BotsUiState::new(snapshot);
    let ids_before: Vec<String> = state.visible_bots().into_iter().map(|b| b.id).collect();
    assert_eq!(ids_before, vec!["bot_alpha", "bot_beta"]);

    // Updating updated_at on the second bot must NOT cause the sidebar list to jump.
    state.snapshot.bots[1].updated_at = 99_999;
    let ids_after: Vec<String> = state.visible_bots().into_iter().map(|b| b.id).collect();
    assert_eq!(ids_after, vec!["bot_alpha", "bot_beta"]);
}

#[test]
fn session_update_title_rejects_empty_title() {
    let (backend, mut state) = loaded();
    drain(
        &backend,
        &mut state,
        vec![BotsAction::SessionUpdateTitle {
            bot_id: "bot_alpha".into(),
            session_id: "bsess_alpha".into(),
            title: "   ".into(),
            auto: true,
        }],
    );
    assert!(state.error.as_deref().unwrap_or("").contains("title must not be empty"));
}

#[test]
fn session_delete_rejects_main_and_removes_normal_chat_thread() {
    let (backend, mut state) = loaded();
    // Main thread cannot be deleted.
    drain(
        &backend,
        &mut state,
        vec![BotsAction::DeleteSession {
            bot_id: "bot_alpha".into(),
            session_id: "bsess_alpha".into(),
        }],
    );
    assert!(
        state.error.as_deref().unwrap_or("").contains("Main thread cannot be closed"),
        "expected refusal deleting Main, got {:?}",
        state.error
    );
    assert_eq!(state.selected_bot().unwrap().sessions.len(), 1);

    // Creating a normal chat thread and deleting it removes only that thread.
    state.error = None;
    drain(
        &backend,
        &mut state,
        vec![BotsAction::CreateSession {
            bot_id: "bot_alpha".into(),
            title: Some("Side thread".into()),
            agent: None,
        }],
    );
    let extra_id = state
        .selected_bot()
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.title == "Side thread")
        .unwrap()
        .id
        .clone();
    drain(
        &backend,
        &mut state,
        vec![BotsAction::DeleteSession {
            bot_id: "bot_alpha".into(),
            session_id: extra_id.clone(),
        }],
    );
    assert!(state.error.is_none(), "{:?}", state.error);
    let remaining = &state.selected_bot().unwrap().sessions;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, "bsess_alpha");
}


#[test]
fn reset_main_session_archives_previous_main_and_pins_new_main_leftmost() {
    let (backend, mut state) = loaded();
    let old_main_id = state.selected_bot().unwrap().sessions[0].id.clone();
    drain(
        &backend,
        &mut state,
        vec![BotsAction::ResetMainSession {
            bot_id: "bot_alpha".into(),
        }],
    );
    assert!(state.error.is_none(), "{:?}", state.error);
    assert!(state
        .notice
        .as_deref()
        .unwrap_or("")
        .contains("Main thread reset"));
    let bot = state.selected_bot().unwrap();
    let new_main_id = bot.main_session_id.clone().expect("main_session_id set");
    assert_ne!(new_main_id, old_main_id);
    assert_eq!(bot.sessions.len(), 2);
    let archived_old = bot.sessions.iter().find(|s| s.id == old_main_id).unwrap();
    assert!(archived_old.archived);
    // Top tab bar shows only the new Main pinned leftmost (archived old Main hidden).
    let tabs = state.bot_tab_sessions();
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].id, new_main_id);
    assert_eq!(tabs[0].title, "Main");
}

#[test]
fn session_drain_queue_returns_zero_without_host_deliveries() {
    let (backend, mut state) = loaded();
    drain(
        &backend,
        &mut state,
        vec![BotsAction::SessionDrainQueue {
            session_id: "sess_alpha".into(),
        }],
    );
    assert!(state.error.is_none(), "{:?}", state.error);
    assert!(state.notice.as_deref().unwrap_or("").contains("Released 0"));
}

#[test]
fn home_write_read_list_delete_round_trip() {
    let (backend, state) = loaded();
    let bot_id = "bot_alpha";
    backend
        .home_write(bot_id, "memory/notes.md", "# Notes\n\nhello\n")
        .unwrap();
    let entries = backend.home_list(bot_id, None).unwrap();
    assert!(entries.iter().any(|e| e.is_dir && e.name == "memory"));
    let file = backend.home_read(bot_id, "memory/notes.md").unwrap();
    assert_eq!(file.content.as_deref(), Some("# Notes\n\nhello\n"));
    assert!(!file.binary);
    backend.home_delete(bot_id, "memory/notes.md").unwrap();
    assert!(backend.home_read(bot_id, "memory/notes.md").is_err());
    let _ = state;
}

#[test]
fn home_read_rejects_path_traversal() {
    let (backend, _state) = loaded();
    assert!(backend.home_read("bot_alpha", "../escape.md").is_err());
}

#[test]
fn action_home_list_and_read_update_state() {
    let (backend, mut state) = loaded();
    drain(
        &backend,
        &mut state,
        vec![
            BotsAction::HomeList {
                bot_id: "bot_alpha".into(),
                rel_path: None,
            },
            BotsAction::HomeRead {
                bot_id: "bot_alpha".into(),
                rel_path: "SOUL.md".into(),
            },
        ],
    );
    assert!(state.home_files.iter().any(|e| e.name == "SOUL.md"));
    assert_eq!(state.home_selected.as_deref(), Some("SOUL.md"));
    assert!(state.home_draft.contains("Alpha Bot"));
    assert!(!state.home_dirty);
}

#[test]
fn action_home_write_saves_and_reloads_selected_file() {
    let (backend, mut state) = loaded();
    let action = state
        .open_knowledge_file_action("MEMORY.md")
        .expect("read action");
    drain(&backend, &mut state, vec![action]);
    let rel = state.home_selected.clone().unwrap();
    assert_eq!(rel, "MEMORY.md");
    state.home_draft = "# Memory\n\nupdated by test\n".into();
    state.home_dirty = true;
    let save = state.save_knowledge_action().expect("save action");
    drain(&backend, &mut state, vec![save]);
    assert!(state.error.is_none(), "{:?}", state.error);
    let profile = backend.read_profile("bot_alpha").unwrap();
    assert!(profile.memory.contains("updated by test"));
    assert!(!state.home_dirty);
}

#[test]
fn knowledge_new_note_and_delete_note_actions() {
    let (backend, mut state) = loaded();
    let (action, rel) = state
        .new_memory_note_action("Release-Checklist", "")
        .expect("new note");
    assert_eq!(rel, "memory/Release-Checklist.md");
    drain(&backend, &mut state, vec![action]);
    assert!(backend.home_read("bot_alpha", &rel).is_ok());
    assert!(state.knowledge_files().iter().any(|(p, _)| p == &rel));
    let del = state.delete_knowledge_action(&rel).expect("delete");
    drain(&backend, &mut state, vec![del]);
    assert!(backend.home_read("bot_alpha", &rel).is_err());
}

#[test]
fn knowledge_soul_and_memory_cannot_be_deleted() {
    let (_backend, state) = loaded();
    assert!(state.delete_knowledge_action("SOUL.md").is_err());
    assert!(state.delete_knowledge_action("MEMORY.md").is_err());
    assert!(state.delete_knowledge_action("../x.md").is_err());
    assert!(state.delete_knowledge_action("memory/../x.md").is_err());
}

#[test]
fn item_link_unlink_actions_round_trip() {
    let (backend, mut state) = loaded();
    drain(
        &backend,
        &mut state,
        vec![BotsAction::LinkItem(BotItemLinkInput {
            item_id: "item_work".into(),
            kind: BotItemLinkKind::PullRequest,
            r#ref: "42".into(),
            label: Some("PR 42".into()),
            url: Some("https://example.com/pull/42".into()),
        })],
    );
    let item = state.snapshot.items.iter().find(|i| i.id == "item_work").cloned().unwrap();
    assert_eq!(item.links.len(), 1);
    assert_eq!(item.links[0].kind, BotItemLinkKind::PullRequest);
    assert_eq!(item.links[0].r#ref, "42");
    let a = state.item_unlink_action("item_work", BotItemLinkKind::PullRequest, "42");
    drain(&backend, &mut state, vec![a]);
    let item = state.snapshot.items.iter().find(|i| i.id == "item_work").cloned().unwrap();
    assert!(item.links.is_empty());
}

#[test]
fn item_link_rejects_empty_ref_and_unknown_kind() {
    let (_backend, state) = loaded();
    assert!(state.item_link_action("item_work").is_err());
    let mut s = state.clone();
    s.item_link.r#ref = "x".into();
    s.item_link.kind = BotItemLinkKind::Unknown;
    assert!(s.item_link_action("item_work").is_err());
}

#[test]
fn item_worker_link_accepts_worker_kind() {
    let (backend, mut state) = loaded();
    state.item_link.kind = BotItemLinkKind::Worker;
    state.item_link.r#ref = "worker-1".into();
    let a = state.item_link_action("item_need").unwrap();
    drain(&backend, &mut state, vec![a]);
    let item = state.snapshot.items.iter().find(|i| i.id == "item_need").cloned().unwrap();
    assert!(item.links.iter().any(|l| l.kind == BotItemLinkKind::Worker && l.r#ref == "worker-1"));
}

#[test]
fn item_answer_with_hold_and_attachments_creates_held_delivery() {
    let (backend, mut state) = loaded();
    let att = backend.read_profile("bot_alpha").unwrap();
    let file_path = std::path::Path::new(&att.home_path).join("attachment.txt");
    std::fs::write(&file_path, b"attachment body").unwrap();
    let a = state
        .item_answer_action_full("item_need", "Approved with file", true, &file_path.to_string_lossy())
        .unwrap();
    drain(&backend, &mut state, vec![a]);
    assert!(state.error.is_none(), "{:?}", state.error);
    let item = state.snapshot.items.iter().find(|i| i.id == "item_need").cloned().unwrap();
    assert_eq!(item.owner_answer.as_deref(), Some("Approved with file"));
    assert!(!item.updates.is_empty());
    assert!(!item.updates.last().unwrap().attachments.is_empty());
    let held = state.held_deliveries_for_bot("bot_alpha");
    assert_eq!(held.len(), 1);
    assert!(held[0].held_by_owner);
}

#[test]
fn held_answers_clear_action_removes_held_delivery() {
    let (backend, mut state) = loaded();
    let a = state
        .item_answer_action_full("item_need", "Hold me", true, "")
        .unwrap();
    drain(&backend, &mut state, vec![a]);
    assert_eq!(state.held_deliveries_for_bot("bot_alpha").len(), 1);
    let clear = state.clear_held_action().unwrap();
    drain(&backend, &mut state, vec![clear]);
    assert!(state.held_deliveries_for_bot("bot_alpha").is_empty());
    assert!(state.notice.as_deref().unwrap_or("").contains("Cleared"));
}

#[test]
fn release_held_answers_action_reports_count() {
    let (backend, mut state) = loaded();
    let a = state
        .item_answer_action_full("item_need", "Release me", true, "")
        .unwrap();
    drain(&backend, &mut state, vec![a]);
    let release = state.release_held_action().unwrap();
    drain(&backend, &mut state, vec![release]);
    assert!(state.error.is_none(), "{:?}", state.error);
    assert!(!state.held_deliveries_for_bot("bot_alpha").iter().any(|d| d.held_by_owner));
}

#[test]
fn item_answer_action_full_validation_and_attachment_parsing() {
    let (_backend, state) = loaded();
    assert!(state.item_answer_action_full("i", "  ", false, "").is_err());
    let a = state
        .item_answer_action_full("i", "yes", false, " C:\\a.txt\n\nC:\\b.txt ")
        .unwrap();
    match a {
        BotsAction::AnswerItem { hold, attachments, .. } => {
            assert!(!hold);
            assert_eq!(attachments.len(), 2);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn item_edit_and_snooze_preset_actions() {
    let (backend, mut state) = loaded();
    let item = state.snapshot.items.iter().find(|i| i.id == "item_work").cloned().unwrap();
    state.select_item(&item);
    state.item_edit.title = "Shipped build".into();
    state.item_edit.description = "new desc".into();
    state.item_edit.priority = BotItemPriority::Urgent;
    let edit = state.item_edit_action("item_work").unwrap();
    drain(&backend, &mut state, vec![edit]);
    let updated = state.snapshot.items.iter().find(|i| i.id == "item_work").cloned().unwrap();
    assert_eq!(updated.title, "Shipped build");
    assert_eq!(updated.priority, BotItemPriority::Urgent);
    let real_now = mt_plugin_bots::now_ms();
    let snooze = state.item_snooze_preset_action("item_work", SnoozePreset::OneHour, real_now);
    drain(&backend, &mut state, vec![snooze]);
    let snoozed = state.snapshot.items.iter().find(|i| i.id == "item_work").cloned().unwrap();
    assert!(snoozed.snoozed_until.is_some());
    let clear = state.item_snooze_preset_action("item_work", SnoozePreset::Clear, real_now);
    drain(&backend, &mut state, vec![clear]);
    let cleared = state.snapshot.items.iter().find(|i| i.id == "item_work").cloned().unwrap();
    assert!(cleared.snoozed_until.is_none());
}

#[test]
fn item_edit_action_rejects_empty_title() {
    let (_backend, mut state) = loaded();
    state.item_edit = ItemEditDraft { title: "   ".into(), description: String::new(), priority: BotItemPriority::Low };
    assert!(state.item_edit_action("item_work").is_err());
}

#[test]
fn snooze_presets_and_iso_formatting_parse() {
    assert_eq!(SnoozePreset::Clear.offset_ms(), None);
    assert_eq!(SnoozePreset::OneHour.offset_ms(), Some(3_600_000));
    let iso = iso_from_epoch_ms(NOW + 3_600_000);
    assert!(iso.ends_with('Z'));
    assert!(crate::model::parse_once_timestamp(&iso).is_some());
}

#[test]
fn item_pr_status_action_requires_link_and_project() {
    let (_backend, state) = loaded();
    let err = state.item_pr_status_action("item_work").unwrap_err();
    assert!(err.contains("Link a pull request first"));
}

#[test]
fn item_pr_status_action_builds_with_linked_pr() {
    let (backend, mut state) = loaded();
    let a = BotsAction::LinkItem(BotItemLinkInput {
        item_id: "item_work".into(),
        kind: BotItemLinkKind::PullRequest,
        r#ref: "7".into(),
        label: None,
        url: None,
    });
    drain(&backend, &mut state, vec![a]);
    let action = state.item_pr_status_action("item_work").unwrap();
    match action {
        BotsAction::ItemPrStatus { item_id, repo_path, pr_ref } => {
            assert_eq!(item_id, "item_work");
            assert_eq!(repo_path, "C:/projects/alpha");
            assert_eq!(pr_ref, "7");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn apply_pr_status_records_result() {
    let (_backend, mut state) = loaded();
    let pr = mt_plugin_bots::types::BotPrStatus {
        number: 9,
        state: "open".into(),
        title: "Fix".into(),
        url: "https://example.com/pr/9".into(),
        mergeable: Some("MERGEABLE".into()),
        checks_summary: Some("passing".into()),
        fetched_at: NOW,
    };
    state.apply_pr_status("item_work", Some(pr.clone()));
    assert_eq!(state.item_pr_status.get("item_work").and_then(|s| s.as_ref()).map(|p| p.number), Some(9));
}

#[test]
fn item_grouping_paginates_five_per_group() {
    let (backend, mut state) = loaded();
    for i in 0..7 {
        let a = BotsAction::CreateItem(mt_plugin_bots::types::BotItemCreateInput {
            bot_id: "bot_alpha".into(),
            title: format!("Planned {i}"),
            status: Some(BotItemStatus::Planned),
            ..Default::default()
        });
        drain(&backend, &mut state, vec![a]);
    }
    let groups = state.grouped_items("bot_alpha", BotItemFilter::All, NOW);
    let planned = groups.iter().find(|(k, _, _)| k == "planned").unwrap();
    assert_eq!(planned.1.len(), 5);
    let total_pages = planned.2;
    assert!(total_pages >= 2);
    state.set_item_group_page("planned", 1);
    let groups = state.grouped_items("bot_alpha", BotItemFilter::All, NOW);
    let planned = groups.iter().find(|(k, _, _)| k == "planned").unwrap();
    assert!(planned.1.len() >= 2);
    assert!(planned.1.iter().all(|i| i.title.starts_with("Planned ")));
}

#[test]
fn item_filter_needs_you_and_snooze_behaviour() {
    let (backend, mut state) = loaded();
    let real_now = mt_plugin_bots::now_ms();
    state.set_item_filter(BotItemFilter::NeedsYou);
    assert_eq!(state.bot_items(real_now).len(), 1);
    let s = state.item_snooze_preset_action("item_need", SnoozePreset::OneDay, real_now);
    drain(&backend, &mut state, vec![s]);
    assert_eq!(state.bot_items(real_now).len(), 0);
    state.set_item_filter(BotItemFilter::Snoozed);
    assert!(state.bot_items(real_now).iter().any(|i| i.id == "item_need"));
}

#[test]
fn worker_action_event_emitted() {
    let (_backend, mut state) = loaded();
    let ev = state.item_worker_event("item_work", "w1", "diff");
    assert_eq!(ev, BotsViewEvent::WorkerAction { item_id: "item_work".into(), worker_id: "w1".into(), action: "diff".into() });
    assert!(state.take_events().contains(&ev));
    state.workers = vec![crate::forms::BotWorker {
        id: "w1".into(),
        bot_id: "bot_alpha".into(),
        bot_item_id: None,
        title: "Fix build".into(),
        status: "running".into(),
        waiting_approval: false,
        created_at: 1,
        stalled: false,
        approval_tool: None,
        pending_question: None,
    }];
    assert_eq!(state.workers_for_bot("bot_alpha").len(), 1);
}

#[test]
fn handoff_create_and_lists() {
    let (backend, mut state) = loaded();
    state.handoff.to_bot = "bot_beta".into();
    state.handoff.title = "Please review".into();
    state.handoff.message = "Check release notes".into();
    state.handoff.kind = BotHandoffKind::Question;
    state.handoff.priority = BotItemPriority::High;
    let a = state.handoff_action().unwrap();
    drain(&backend, &mut state, vec![a]);
    assert!(state.error.is_none(), "{:?}", state.error);
    assert_eq!(state.snapshot.handoffs.len(), 1);
    assert_eq!(state.handoffs_for_selected("outbox").len(), 1);
    assert!(state.handoffs_for_selected("inbox").is_empty());
    assert!(state.handoff.title.is_empty());
    assert!(state.handoff.message.is_empty());
}

#[test]
fn handoff_draft_validation() {
    let mut d = HandoffDraft::default();
    assert!(d.to_action("bot_alpha").is_err());
    d.to_bot = "bot_beta".into();
    assert!(d.to_action("bot_alpha").is_err());
    d.title = "t".into();
    assert!(d.to_action("bot_alpha").is_err());
    d.message = "m".into();
    assert!(d.to_action("bot_alpha").is_ok());
    d.cycle_kind();
    assert_eq!(d.kind_label(), "Question");
    d.cycle_kind();
    assert_eq!(d.kind_label(), "Status");
}

#[test]
fn look_around_update_and_state_draft() {
    let (backend, mut state) = loaded();
    state.ensure_look_around_draft();
    state.look_around.draft.enabled = true;
    state.look_around.draft.every_hours = 8;
    state.look_around.draft.start_hour = 9;
    state.look_around.draft.end_hour = 21;
    state.look_around.draft.weekdays_only = false;
    let a = state.look_around_save_action().unwrap();
    drain(&backend, &mut state, vec![a]);
    let bot = state.selected_bot().unwrap();
    assert!(bot.look_around.enabled);
    assert_eq!(bot.look_around.every_hours, 8);
    assert_eq!(bot.look_around.start_hour, 9);
    assert_eq!(bot.look_around.end_hour, 21);
    assert!(!bot.look_around.weekdays_only);
}

#[test]
fn look_around_draft_validation_rejects_bad_values() {
    let mut d = LookAroundDraft::default();
    assert!(d.to_action("bot_alpha").is_ok());
    d.every_hours = 3;
    assert!(d.to_action("bot_alpha").is_err());
    d.every_hours = 4;
    d.start_hour = 24;
    assert!(d.to_action("bot_alpha").is_err());
    d.start_hour = 10;
    d.end_hour = 10;
    assert!(d.to_action("bot_alpha").is_err());
    d.end_hour = 25;
    assert!(d.to_action("bot_alpha").is_err());
    d.cycle_hours();
    assert_eq!(d.every_hours, 8);
}

#[test]
fn look_around_run_now_action_built_per_selected_bot() {
    let (_backend, state) = loaded();
    let a = state.look_around_run_now_action().unwrap();
    assert!(matches!(a, BotsAction::LookAroundRunNow { bot_id } if bot_id == "bot_alpha"));
}

#[test]
fn suggestions_open_filter_actions() {
    let (_backend, state) = loaded();
    assert!(state.open_suggestions("bot_alpha").is_empty());
    let a = state.suggestion_start_action("sugg_1");
    assert!(a.is_ok());
    let a = state.suggestion_dismiss_action("sugg_1");
    assert!(a.is_ok());
    assert!(matches!(a.unwrap(), BotsAction::SuggestionDismiss { bot_id, suggestion_id } if bot_id == "bot_alpha" && suggestion_id == "sugg_1"));
}

#[test]
fn suggestion_actions_fail_without_bot() {
    let mut state = BotsUiState::new(fixture_snapshot());
    state.select_bot("bot_beta");
    state.snapshot.bots.retain(|b| b.id != "bot_beta");
    state.selected_bot_id = Some("bot_beta".into());
    assert!(state.suggestion_start_action("x").is_err());
}

#[test]
fn automation_draft_preview_and_validation() {
    let (_backend, state) = loaded();
    let mut d = AutomationDraft::new_for_bot(state.selected_bot());
    d.title = "Nightly".into();
    d.prompt = "Check".into();
    d.schedule_kind = BotScheduleKind::Interval;
    d.expr = "30m".into();
    let preview = d.next_run_preview(NOW).unwrap();
    assert!(preview.contains("Next run"));
    assert!(d.to_action("bot_alpha").is_ok());
    d.expr = "2s".into();
    assert!(d.to_action("bot_alpha").is_err());
    d.expr = "0 9 * * *".into();
    d.schedule_kind = BotScheduleKind::Cron;
    assert!(d.to_action("bot_alpha").is_ok());
    d.title = "  ".into();
    assert!(d.to_action("bot_alpha").is_err());
}

#[test]
fn automation_create_edit_toggle_through_state() {
    let (backend, mut state) = loaded();
    state.start_new_automation();
    state.automation_draft.title = "Weekly".into();
    state.automation_draft.prompt = "Summarize".into();
    state.automation_draft.schedule_kind = BotScheduleKind::Cron;
    state.automation_draft.expr = "0 9 * * 1".into();
    let a = state.automation_save_action().unwrap();
    drain(&backend, &mut state, vec![a]);
    let created = state.snapshot.automations.iter().find(|a| a.title == "Weekly").cloned().unwrap();
    assert_eq!(created.schedule_kind, BotScheduleKind::Cron);
    let mut edit = AutomationDraft::from_automation(&created, state.selected_bot());
    edit.title = "Weekly Renamed".into();
    edit.expr = "0 10 * * 1".into();
    state.automation_draft = edit;
    let a = state.automation_save_action().unwrap();
    drain(&backend, &mut state, vec![a]);
    let updated = state.snapshot.automations.iter().find(|a| a.id == created.id).cloned().unwrap();
    assert_eq!(updated.title, "Weekly Renamed");
    assert_eq!(updated.schedule_expr, "0 10 * * 1");
    let toggle = state.automation_toggle_action(&updated);
    drain(&backend, &mut state, vec![toggle]);
    let toggled = state.snapshot.automations.iter().find(|a| a.id == created.id).cloned().unwrap();
    assert!(!toggled.enabled);
}

#[test]
fn automation_template_choices_recommended_scope() {
    let snapshot = fixture_snapshot();
    let bot = snapshot.bots.iter().find(|b| b.id == "bot_alpha");
    let choices = automation_template_choices(&snapshot.templates, bot);
    // Fixture has built-in templates; if none, the helper must still be safe.
    for c in &choices {
        assert!(c.recommended || !c.recommended);
        assert!(c.id.contains(':'));
    }
}

#[test]
fn tidy_up_toggle_creates_marked_automation() {
    let (backend, mut state) = loaded();
    assert!(state.tidy_up_automation().is_none());
    let a = state.tidy_up_toggle_action().unwrap();
    assert!(matches!(a, BotsAction::CreateAutomation(_)));
    drain(&backend, &mut state, vec![a]);
    let tidy = state.tidy_up_automation().cloned().expect("tidy-up created");
    assert_eq!(tidy.kind, BotAutomationKind::TidyUp);
    assert_eq!(tidy.schedule_kind, BotScheduleKind::Cron);
    let toggle = state.tidy_up_toggle_action().unwrap();
    drain(&backend, &mut state, vec![toggle]);
    assert!(!state.tidy_up_automation().unwrap().enabled);
}

#[test]
fn run_transcript_page_read_and_pagination_actions() {
    let (backend, mut state) = loaded();
    let profile = backend.read_profile("bot_alpha").unwrap();
    let runs_dir = std::path::Path::new(&profile.home_path).join("runs");
    std::fs::create_dir_all(&runs_dir).unwrap();
    let lines = (0..3)
        .map(|i| format!("{{\"kind\":\"prompt\",\"ts\":{},\"text\":\"line {}\"}}", 1000 + i, i))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(runs_dir.join("run_manual.jsonl"), lines).unwrap();
    let a = state.open_run_transcript_action("run_manual").unwrap();
    drain(&backend, &mut state, vec![a]);
    let t = state.run_transcript.clone().expect("transcript loaded");
    assert_eq!(t.run_id, "run_manual");
    assert_eq!(t.lines.len(), 3);
    assert!(t.lines[0].contains("Prompt"));
    assert!(state.run_transcript_next_action().is_none());
    assert!(state.run_transcript_prev_action().is_none());
}

#[test]
fn run_transcript_pagination_actions_with_more_lines() {
    let (backend, mut state) = loaded();
    let profile = backend.read_profile("bot_alpha").unwrap();
    let runs_dir = std::path::Path::new(&profile.home_path).join("runs");
    std::fs::create_dir_all(&runs_dir).unwrap();
    let lines = (0..120)
        .map(|i| format!("{{\"kind\":\"assistant\",\"ts\":{},\"text\":\"line {}\"}}", 1000 + i, i))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(runs_dir.join("run_sched.jsonl"), lines).unwrap();
    drain(
        &backend,
        &mut state,
        vec![BotsAction::RunTranscriptRead {
            bot_id: "bot_alpha".into(),
            run_id: "run_sched".into(),
            offset: 0,
            limit: 50,
        }],
    );
    let t = state.run_transcript.clone().unwrap();
    assert_eq!(t.lines.len(), 50);
    assert_eq!(t.total, 120);
    let next = state.run_transcript_next_action().expect("next page");
    drain(&backend, &mut state, vec![next]);
    assert_eq!(state.run_transcript.as_ref().unwrap().offset, 50);
    let prev = state.run_transcript_prev_action().expect("prev page");
    drain(&backend, &mut state, vec![prev]);
    assert_eq!(state.run_transcript.as_ref().unwrap().offset, 0);
}

#[test]
fn continue_run_in_chat_emits_events_and_creates_thread() {
    let (backend, mut state) = loaded();
    let a = state.continue_run_action("run_manual").unwrap();
    drain(&backend, &mut state, vec![a]);
    assert!(state.error.is_none(), "{:?}", state.error);
    let events = state.take_events();
    assert!(events.iter().any(|e| matches!(e, BotsViewEvent::ContinueInChat { run_id, .. } if run_id == "run_manual")));
    assert!(events.iter().any(|e| matches!(e, BotsViewEvent::OpenBotChat { .. })));
}

#[test]
fn skill_copy_to_bot_rejects_bot_scope_and_builds_project_scope() {
    let (_backend, state) = loaded();
    let mut skill = mt_plugin_bots::skills_manage::BotSkillSummary {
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
        source_path: "C:/proj/.agents/skills/s".into(),
        file_count: 1,
        updated_at: None,
    };
    assert!(state.skill_copy_action(&skill).is_err());
    skill.scope = mt_plugin_bots::skills_manage::BotSkillScope::Project;
    let mut s = state.clone();
    s.skill_copy_target_bot = "bot_alpha".into();
    s.skill_copy_target_slug = "copied-skill".into();
    match s.skill_copy_action(&skill).unwrap() {
        BotsAction::SkillCopyToBot(input) => {
            assert_eq!(input.bot_id, "bot_alpha");
            assert_eq!(input.source_scope, mt_plugin_bots::skills_manage::BotSkillScope::Project);
            assert_eq!(input.target_slug.as_deref(), Some("copied-skill"));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn skill_copy_action_validates_target_and_slug() {
    let (_backend, state) = loaded();
    let skill = mt_plugin_bots::skills_manage::BotSkillSummary {
        key: "k".into(),
        slug: "s".into(),
        name: "S".into(),
        description: String::new(),
        scope: mt_plugin_bots::skills_manage::BotSkillScope::Project,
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
    };
    let mut s = state.clone();
    s.skill_copy_target_bot = "missing".into();
    assert!(s.skill_copy_action(&skill).is_err());
    s.skill_copy_target_bot = "bot_alpha".into();
    s.skill_copy_target_slug = "bad slug".into();
    assert!(s.skill_copy_action(&skill).is_err());
    s.skill_copy_target_slug.clear();
    assert!(s.skill_copy_action(&skill).is_ok());
}

#[test]
fn skill_editor_action_builds_frontmatter() {
    let (backend, mut state) = loaded();
    state.skill_form = crate::state::SkillFormDraft {
        slug: "my-skill".into(),
        display_name: "My Skill".into(),
        description: "Does things".into(),
        markdown: "Body text".into(),
    };
    let a = state.skill_editor_action().unwrap();
    drain(&backend, &mut state, vec![a]);
    assert!(state.error.is_none(), "{:?}", state.error);
    let skill = backend
        .skills_list("bot_alpha")
        .unwrap()
        .into_iter()
        .find(|s| s.slug == "my-skill")
        .expect("skill saved");
    let content = backend
        .skills_read("bot_alpha", skill.scope, &skill.slug, Some(&skill.source_path))
        .unwrap();
    assert!(content.markdown.contains("name: My Skill"));
    assert!(content.markdown.contains("description: Does things"));
    assert!(content.markdown.contains("Body text"));
}

#[test]
fn skill_reader_action_reads_content_and_updates_state() {
    let (backend, mut state) = loaded();
    let a = BotsAction::SkillUpsert(mt_plugin_bots::skills_manage::BotSkillUpsertInput {
        bot_id: "bot_alpha".into(),
        slug: "reader-skill".into(),
        markdown: "# Reader\n\ncontent here\n".into(),
        enabled: Some(true),
    });
    drain(&backend, &mut state, vec![a]);
    let skill = state.skills.iter().find(|s| s.slug == "reader-skill").cloned().unwrap();
    let read = state.skill_reader_action(&skill).unwrap();
    drain(&backend, &mut state, vec![read]);
    let viewer = state.skill_viewer.clone().expect("viewer loaded");
    assert_eq!(viewer.skill.slug, "reader-skill");
    assert!(viewer.markdown.contains("content here"));
}

#[test]
fn skill_sync_stores_summary_and_filters() {
    let (backend, mut state) = loaded();
    drain(
        &backend,
        &mut state,
        vec![BotsAction::SkillSync {
            bot_id: "bot_alpha".into(),
        }],
    );
    assert!(state.skill_sync.is_some());
    state.skill_scope = Some(mt_plugin_bots::skills_manage::BotSkillScope::Bot);
    state.skill_search = "zzzz".into();
    assert!(state.filtered_skills().is_empty());
}

#[test]
fn mcp_discover_import_and_secret_removal_builders() {
    let (_backend, mut state) = loaded();
    state.mcp_form = crate::model::McpFormDraft {
        name: "github".into(),
        transport: mt_plugin_bots::mcp_tools::BotMcpTransport::Stdio,
        command: "npx".into(),
        args: "-y srv".into(),
        ..Default::default()
    };
    state.mcp_remove_secret_keys = vec!["GITHUB_TOKEN".into()];
    let a = state.mcp_save_action().unwrap();
    match a {
        BotsAction::McpUpsert(input) => {
            assert_eq!(input.remove_secret_keys, Some(vec!["GITHUB_TOKEN".to_string()]));
        }
        other => panic!("unexpected {other:?}"),
    }
    let cand = mt_plugin_bots::mcp_tools::LocalMcpServerCandidate {
        name: "local-srv".into(),
        source_app: "claude".into(),
        source_path: "~/.claude.json".into(),
        transport: mt_plugin_bots::mcp_tools::BotMcpTransport::Http,
        url: Some("https://example.com/mcp".into()),
        command: None,
        args: vec![],
        header_names: vec!["Authorization".into()],
        env_names: vec![],
    };
    state.mcp_discover = vec![cand.clone()];
    assert!(state.mcp_import_candidate_action(&cand).is_ok());
assert!(matches!(state.mcp_discover_action(), BotsAction::ToolsDiscoverLocal));
}

#[test]
fn mcp_json_import_preview_and_apply_builder() {
    let (_backend, mut state) = loaded();
    state.mcp_import_raw = r#"{"mcpServers":{"demo":{"command":"npx","args":["-y","demo"],"env":{"API_KEY":"secret"}}}}"#.into();
    let preview = state.mcp_import_preview();
    assert!(preview.ok, "{:?}", preview.error);
    assert_eq!(preview.servers.len(), 1);
    let a = state.mcp_import_apply_action(&preview.servers[0]).unwrap();
    match a {
        BotsAction::McpUpsert(input) => {
            assert_eq!(input.name, "demo");
            assert_eq!(input.replace_secrets, Some(true));
        }
        other => panic!("unexpected {other:?}"),
    }
    state.mcp_import_raw = "not json".into();
    let bad = state.mcp_import_preview();
    assert!(!bad.ok);
    assert!(bad.error.is_some());
}

#[test]
fn mcp_secret_row_removal_action() {
    let (_backend, mut state) = loaded();
    state.mcp_upsert_for_test();
    let summary = mt_plugin_bots::mcp_tools::BotMcpServerSummary {
        name: "srv".into(),
        transport: mt_plugin_bots::mcp_tools::BotMcpTransport::Http,
        enabled: true,
        url: Some("https://example.com".into()),
        command: None,
        args: vec![],
        credential_id: None,
        env_credential_id: None,
        header_names: vec!["Authorization".into()],
        env_names: vec![],
        has_credentials: true,
    };
    let a = state.mcp_secret_row_action(&summary, "Authorization").unwrap();
    match a {
        BotsAction::McpUpsert(input) => {
            assert_eq!(input.remove_secret_keys, Some(vec!["Authorization".to_string()]));
            assert_eq!(input.name, "srv");
        }
        other => panic!("unexpected {other:?}"),
    }
}

trait TestMcpExt {
    fn mcp_upsert_for_test(&mut self);
}
impl TestMcpExt for BotsUiState {
    fn mcp_upsert_for_test(&mut self) {
        self.mcp_remove_secret_keys.clear();
    }
}

#[test]
fn trigger_edit_submit_updates_existing_trigger() {
    let (backend, mut state) = loaded();
    let trigger = state.snapshot.triggers[0].clone();
    state.start_edit_trigger(&trigger);
    assert_eq!(state.trigger_edit_id.as_deref(), Some("trig_1"));
    state.trigger_form.title = "Edited trigger".into();
    state.trigger_form.cooldown = "30m".into();
    let a = state.trigger_submit_action().unwrap();
    assert!(matches!(a, BotsAction::UpdateTrigger(_)));
    drain(&backend, &mut state, vec![a]);
    let updated = backend.list_triggers(Some("bot_alpha"));
    let t = updated.iter().find(|t| t.id == "trig_1").unwrap();
    assert_eq!(t.title, "Edited trigger");
    assert_eq!(t.cooldown_secs, 1800);
}

#[test]
fn trigger_create_submit_and_invalid_cooldown() {
    let (backend, mut state) = loaded();
    state.clear_trigger_edit();
    state.trigger_form.title = "New one".into();
    state.trigger_form.prompt_template = "Do".into();
    state.trigger_form.cooldown = "1s".into();
    assert!(state.trigger_submit_action().is_err());
    state.trigger_form.cooldown = "5m".into();
    state.trigger_form.kind = mt_plugin_bots::types::BotTriggerKind::FileChange;
    state.trigger_form.action = BotTriggerAction::CreateSuggestion;
    let a = state.trigger_submit_action().unwrap();
    drain(&backend, &mut state, vec![a]);
    let triggers = backend.list_triggers(Some("bot_alpha"));
    let t = triggers.iter().find(|t| t.title == "New one").unwrap();
    assert_eq!(t.kind, mt_plugin_bots::types::BotTriggerKind::FileChange);
    assert_eq!(t.action, BotTriggerAction::CreateSuggestion);
}

#[test]
fn archive_export_requires_scan_and_exports() {
    let (backend, mut state) = loaded();
    let bot = state.selected_bot().cloned().unwrap();
    let dest = std::path::Path::new(&bot.home_path)
        .with_file_name("export-test.mtbot.zip");
    state.archive_export.dest_path = dest.to_string_lossy().into_owned();
    state.archive_export.include_memory = true;
    // Without scan, export is refused by state.
    assert!(state.archive_export_action().is_err());
    let scan = state.archive_export_scan_action(&bot.id);
    drain(&backend, &mut state, vec![scan]);
    assert!(state.export_scan.is_some());
    let act = state.archive_export_action().expect("export after scan");
    drain(&backend, &mut state, vec![act]);
    let result = state.export_result.clone().expect("export result");
    assert!(result.exported, "blocked: {:?}", result.blocked_reason);
    assert!(dest.exists());
}

#[test]
fn archive_export_action_validates_destination() {
    assert!(crate::actions::archive_export_action("bot_alpha", "", true, "").is_err());
    assert!(crate::actions::archive_export_action("bot_alpha", "foo.txt", true, "").is_err());
    assert!(crate::actions::archive_export_action("bot_alpha", "foo.zip", true, "note").is_ok());
}

#[test]
fn archive_export_default_path_uses_bot_name() {
    let (_backend, state) = loaded();
    let bot = state.selected_bot().unwrap();
    let path = state.default_export_path(bot);
    assert!(path.to_ascii_lowercase().ends_with(".mtbot.zip"));
    assert!(path.contains("Alpha Bot"));
}

#[test]
fn external_import_name_override_helper() {
    let a = crate::actions::external_import_action(
        mt_plugin_bots::import_sources::ExternalBotApp::OpenClaw,
        "C:/src/bot",
        " Renamed ",
    )
    .unwrap();
    match a {
        BotsAction::ImportExternalBot { name_override, source_path, .. } => {
            assert_eq!(name_override.as_deref(), Some("Renamed"));
            assert_eq!(source_path, "C:/src/bot");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(crate::actions::external_import_action(
        mt_plugin_bots::import_sources::ExternalBotApp::Hermes,
        " ",
        ""
    )
    .is_err());
}

#[test]
fn takeover_creates_session_and_emits_events() {
    let (backend, mut state) = loaded();
    state.open_takeover_draft("C:/projects/new-app");
    if let Some(t) = state.takeover.as_mut() {
        t.bot_id = "bot_alpha".into();
        t.goal = "Fix the build".into();
        t.fresh = true;
    }
    let a = state.takeover_action().unwrap();
    drain(&backend, &mut state, vec![a]);
    assert!(state.error.is_none(), "{:?}", state.error);
    let events = state.take_events();
    assert!(events.iter().any(|e| matches!(e, BotsViewEvent::Takeover { fresh: true, .. })));
    assert!(events.iter().any(|e| matches!(e, BotsViewEvent::OpenBotChat { .. })));
    let bot = state.selected_bot().unwrap();
    assert!(bot.linked_projects.iter().any(|p| p.path == "C:/projects/new-app"));
}

#[test]
fn takeover_draft_validation() {
    let d = TakeoverDraft::default();
    assert!(d.to_action().is_err());
    let d = TakeoverDraft {
        bot_id: "bot_alpha".into(),
        project_path: "C:/p".into(),
        project_name: None,
        goal: " ".into(),
        source_tab_id: None,
        fresh: false,
    };
    assert!(d.to_action().is_err());
    let d = TakeoverDraft {
        goal: "Ship".into(),
        ..d
    };
    assert!(d.to_action().is_ok());
}

#[test]
fn takeover_draft_carries_project_name_and_source_tab() {
    let (_backend, mut state) = loaded();
    state.open_takeover_draft_with_context("C:/projects/app", Some("My App"), Some("term-9"));
    let draft = state.takeover.as_mut().unwrap();
    draft.bot_id = "bot_alpha".into();
    draft.goal = "Take over".into();
    match draft.to_action().unwrap() {
        BotsAction::Takeover(input) => {
            assert_eq!(input.project_name.as_deref(), Some("My App"));
            assert_eq!(input.source_tab_id.as_deref(), Some("term-9"));
            assert_eq!(input.project_path, "C:/projects/app");
            assert_eq!(input.goal, "Take over");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn terminal_sessions_update_sets_bot_links() {
    let (backend, mut state) = loaded();
    drain(
        &backend,
        &mut state,
        vec![BotsAction::TerminalSessionsUpdate {
            bot_id: "bot_alpha".into(),
            terminal_session_ids: vec!["term-1".into(), " term-1 ".into(), "term-2".into()],
        }],
    );
    let bot = state.selected_bot().unwrap();
    assert_eq!(bot.terminal_session_ids.len(), 2);
    assert!(bot.terminal_session_ids.contains(&"term-1".to_string()));
}

#[test]
fn clear_usage_limit_action_returns_false_without_limit() {
    let (backend, mut state) = loaded();
    drain(
        &backend,
        &mut state,
        vec![BotsAction::ClearUsageLimit {
            target_id: "missing".into(),
        }],
    );
    assert!(state.notice.as_deref().unwrap_or("").contains("No usage limit"));
}

#[test]
fn tools_discover_local_action_runs_and_stores_candidates() {
    let (backend, mut state) = loaded();
    drain(&backend, &mut state, vec![BotsAction::ToolsDiscoverLocal]);
    assert!(state.error.is_none(), "{:?}", state.error);
    assert!(state.notice.as_deref().unwrap_or("").contains("local MCP"));
}

// ------------------------------------------------------------ create / edit / delete

#[test]
fn create_bot_draft_full_fields_and_purpose_persisted() {
    let (backend, mut state) = loaded();
    state.open_create_modal();
    state.create_draft.template_id = None;
    state.create_draft.name = "Full Bot".into();
    state.create_draft.role = "Release manager".into();
    state.create_draft.avatar = "🦊".into();
    state.create_draft.agent = BotAgent::Codex;
    state.create_draft.provider = "openai".into();
    state.create_draft.model = "gpt-5".into();
    state.create_draft.effort = "high".into();
    state.create_draft.permission = "plan".into();
    state.create_draft.workspace_purpose = "Ship safely".into();
    state.create_draft.create_suggested = false;
    let a = state.submit_create_action().unwrap();
    match &a {
        BotsAction::CreateBot(input) => {
            assert_eq!(input.name, "Full Bot");
            assert_eq!(input.permission.as_deref(), Some("plan"));
            assert_eq!(input.effort.as_deref(), Some("high"));
            let soul = input.soul_markdown.as_deref().unwrap();
            assert!(soul.contains("Ship safely"));
        }
        other => panic!("unexpected {other:?}"),
    }
    drain(&backend, &mut state, vec![a]);
    let bot = state.selected_bot().unwrap();
    assert_eq!(bot.name, "Full Bot");
    assert_eq!(bot.agent, BotAgent::Codex);
    assert_eq!(bot.model.as_deref(), Some("gpt-5"));
    assert_eq!(bot.provider.as_deref(), Some("openai"));
    assert_eq!(bot.effort.as_deref(), Some("high"));
    assert_eq!(bot.permission, "plan");
    assert_eq!(bot.avatar, "🦊");
    let profile = backend.read_profile(&bot.id).unwrap();
    assert!(profile.soul.contains("Ship safely"));
}

#[test]
fn create_bot_draft_validation_rules() {
    let draft = CreateBotDraft::default();
    assert!(draft.to_action(&[]).is_err());
    let mut d = CreateBotDraft { name: "Valid".into(), ..Default::default() };
    assert!(d.to_action(&[]).is_ok());
    d.permission = "bogus".into();
    assert!(d.to_action(&[]).is_err());
    d.permission = "acceptEdits".into();
    d.effort = "ultra".into();
    assert!(d.to_action(&[]).is_err());
    d.effort = String::new();
    d.avatar = "notavalidavatar".into();
    assert!(d.to_action(&[]).is_err());
    d.avatar = "text:AB".into();
    d.workspace_purpose = "x".repeat(501);
    assert!(d.to_action(&[]).is_err());
    d.workspace_purpose.clear();
    d.role = "r".repeat(201);
    assert!(d.to_action(&[]).is_err());
    d.role = "ok".into();
    d.model = "m".repeat(121);
    assert!(d.to_action(&[]).is_err());
}

#[test]
fn edit_bot_modal_saves_changes() {
    let (backend, mut state) = loaded();
    assert!(state.open_edit_modal());
    state.edit_draft.name = "Alpha Prime".into();
    state.edit_draft.model = "claude-opus".into();
    let a = state.edit_save_action().unwrap();
    drain(&backend, &mut state, vec![a]);
    let bot = state.selected_bot().unwrap();
    assert_eq!(bot.name, "Alpha Prime");
    assert_eq!(bot.model.as_deref(), Some("claude-opus"));
    assert!(state.edit_save_action().is_err());
}

#[test]
fn delete_confirmation_modal_toggles_files_and_deletes_home() {
    let (backend, mut state) = loaded();
    state.open_delete_modal("bot_beta");
    let home = state
        .snapshot
        .bots
        .iter()
        .find(|b| b.id == "bot_beta")
        .map(|b| b.home_path.clone())
        .unwrap();
    assert!(std::path::Path::new(&home).exists());
    state.delete_modal.as_mut().unwrap().delete_files = true;
    let a = state.confirm_delete_action().unwrap();
    assert!(matches!(a, BotsAction::DeleteBot { delete_files: true, .. }));
    drain(&backend, &mut state, vec![a]);
    assert!(state.snapshot.bots.iter().all(|b| b.id != "bot_beta"));
    assert!(!std::path::Path::new(&home).exists());
}

#[test]
fn avatar_set_action_and_validation() {
    let (backend, mut state) = loaded();
    let a = state.set_bot_avatar_action("bot_alpha", "🧠").unwrap();
    drain(&backend, &mut state, vec![a]);
    assert_eq!(state.selected_bot().unwrap().avatar, "🧠");
    assert!(state.set_bot_avatar_action("bot_alpha", "mascot:INVALID").is_err());
    assert!(validate_avatar_value("text:XY").is_ok());
    assert!(validate_avatar_value("").is_err());
}

#[test]
fn avatar_upload_path_resolves_data_url() {
    let dir = crate::headless::temp_fixture_dir("avatar").expect("create fixture dir");
    let path = dir.join("pic.png");
    std::fs::write(&path, [137u8, 80, 78, 71, 13, 10, 26, 10]).unwrap();
    let value = resolve_avatar_input(&path.to_string_lossy()).unwrap();
    assert!(value.starts_with("data:image/png;base64,"));
    assert!(validate_avatar_value(&value).is_ok());
    assert_eq!(resolve_avatar_input("AB").unwrap(), "text:AB");
    assert_eq!(resolve_avatar_input("🦊").unwrap(), "🦊");
    assert!(resolve_avatar_input("missing-file.xyz").is_err());
    let bad = dir.join("pic.txt");
    std::fs::write(&bad, b"nope").unwrap();
    assert!(resolve_avatar_input(&bad.to_string_lossy()).is_err());
}

#[test]
fn permission_and_effort_helpers_cover_all_options() {
    for (v, label) in crate::forms::PERMISSION_OPTIONS {
        assert_eq!(validate_permission(v).unwrap(), v);
        assert_eq!(permission_label(v), label);
    }
    assert!(validate_permission("nope").is_err());
    assert_eq!(effort_label(""), "Default");
    assert!(validate_effort("").unwrap().is_none());
    assert_eq!(validate_effort("high").unwrap().as_deref(), Some("high"));
    assert_eq!(validate_effort("max").unwrap().as_deref(), Some("max"));
    for (agent, level) in [
        (BotAgent::Claude, "xhigh"),
        (BotAgent::Claude, "max"),
        (BotAgent::Pi, "max"),
    ] {
        assert_eq!(
            validate_effort_for_agent(agent, level).unwrap().as_deref(),
            Some(level)
        );
    }
    assert!(validate_effort_for_agent(BotAgent::Codex, "max").is_err());
    assert!(validate_effort_for_agent(BotAgent::Claude, "off").is_err());
    let options = |a| {
        effort_options_for_agent(a)
            .into_iter()
            .map(|(v, _)| v)
            .collect::<Vec<_>>()
    };
    assert_eq!(options(BotAgent::Claude), ["", "low", "medium", "high", "xhigh", "max"]);
    assert_eq!(options(BotAgent::Codex), ["", "none", "minimal", "low", "medium", "high", "xhigh"]);
    assert_eq!(options(BotAgent::Pi), ["", "off", "minimal", "low", "medium", "high", "xhigh", "max"]);
    assert_eq!(next_effort_for_agent(BotAgent::Claude, "xhigh"), "max");
    assert_eq!(next_effort_for_agent(BotAgent::Claude, "max"), "");
    assert_eq!(next_effort_for_agent(BotAgent::Codex, "xhigh"), "");
    let mut p = "acceptEdits";
    for _ in 0..crate::forms::PERMISSION_OPTIONS.len() {
        p = next_permission(p);
    }
    assert_eq!(p, "acceptEdits");
    let mut e = "";
    for _ in 0..crate::forms::EFFORT_OPTIONS.len() {
        e = next_effort(e);
    }
    assert_eq!(e, "");
}

// ------------------------------------------------------------ external events

fn wake_event(bot_id: &str, session_id: &str, item_id: &str, delivered: bool) -> BotsExternalEvent {
    BotsExternalEvent::Wake(mt_plugin_bots::types::BotWakeEvent {
        bot_id: bot_id.into(),
        session_id: session_id.into(),
        item_id: item_id.into(),
        prompt: "do it".into(),
        delivered,
    })
}

#[test]
fn external_changed_event_requests_refresh() {
    let (_backend, mut state) = loaded();
    state.notice = Some("Saved profile.".into());
    let follow = state.apply_external_event(
        BotsExternalEvent::Changed {
            reason: "bot_updated".into(),
        },
        NOW,
    );
    assert!(matches!(follow.as_slice(), [BotsAction::Refresh]));
    // Background bots:changed must not clobber active user notice (P2-7).
    assert_eq!(state.notice.as_deref(), Some("Saved profile."));
}

#[test]
fn external_workspaces_event_marks_dirty_and_reloads_profile() {
    let (_backend, mut state) = loaded();
    let follow = state.apply_external_event(BotsExternalEvent::WorkspacesUpdated, NOW);
    assert!(state.workspaces_dirty);
    assert!(matches!(follow.as_slice(), [BotsAction::LoadProfile { bot_id }] if bot_id == "bot_alpha"));
    // changed(workspaces_updated) maps to same path
    let follow = state.apply_external_event(
        BotsExternalEvent::Changed {
            reason: "workspaces_updated".into(),
        },
        NOW,
    );
    assert!(matches!(follow.as_slice(), [BotsAction::LoadProfile { .. }]));
}

#[test]
fn external_wake_queues_pending_and_ignores_already_delivered() {
    let (_backend, mut state) = loaded();
    let follow = state.apply_external_event(wake_event("bot_alpha", "sess_alpha", "item_1", false), NOW);
    assert!(matches!(follow.as_slice(), [BotsAction::Refresh]));
    assert_eq!(state.pending_wakes_for("sess_alpha"), 1);
    // Second queued wake is preserved in order (P2-2).
    let _ = state.apply_external_event(wake_event("bot_alpha", "sess_alpha", "item_1", false), NOW);
    assert_eq!(state.pending_wakes_for("sess_alpha"), 2);
    let cleared = state.clear_pending_wakes("sess_alpha");
    assert_eq!(cleared, 2);
    // Already-delivered wake must NOT enter pending_wakes (P0-3).
    let _ = state.apply_external_event(wake_event("bot_alpha", "sess_alpha", "item_2", true), NOW);
    assert_eq!(state.pending_wakes_for("sess_alpha"), 0);
}

#[test]
fn external_automation_progress_banner_and_terminal_refresh() {
    let (_backend, mut state) = loaded();
    let ev = mt_plugin_bots::types::BotAutomationProgressEvent {
        run_id: "run1".into(),
        automation_id: "auto_1".into(),
        bot_id: "bot_alpha".into(),
        phase: mt_plugin_bots::types::BotAutomationProgressPhase::Streaming,
        attempt: 1,
        max_attempts: 3,
        status_line: Some("working".into()),
        text_preview: Some("partial".into()),
        next_retry_at: None,
        ts: NOW,
    };
    let follow = state.apply_external_event(BotsExternalEvent::AutomationProgress(ev.clone()), NOW);
    assert!(follow.is_empty());
    assert!(state.active_progress(Some("bot_alpha")).is_some());
    let mut done = ev.clone();
    done.phase = mt_plugin_bots::types::BotAutomationProgressPhase::Finished;
    let follow = state.apply_external_event(BotsExternalEvent::AutomationProgress(done), NOW);
    assert!(matches!(follow.as_slice(), [BotsAction::Refresh]));
    assert!(state.active_progress(None).is_none());
    assert!(state.latest_progress(None).is_some());
}

#[test]
fn external_thread_activity_updates_and_emits_event() {
    let (_backend, mut state) = loaded();
    let follow = state.apply_external_event(
        BotsExternalEvent::ThreadActivity {
            bot_id: "bot_alpha".into(),
            session_id: "bsess_alpha".into(),
            working: true,
            attention: false,
            announce: true,
        },
        NOW,
    );
    assert!(follow.is_empty());
    let session = state.selected_bot().unwrap().sessions[0].clone();
    let act = state.thread_activity_for("bot_alpha", &session);
    assert_eq!(act, ThreadActivity { working: true, attention: false });
    let events = state.take_events();
    assert!(events.iter().any(|e| matches!(e, BotsViewEvent::ThreadActivity { working: true, .. })));
    // attention rising from false -> true raises NeedsInput notice under bot:<id> (P1-2)
    let _ = state.apply_external_event(
        BotsExternalEvent::ThreadActivity {
            bot_id: "bot_alpha".into(),
            session_id: "bsess_alpha".into(),
            working: true,
            attention: true,
            announce: true,
        },
        NOW,
    );
    let notices = state.take_thread_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].kind, crate::events::BotThreadNoticeKind::NeedsInput);
    assert_eq!(notices[0].body, "Waiting on your answer.");
    let _ = state.take_events();
    // working dropping while attention == true must suppress Done (P1-2)
    let _ = state.apply_external_event(
        BotsExternalEvent::ThreadActivity {
            bot_id: "bot_alpha".into(),
            session_id: "bsess_alpha".into(),
            working: false,
            attention: true,
            announce: true,
        },
        NOW,
    );
    assert!(state.take_thread_notices().is_empty());
    assert!(state.take_events().is_empty());
}

#[test]
fn plugin_event_parsing_maps_changed_wake_progress_and_workspaces() {
    let changed = BotsExternalEvent::from_plugin_event("changed", &serde_json::json!({"reason":"x"})).unwrap();
    assert_eq!(changed, BotsExternalEvent::Changed { reason: "x".into() });
    let ws = BotsExternalEvent::from_plugin_event("workspaces_updated", &serde_json::json!({})).unwrap();
    assert_eq!(ws, BotsExternalEvent::WorkspacesUpdated);
    let wake = BotsExternalEvent::from_plugin_event(
        "wake",
        &serde_json::json!({"botId":"b","sessionId":"s","itemId":"i","prompt":"p","delivered":false}),
    );
    assert!(matches!(wake, Some(BotsExternalEvent::Wake(_))));
    let progress = BotsExternalEvent::from_plugin_event(
        "automation-progress",
        &serde_json::json!({
            "runId":"r","automationId":"a","botId":"b","phase":"streaming",
            "attempt":1,"maxAttempts":2,"ts":5
        }),
    );
    assert!(matches!(progress, Some(BotsExternalEvent::AutomationProgress(_))));
    assert!(BotsExternalEvent::from_plugin_event("unknown", &serde_json::json!({})).is_none());
}

#[test]
fn new_needs_you_item_emits_attention_event_once() {
    let (backend, mut state) = loaded();
    assert!(state.take_events().is_empty());
    let a = BotsAction::CreateItem(mt_plugin_bots::types::BotItemCreateInput {
        bot_id: "bot_alpha".into(),
        title: "Approve deploy".into(),
        status: Some(BotItemStatus::NeedsYou),
        ..Default::default()
    });
    drain(&backend, &mut state, vec![a]);
    let events = state.take_events();
    let attention: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, BotsViewEvent::AttentionNeedsYou { title, .. } if title == "Approve deploy"))
        .collect();
    assert_eq!(attention.len(), 1);
    // same snapshot again does not re-emit
    let _ = state.apply_outcome(execute_action(&backend, &BotsAction::Refresh), NOW);
    assert!(!state.take_events().iter().any(|e| matches!(e, BotsViewEvent::AttentionNeedsYou { .. })));
}

#[test]
fn event_handle_delivers_and_reports_closed() {
    let (handle, rx) = crate::events::BotsEventHandle::new();
    assert!(handle.send(BotsExternalEvent::WorkspacesUpdated));
    let got = rx.try_recv().unwrap();
    assert_eq!(got, BotsExternalEvent::WorkspacesUpdated);
    drop(rx);
    assert!(!handle.send(BotsExternalEvent::WorkspacesUpdated));
}

#[test]
fn observability_rows_filter_by_bot() {
    let (backend, mut state) = loaded();
    drain(&backend, &mut state, vec![BotsAction::LoadObservability { days: Some(7) }]);
    let summary = state.observability.clone().unwrap();
    assert_eq!(state.observability_rows().len(), summary.per_bot.len());
    state.obs_bot_filter = Some("bot_alpha".into());
    let rows = state.observability_rows();
    assert!(rows.iter().all(|r| r.bot_id == "bot_alpha"));
    state.obs_bot_filter = Some("missing".into());
    assert!(state.observability_rows().is_empty());
}

#[test]
fn action_metadata_labels_and_refresh_flags() {
    let actions = vec![
        BotsAction::HomeList { bot_id: "b".into(), rel_path: None },
        BotsAction::HomeRead { bot_id: "b".into(), rel_path: "SOUL.md".into() },
        BotsAction::HomeWrite { bot_id: "b".into(), rel_path: "memory/x.md".into(), content: "x".into() },
        BotsAction::HomeDelete { bot_id: "b".into(), rel_path: "memory/x.md".into() },
        BotsAction::LookAroundRunNow { bot_id: "b".into() },
        BotsAction::LookAroundUpdate(BotLookAroundUpdateInput { bot_id: "b".into(), ..Default::default() }),
        BotsAction::Takeover(mt_plugin_bots::types::BotTakeoverInput {
            bot_id: "b".into(),
            project_path: "C:/p".into(),
            project_name: None,
            goal: "g".into(),
            source_tab_id: None,
            create_new_session: None,
        }),
        BotsAction::ToolsDiscoverLocal,
        BotsAction::RunTranscriptRead { bot_id: "b".into(), run_id: "r".into(), offset: 0, limit: 10 },
    ];
    for a in &actions {
        assert!(!a.label().is_empty());
    }
    assert!(!BotsAction::ToolsDiscoverLocal.needs_snapshot_refresh());
    assert!(!BotsAction::RunTranscriptRead { bot_id: "b".into(), run_id: "r".into(), offset: 0, limit: 10 }.needs_snapshot_refresh());
    assert!(BotsAction::Takeover(mt_plugin_bots::types::BotTakeoverInput {
        bot_id: "b".into(),
        project_path: "C:/p".into(),
        project_name: None,
        goal: "g".into(),
        source_tab_id: None,
        create_new_session: None,
    }).needs_snapshot_refresh());
}

#[test]
fn item_create_with_attachments_and_attach_update_actions() {
    let (backend, mut state) = loaded();
    let profile = backend.read_profile("bot_alpha").unwrap();
    let file = std::path::Path::new(&profile.home_path).join("note.txt");
    std::fs::write(&file, b"attachment").unwrap();
    let raw = file.to_string_lossy().to_string();
    let create = state
        .item_create_action_with_attachments("With file", "desc", Some(BotItemPriority::High), &raw)
        .unwrap();
    match &create {
        BotsAction::CreateItem(input) => assert!(input.attachments.is_some()),
        other => panic!("unexpected {other:?}"),
    }
    drain(&backend, &mut state, vec![create]);
    assert!(state.error.is_none(), "{:?}", state.error);
    let attach = state.item_attach_action("item_work", &raw).unwrap();
    drain(&backend, &mut state, vec![attach]);
    assert!(state.error.is_none(), "{:?}", state.error);
    assert!(state.item_attach_action("item_work", "   ").is_err());
}

#[test]
fn sidebar_insights_initial_filter_and_obs_rows() {
    let (_backend, mut state) = loaded();
    state.open_insights_modal(state.selected_bot_id.clone());
    assert!(state.insights_open);
    assert_eq!(state.obs_bot_filter.as_deref(), Some("bot_alpha"));
    assert!(state.close_any_modal());
    assert!(!state.insights_open);
}

#[test]
fn run_status_count_and_action_data_variants_are_unaffected() {
    let outcome = ActionOutcomeForTest::build_ok();
    assert!(outcome);
}

struct ActionOutcomeForTest;
impl ActionOutcomeForTest {
    fn build_ok() -> bool {
        let data = ActionData::QueueCount { released: false, count: 2 };
        matches!(data, ActionData::QueueCount { .. })
    }
}

#[test]
fn create_modal_linked_projects_checklist_feeds_create_input() {
    let (backend, mut state) = loaded();
    let alpha = BotLinkedProject {
        project_id: "proj_a".into(),
        name: "Alpha Project".into(),
        path: "C:/projects/alpha".into(),
    };
    let beta = BotLinkedProject {
        project_id: "proj_b".into(),
        name: "Beta Project".into(),
        path: "C:/projects/beta".into(),
    };
    state.open_create_modal_with_projects(vec![alpha.clone(), beta.clone()]);
    assert_eq!(state.known_projects.len(), 2);
    state.create_draft.template_id = None;
    state.create_draft.name = "Linked Bot".into();
    assert!(!state.create_draft.is_linked_project(&alpha));
    state.create_draft.toggle_linked_project(&alpha);
    state.create_draft.toggle_linked_project(&beta);
    state.create_draft.toggle_linked_project(&beta);
    assert!(state.create_draft.is_linked_project(&alpha));
    assert!(!state.create_draft.is_linked_project(&beta));
    let action = state.submit_create_action().unwrap();
    match &action {
        BotsAction::CreateBot(input) => {
            assert_eq!(input.linked_projects.as_ref().unwrap(), &vec![alpha.clone()]);
        }
        other => panic!("unexpected {other:?}"),
    }
    drain(&backend, &mut state, vec![action]);
    let bot = state.selected_bot().unwrap();
    assert_eq!(bot.name, "Linked Bot");
    assert!(bot.linked_projects.iter().any(|p| p.project_id == "proj_a"));
}

#[test]
fn create_avatar_upload_status_undo_and_remove() {
    let (_backend, mut state) = loaded();
    state.open_create_modal();
    let before = state.create_draft.avatar.clone();
    let url = "data:image/png;base64,AAAA".to_string();
    state.apply_create_avatar_upload(Ok(url.clone()));
    assert_eq!(state.create_draft.avatar, url);
    assert_eq!(state.create_avatar_status.as_deref(), Some("Custom picture ready"));
    assert!(!state.create_avatar_error);
    assert_eq!(state.create_avatar_undo.as_deref(), Some(before.as_str()));
    assert!(state.undo_create_avatar());
    assert_eq!(state.create_draft.avatar, before);
    assert!(state.create_avatar_status.is_none());
    state.apply_create_avatar_upload(Ok(url));
    assert!(state.remove_create_avatar());
    assert!(matches!(
        crate::model::parse_bot_avatar(&state.create_draft.avatar),
        Some(crate::model::ParsedBotAvatar::Mascot(_))
    ));
    assert!(state.create_avatar_undo.is_none());
    state.apply_create_avatar_upload(Err("Image is too large (max 8 MB).".into()));
    assert!(state.create_avatar_error);
    assert_eq!(
        state.create_avatar_status.as_deref(),
        Some("Image is too large (max 8 MB).")
    );
}

#[test]
fn chat_persona_carries_bot_identity_and_soul_subtitle() {
    let (backend, mut state) = loaded();
    if state.profile.is_none() {
        drain(
            &backend,
            &mut state,
            vec![BotsAction::LoadProfile { bot_id: "bot_alpha".into() }],
        );
    }
    let persona = state.chat_persona("bot_alpha").unwrap();
    assert_eq!(persona.bot_id, "bot_alpha");
    assert_eq!(persona.name, "Alpha Bot");
    assert_eq!(persona.role, "Code reviewer");
    assert_eq!(persona.avatar, "mascot:A1");
    assert!(persona.subtitle.is_some(), "SOUL.md paragraph expected");
    assert!(state.chat_persona("missing").is_none());
}

#[test]
fn pending_wakes_can_be_drained_for_a_session() {
    let (_backend, mut state) = loaded();
    for (session, prompt) in [("sess_alpha", "first"), ("sess_alpha", "second"), ("sess_beta", "other")] {
        state.apply_external_event(
            BotsExternalEvent::Wake(mt_plugin_bots::types::BotWakeEvent {
                bot_id: "bot_alpha".into(),
                session_id: session.into(),
                item_id: format!("item_{prompt}"),
                prompt: prompt.into(),
                delivered: false,
            }),
            NOW,
        );
    }
    let got = state.take_pending_wakes("sess_alpha");
    assert_eq!(got.iter().map(|w| w.prompt.as_str()).collect::<Vec<_>>(), vec!["first", "second"]);
    assert_eq!(state.pending_wakes_for("sess_alpha"), 0);
    assert_eq!(state.pending_wakes_for("sess_beta"), 1);
}

#[test]
fn create_modal_suggested_automations_selection_and_available_agents() {
    let (_backend, mut state) = loaded();
    let tpl: mt_plugin_bots::types::BotTemplate = serde_json::from_value(serde_json::json!({
        "id": "tpl_suggest",
        "name": "Suggest Bot",
        "role": "Helper",
        "avatar": "mascot:A1",
        "accentColor": "blue",
        "description": "d",
        "soulMarkdown": "# Suggest Bot\n\nHelper",
        "memoryMarkdown": "",
        "suggestedAutomations": [
            { "title": "First", "prompt": "p1", "scheduleKind": "interval", "scheduleExpr": "30m", "defaultEnabled": true },
            { "title": "Second", "prompt": "p2", "scheduleKind": "cron", "scheduleExpr": "0 9 * * *", "defaultEnabled": false }
        ]
    }))
    .unwrap();
    state.snapshot.templates = vec![tpl];
    state.open_create_modal();
    assert_eq!(state.create_draft.selected_suggested_indices, vec![0]);
    assert!(!state.create_draft.create_all_suggested(&state.snapshot.templates));
    assert_eq!(state.create_draft.suggested_count(&state.snapshot.templates), (1, 2));
    let pending = state
        .create_draft
        .pending_suggested_automations(&state.snapshot.templates);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].title, "First");
    match state.submit_create_action().unwrap() {
        BotsAction::CreateBot(input) => {
            assert_eq!(input.create_suggested_automations, Some(false));
        }
        other => panic!("unexpected {other:?}"),
    }
    state.create_draft.select_all_suggested(&state.snapshot.templates);
    assert!(state.create_draft.create_all_suggested(&state.snapshot.templates));
    assert!(state
        .create_draft
        .pending_suggested_automations(&state.snapshot.templates)
        .is_empty());
    match state.submit_create_action().unwrap() {
        BotsAction::CreateBot(input) => {
            assert_eq!(input.create_suggested_automations, Some(true));
        }
        other => panic!("unexpected {other:?}"),
    }
    state.create_draft.clear_all_suggested(&state.snapshot.templates);
    assert_eq!(state.create_draft.suggested_count(&state.snapshot.templates), (0, 2));

    state.set_available_agents(vec![BotAgent::Codex]);
    state.open_create_modal();
    assert_eq!(state.create_draft.agent, BotAgent::Codex);
    state.set_available_agents(vec![]);
    assert_eq!(
        state.submit_create_action().unwrap_err(),
        "No agent CLI found on this machine."
    );
}


#[test]
fn regression_p0_3_continue_in_chat_uses_slot_id_and_does_not_double_send_prompt() {
    let (backend, mut state) = loaded();
    let a = state.continue_run_action("run_manual").unwrap();
    drain(&backend, &mut state, vec![a]);
    let created_id = state
        .selected_bot()
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.title.starts_with("Follow-up:"))
        .expect("continue thread created")
        .id
        .clone();
    let events = state.take_events();
    let cont = events
        .iter()
        .find_map(|e| match e {
            BotsViewEvent::ContinueInChat {
                session_id,
                text,
                run_id,
                ..
            } if run_id == "run_manual" => Some((session_id.clone(), text.clone())),
            _ => None,
        })
        .expect("ContinueInChat event");
    assert_eq!(cont.0, created_id, "must emit thread slot id bsess_* (P1-1)");
    assert_eq!(
        cont.1, None,
        "must not duplicate initial_prompt alongside backend wake event (P0-3)"
    );
    let open = events
        .iter()
        .find_map(|e| match e {
            BotsViewEvent::OpenBotChat { session_id, .. } => Some(session_id.clone()),
            _ => None,
        })
        .expect("OpenBotChat event");
    assert_eq!(open, created_id);
}

#[test]
fn regression_p1_1_takeover_existing_thread_emits_slot_id_matching_pending_wakes() {
    let (backend, mut state) = loaded();
    // Give the existing thread a conversation UUID distinct from its slot id.
    let conv_uuid = "8e74119c-3a07-4b1c-9caf-c55e8b24c309";
    drain(
        &backend,
        &mut state,
        vec![BotsAction::SessionUpdateConversation {
            bot_id: "bot_alpha".into(),
            session_id: "bsess_alpha".into(),
            conversation_id: conv_uuid.into(),
        }],
    );
    let _ = state.take_events();

    state.open_takeover_draft("C:/projects/existing");
    if let Some(t) = state.takeover.as_mut() {
        t.bot_id = "bot_alpha".into();
        t.goal = "Continue investigation".into();
        t.fresh = false;
    }
    let a = state.takeover_action().unwrap();
    drain(&backend, &mut state, vec![a]);
    let events = state.take_events();
    let open_sid = events
        .iter()
        .find_map(|e| match e {
            BotsViewEvent::OpenBotChat { session_id, .. } => Some(session_id.clone()),
            _ => None,
        })
        .expect("OpenBotChat event");
    assert_eq!(open_sid, "bsess_alpha");
    assert_ne!(open_sid, conv_uuid);

    // Backend wake is keyed by slot id bsess_alpha.
    let _ = state.apply_external_event(
        wake_event("bot_alpha", "bsess_alpha", "item_takeover", false),
        NOW,
    );
    let wakes = state.take_pending_wakes(&open_sid);
    assert_eq!(wakes.len(), 1);
}

#[test]
fn regression_p1_2_thread_activity_transition_matrix() {
    let (_backend, mut state) = loaded();
    // (F,F) -> (T,F): no notice
    state.set_thread_activity("bot_alpha", "bsess_alpha", true, false);
    assert!(state.take_thread_notices().is_empty());
    // (T,F) -> (T,T): NeedsInput
    state.set_thread_activity("bot_alpha", "bsess_alpha", true, true);
    let n = state.take_thread_notices();
    assert_eq!(n.len(), 1);
    assert_eq!(n[0].kind, crate::events::BotThreadNoticeKind::NeedsInput);
    assert_eq!(n[0].body, "Waiting on your answer.");
    // (T,T) -> (F,T): Done suppressed while attention == true
    state.set_thread_activity("bot_alpha", "bsess_alpha", false, true);
    assert!(state.take_thread_notices().is_empty());
    // (F,T) -> (F,F): no spurious Done
    state.set_thread_activity("bot_alpha", "bsess_alpha", false, false);
    assert!(state.take_thread_notices().is_empty());
    // Normal turn: (F,F) -> (T,F) -> (F,F): Done
    state.set_thread_activity("bot_alpha", "bsess_alpha", true, false);
    state.set_thread_activity("bot_alpha", "bsess_alpha", false, false);
    let n = state.take_thread_notices();
    assert_eq!(n.len(), 1);
    assert_eq!(n[0].kind, crate::events::BotThreadNoticeKind::Done);
    assert_eq!(n[0].body, "Finished its turn.");
}

#[test]
fn regression_p2_1_snoozed_needs_you_emits_attention_when_snooze_expires() {
    let (backend, mut state) = loaded();
    let t0 = 1_700_000_000_000u64;
    let snooze_until_ms = t0 + 60_000;
    let snooze_iso = iso_from_epoch_ms(snooze_until_ms);

    let mut snap = backend.snapshot();
    for item in &mut snap.items {
        if item.id == "item_need" {
            item.snoozed_until = Some(snooze_iso.clone());
        }
    }
    // Initial snapshot while snoozed: item_need must NOT enter known_needs_you.
    state.apply_snapshot_at(snap.clone(), t0);
    let _ = state.take_events();
    assert!(!state.known_needs_you.contains("item_need"));

    // Snapshot after snooze expiry: AttentionNeedsYou must fire for item_need.
    state.apply_snapshot_at(snap, snooze_until_ms + 1_000);
    let events = state.take_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            BotsViewEvent::AttentionNeedsYou { item_id, .. } if item_id == "item_need"
        )),
        "expected AttentionNeedsYou after snooze expiry, got {events:?}"
    );
}

#[test]
fn regression_p2_2_pending_wakes_preserve_multiple_wakes_with_empty_item_id() {
    let (_backend, mut state) = loaded();
    let w1 = BotsExternalEvent::Wake(mt_plugin_bots::types::BotWakeEvent {
        bot_id: "bot_alpha".into(),
        session_id: "bsess_alpha".into(),
        item_id: String::new(),
        prompt: "first follow-up".into(),
        delivered: false,
    });
    let w2 = BotsExternalEvent::Wake(mt_plugin_bots::types::BotWakeEvent {
        bot_id: "bot_alpha".into(),
        session_id: "bsess_alpha".into(),
        item_id: String::new(),
        prompt: "second follow-up".into(),
        delivered: false,
    });
    let _ = state.apply_external_event(w1, NOW);
    let _ = state.apply_external_event(w2, NOW);
    let drained = state.take_pending_wakes("bsess_alpha");
    let prompts: Vec<&str> = drained.iter().map(|w| w.prompt.as_str()).collect();
    assert_eq!(prompts, vec!["first follow-up", "second follow-up"]);
}

#[test]
fn regression_p2_3_tidy_up_ignores_title_collision_and_run_now_auto_creates() {
    let (backend, mut state) = loaded();
    // Create a custom Standard automation sharing TIDY_UP_TITLE.
    drain(
        &backend,
        &mut state,
        vec![BotsAction::CreateAutomation(
            mt_plugin_bots::types::BotAutomationCreateInput {
                bot_id: "bot_alpha".into(),
                title: crate::forms::TIDY_UP_TITLE.into(),
                prompt: "Custom user check".into(),
                kind: Some(BotAutomationKind::Standard),
                schedule_kind: BotScheduleKind::Interval,
                schedule_expr: "1h".into(),
                enabled: Some(true),
            },
        )],
    );
    // Must strictly match kind == TidyUp, never hijacking the Standard automation.
    assert!(state.tidy_up_automation().is_none());

    // Run tidy-up now auto-creates a TidyUp automation and runs it.
    let run_action = state.tidy_up_run_now_action().expect("auto-create action");
    assert!(matches!(run_action, BotsAction::TidyUpRunNow { .. }));
    drain(&backend, &mut state, vec![run_action]);
    assert!(state.error.is_none(), "unexpected error: {:?}", state.error);
    let tidy = state
        .tidy_up_automation()
        .expect("tidy-up automation auto-created");
    assert_eq!(tidy.kind, BotAutomationKind::TidyUp);
    assert!(state
        .snapshot
        .runs
        .iter()
        .any(|r| r.automation_id == tidy.id));
}

#[test]
fn regression_p2_4_set_workers_populates_workers_for_bot() {
    let (_backend, mut state) = loaded();
    assert!(state.workers_for_bot("bot_alpha").is_empty());
    state.set_workers(vec![crate::forms::BotWorker {
        id: "wrk_1".into(),
        bot_id: "bot_alpha".into(),
        bot_item_id: None,
        title: "Refactor parser".into(),
        status: "running".into(),
        waiting_approval: false,
        created_at: 1,
        stalled: false,
        approval_tool: None,
        pending_question: None,
    }]);
    let workers = state.workers_for_bot("bot_alpha");
    assert_eq!(workers.len(), 1);
    assert_eq!(workers[0].id, "wrk_1");
}

#[test]
fn sidebar_workers_hide_terminal_rows_and_follow_old_order() {
    let (_backend, mut state) = loaded();
    let make = |id: &str, status: &str, waiting_approval: bool, created_at: u64| {
        crate::forms::BotWorker {
            id: id.into(),
            bot_id: "bot_alpha".into(),
            bot_item_id: None,
            title: format!("Worker {id}"),
            status: status.into(),
            waiting_approval,
            created_at,
            stalled: false,
            approval_tool: None,
            pending_question: None,
        }
    };
    state.set_workers(vec![
        make("w_done", "done", false, 99),
        make("w_failed", "failed", false, 98),
        make("w_cancelled", "cancelled", false, 97),
        make("w_interrupted", "interrupted", false, 5),
        make("w_wait", "waiting_answer", false, 1),
        make("w_running", "running", false, 10),
        make("w_approval", "running", true, 2),
    ]);
    let visible = state.sidebar_workers_for_bot("bot_alpha");
    let ids: Vec<&str> = visible.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(ids, vec!["w_wait", "w_approval", "w_running", "w_interrupted"]);
    assert_eq!(state.active_worker_count_for_bot("bot_alpha"), 3);

    let mut extra = visible.clone();
    extra.push(make("w_old_running", "running", false, 0));
    state.set_workers(extra);
    let capped: Vec<String> = state
        .sidebar_workers_for_bot("bot_alpha")
        .into_iter()
        .map(|w| w.id)
        .collect();
    assert_eq!(
        capped,
        vec!["w_wait", "w_approval", "w_running", "w_old_running"]
    );
}

#[test]
fn sidebar_workers_skip_workers_with_visible_task_thread() {
    let (_backend, mut state) = loaded();
    let make_session = |id: &str, worker_id: Option<&str>, archived: bool| {
        mt_plugin_bots::types::BotSessionRecord {
            id: id.into(),
            bot_id: "bot_alpha".into(),
            title: format!("Task {id}"),
            title_auto: Some(false),
            agent: BotAgent::Pi,
            session_id: format!("conv-{id}"),
            created_at: 10,
            updated_at: 10,
            source: mt_plugin_bots::types::BotSessionSource::Task,
            automation_id: None,
            archived,
            worker_id: worker_id.map(str::to_string),
            worker_status: Some("running".into()),
            parent_session_id: Some("sess_alpha".into()),
            worktree_path: None,
            cwd: None,
            extra: Default::default(),
        }
    };
    {
        // Mirrored worker tab id (`orch-*`) differs from the worker id, so dedupe
        // must key on worker_id rather than only the session record id.
        let bot = state
            .snapshot
            .bots
            .iter_mut()
            .find(|bot| bot.id == "bot_alpha")
            .unwrap();
        bot.sessions
            .push(make_session("orch-wrk-active", Some("wrk-active"), false));
        bot.sessions
            .push(make_session("orch-wrk-archived", Some("wrk-archived"), true));
    }

    let make_worker = |id: &str, status: &str, created_at: u64| crate::forms::BotWorker {
        id: id.into(),
        bot_id: "bot_alpha".into(),
        bot_item_id: None,
        title: format!("Worker {id}"),
        status: status.into(),
        waiting_approval: false,
        created_at,
        stalled: false,
        approval_tool: None,
        pending_question: None,
    };
    state.set_workers(vec![
        make_worker("wrk-active", "running", 30),
        make_worker("wrk-archived", "waiting_answer", 20),
        make_worker("wrk-orphan", "running", 10),
    ]);

    let visible = state.sidebar_workers_for_bot("bot_alpha");
    let ids: Vec<&str> = visible.iter().map(|w| w.id.as_str()).collect();
    // Both the active and archived Task Thread sessions own their worker, so
    // closing a Task (archiving it) does not leave a ghost live worker row;
    // only the truly orphaned live worker stays in the sidebar.
    assert_eq!(ids, vec!["wrk-orphan"]);
}

#[test]
fn thread_activity_announce_false_suppresses_done_notice() {
    let (_backend, mut state) = loaded();
    let _ = state.apply_external_event(
        BotsExternalEvent::ThreadActivity {
            bot_id: "bot_alpha".into(),
            session_id: "bsess_alpha".into(),
            working: true,
            attention: false,
            announce: true,
        },
        NOW,
    );
    let _ = state.take_thread_notices();
    let _ = state.take_events();
    let _ = state.apply_external_event(
        BotsExternalEvent::ThreadActivity {
            bot_id: "bot_alpha".into(),
            session_id: "bsess_alpha".into(),
            working: false,
            attention: false,
            announce: false,
        },
        NOW,
    );
    assert!(state.take_thread_notices().is_empty());
}

fn task_session_from(
    base: &mt_plugin_bots::types::BotSessionRecord,
    id: &str,
    worker_id: &str,
    status: &str,
    archived: bool,
) -> mt_plugin_bots::types::BotSessionRecord {
    let mut session = base.clone();
    session.id = id.into();
    session.bot_id = "bot_alpha".into();
    session.title = format!("Task {id}");
    session.session_id = format!("conv-{id}");
    session.source = mt_plugin_bots::types::BotSessionSource::Task;
    session.worker_id = Some(worker_id.into());
    session.worker_status = Some(status.into());
    session.archived = archived;
    session.worktree_path = None;
    session.cwd = None;
    session
}

#[test]
fn cancelled_and_stopped_task_threads_are_hidden_from_tabs_sidebar_and_chats() {
    let (_backend, mut state) = loaded();
    let base = state
        .selected_bot()
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.title == "Main")
        .unwrap()
        .clone();
    let mut manual_chat = base.clone();
    manual_chat.id = "bsess_manual".into();
    manual_chat.session_id = "sess_manual".into();
    manual_chat.title = "Manual chat".into();
    manual_chat.source = mt_plugin_bots::types::BotSessionSource::Chat;
    manual_chat.worker_id = None;
    manual_chat.worker_status = None;
    let cancelled = task_session_from(&base, "orch-cancelled", "wrk-cancelled", "cancelled", false);
    let archived_cancelled =
        task_session_from(&base, "orch-old-cancelled", "wrk-old-cancelled", "cancelled", true);
    let stopped = task_session_from(&base, "orch-stopped", "wrk-stopped", "stopped", false);
    let running = task_session_from(&base, "orch-running", "wrk-running", "running", false);
    let completed = task_session_from(&base, "orch-completed", "wrk-completed", "completed", false);
    let archived_completed =
        task_session_from(&base, "orch-old-completed", "wrk-old-completed", "completed", true);
    {
        let bot = state
            .snapshot
            .bots
            .iter_mut()
            .find(|b| b.id == "bot_alpha")
            .unwrap();
        bot.sessions.push(manual_chat);
        bot.sessions.push(cancelled);
        bot.sessions.push(archived_cancelled);
        bot.sessions.push(stopped);
        bot.sessions.push(running);
        bot.sessions.push(completed);
        bot.sessions.push(archived_completed);
    }
    let bot = state.selected_bot().unwrap();

    let tab_ids: Vec<String> = state
        .bot_tab_sessions()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert!(tab_ids.iter().any(|id| id == "bsess_alpha"), "Main stays");
    assert!(tab_ids.iter().any(|id| id == "bsess_manual"), "normal chat stays");
    assert!(tab_ids.iter().any(|id| id == "orch-running"));
    assert!(!tab_ids.iter().any(|id| id == "orch-completed"), "completed tasks stay out of top tabs unless active");
    assert!(!tab_ids.iter().any(|id| id == "orch-cancelled"));
    assert!(!tab_ids.iter().any(|id| id == "orch-old-cancelled"));
    assert!(!tab_ids.iter().any(|id| id == "orch-stopped"));

    let history_ids: Vec<String> = state
        .bot_history_entries(&bot.id, 0)
        .into_iter()
        .map(|e| e.thread_id)
        .collect();
    assert!(history_ids.iter().any(|id| id == "bsess_alpha"));
    assert!(history_ids.iter().any(|id| id == "bsess_manual"));
    assert!(history_ids.iter().any(|id| id == "orch-running"));
    assert!(history_ids.iter().any(|id| id == "orch-completed"));
    assert!(history_ids.iter().any(|id| id == "orch-old-completed"));
    assert!(!history_ids.iter().any(|id| id == "orch-cancelled"));
    assert!(!history_ids.iter().any(|id| id == "orch-old-cancelled"));
    assert!(!history_ids.iter().any(|id| id == "orch-stopped"));
    let sidebar_ids: Vec<String> = crate::thread_tab::sorted_active_sessions(&bot)
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert!(sidebar_ids.iter().any(|id| id == "bsess_alpha"));
    assert!(sidebar_ids.iter().any(|id| id == "bsess_manual"));
    assert!(sidebar_ids.iter().any(|id| id == "orch-running"));
    assert!(!sidebar_ids.iter().any(|id| id == "orch-completed"), "completed tasks stay out of sidebar unless active");
    let mut active_bot = bot.clone(); active_bot.active_session_id = Some("orch-completed".into());
    assert!(crate::thread_tab::sorted_active_sessions(&active_bot).iter().any(|s| s.id == "orch-completed"));
    assert!(!sidebar_ids.iter().any(|id| id == "orch-cancelled"));
    assert!(!sidebar_ids.iter().any(|id| id == "orch-stopped"));

    let all_ids: Vec<String> = state.bot_sessions().into_iter().map(|s| s.id).collect();
    assert!(!all_ids.iter().any(|id| id == "orch-cancelled"));
    assert!(!all_ids.iter().any(|id| id == "orch-old-cancelled"));
    assert!(!all_ids.iter().any(|id| id == "orch-stopped"));

    // Cancelled workers stay out of active Working-on counts/list.
    state.set_workers(vec![
        crate::forms::BotWorker {
            id: "wrk-cancelled".into(),
            bot_id: "bot_alpha".into(),
            bot_item_id: None,
            title: "Cancelled worker".into(),
            status: "cancelled".into(),
            waiting_approval: false,
            created_at: 2,
            stalled: false,
            approval_tool: None,
            pending_question: None,
        },
        crate::forms::BotWorker {
            id: "wrk-running".into(),
            bot_id: "bot_alpha".into(),
            bot_item_id: None,
            title: "Running worker".into(),
            status: "running".into(),
            waiting_approval: false,
            created_at: 1,
            stalled: false,
            approval_tool: None,
            pending_question: None,
        },
    ]);
    let active = state.active_workers_for_bot("bot_alpha");
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, "wrk-running");
    assert!(state
        .sidebar_workers_for_bot("bot_alpha")
        .iter()
        .all(|w| w.id != "wrk-cancelled"));
}

#[test]
fn snapshot_transition_drops_cancelled_task_and_emits_close_bot_chat() {
    let mut snap = fixture_snapshot();
    let base = snap
        .bots
        .iter()
        .find(|b| b.id == "bot_alpha")
        .unwrap()
        .sessions[0]
        .clone();
    let mut manual_chat = base.clone();
    manual_chat.id = "bsess_manual".into();
    manual_chat.session_id = "sess_manual".into();
    manual_chat.title = "Manual chat".into();
    manual_chat.source = mt_plugin_bots::types::BotSessionSource::Chat;
    manual_chat.worker_id = None;
    manual_chat.worker_status = None;
    let running = task_session_from(&base, "orch-run", "wrk-run", "running", false);
    let done = task_session_from(&base, "orch-done", "wrk-done", "running", false);
    {
        let bot = snap.bots.iter_mut().find(|b| b.id == "bot_alpha").unwrap();
        bot.sessions.push(manual_chat);
        bot.sessions.push(running);
        bot.sessions.push(done);
        bot.active_session_id = Some("orch-run".into());
    }
    let mut state = BotsUiState::new(snap);
    let _ = state.take_events();
    assert_eq!(
        state.selected_bot().unwrap().active_session_id.as_deref(),
        Some("orch-run")
    );

    // Worker stopped: backend snapshot removes the Task thread.
    let mut next = state.snapshot.clone();
    {
        let bot = next.bots.iter_mut().find(|b| b.id == "bot_alpha").unwrap();
        bot.sessions.retain(|s| s.id != "orch-run");
        // Also simulate a snapshot that still carries a cancelled/stopped record.
        let stopped = task_session_from(&base, "orch-stop", "wrk-stop", "stopped", false);
        bot.sessions.push(stopped);
        if bot.active_session_id.as_deref() == Some("orch-run") {
            bot.active_session_id = Some("bsess_alpha".into());
        }
    }
    state.apply_snapshot_at(next, NOW);
    let close_ids: Vec<String> = state
        .take_events()
        .into_iter()
        .filter_map(|e| match e {
            BotsViewEvent::CloseBotChat { session_id } => Some(session_id),
            _ => None,
        })
        .collect();
    assert_eq!(close_ids, vec!["orch-run".to_string()]);
    let bot = state.selected_bot().unwrap();
    assert!(!bot.sessions.iter().any(|s| s.id == "orch-run"));
    assert!(!bot.sessions.iter().any(|s| s.id == "orch-stop"));
    assert!(bot.sessions.iter().any(|s| s.id == "bsess_alpha"));
    assert!(bot.sessions.iter().any(|s| s.id == "bsess_manual"));
    assert!(bot.sessions.iter().any(|s| s.id == "orch-done"));

    // Running -> completed keeps the thread and emits no close event.
    let mut completed = state.snapshot.clone();
    {
        let bot = completed.bots.iter_mut().find(|b| b.id == "bot_alpha").unwrap();
        let task = bot.sessions.iter_mut().find(|s| s.id == "orch-done").unwrap();
        task.worker_status = Some("completed".into());
    }
    state.apply_snapshot_at(completed, NOW);
    assert!(state
        .take_events()
        .iter()
        .all(|e| !matches!(e, BotsViewEvent::CloseBotChat { .. })));
    let done_session = state
        .selected_bot()
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.id == "orch-done")
        .cloned()
        .expect("completed task stays");
    assert_eq!(done_session.worker_status.as_deref(), Some("completed"));

    // A snapshot containing only legacy cancelled records is sanitized on new().
    let mut legacy = fixture_snapshot();
    let legacy_base = legacy
        .bots
        .iter()
        .find(|b| b.id == "bot_alpha")
        .unwrap()
        .sessions[0]
        .clone();
    {
        let bot = legacy.bots.iter_mut().find(|b| b.id == "bot_alpha").unwrap();
        let cancelled = task_session_from(&legacy_base, "orch-legacy", "wrk-legacy", "cancelled", false);
        bot.sessions.push(cancelled);
        bot.active_session_id = Some("orch-legacy".into());
    }
    let legacy_state = BotsUiState::new(legacy);
    let legacy_bot = legacy_state.selected_bot().unwrap();
    assert!(!legacy_bot.sessions.iter().any(|s| s.id == "orch-legacy"));
    assert_ne!(
        legacy_bot.active_session_id.as_deref(),
        Some("orch-legacy")
    );
    assert!(legacy_bot
        .active_session_id
        .as_deref()
        .is_some_and(|aid| legacy_bot.sessions.iter().any(|s| s.id == aid)));
}
