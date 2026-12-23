//! Headless state smoke over a real fixture groups store (temp dir):
//! `GroupsBackend::open_store` + `GroupsUiState` drive the full flow without
//! creating a GPUI window/GPU context.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use mt_gpui_groups::backend::{BackendMode, CreateGroupRequest, GroupsBackend};
use mt_gpui_groups::model::{format_reply_mode_label, RoundKind};
use mt_gpui_groups::state::{DrawerTab, GroupsUiState};
use mt_plugin_bots::store::BotStore;
use mt_plugin_bots::types::{BotRecord, BotRegistryFile, BOTS_STORE_VERSION};
use mt_plugin_groups::groups::BotGroupReplyMode;

static SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "mt-gpui-groups-smoke-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fixture_bot(id: &str, name: &str, status: &str) -> BotRecord {
    let home = std::env::temp_dir().join(format!("mt-gpui-bot-{id}"));
    serde_json::from_value(serde_json::json!({
        "id": id,
        "name": name,
        "folder": id,
        "homePath": home.to_string_lossy().to_string(),
        "role": "Engineer",
        "avatar": name.chars().take(2).collect::<String>().to_uppercase(),
        "accentColor": "blue",
        "status": status,
        "agent": "pi",
        "permission": "acceptEdits",
        "sessions": [],
        "linkedProjects": [],
        "createdAt": 1000u64,
        "updatedAt": 1000u64
    }))
    .unwrap()
}

fn write_bots(dir: &Path) {
    BotStore::new(dir)
        .save_registry(&BotRegistryFile {
            version: BOTS_STORE_VERSION,
            bots: vec![
                fixture_bot("bot-a", "Alpha", "active"),
                fixture_bot("bot-b", "Beta", "active"),
                fixture_bot("bot-c", "Gamma", "paused"),
            ],
            preserved_bots: Vec::new(),
            extra: serde_json::Map::new(),
        })
        .unwrap();
}

#[test]
fn fixture_store_drives_sidebar_timeline_composer_and_charter() {
    let dir = temp_dir("flow");
    write_bots(&dir);

    let seeded = GroupsBackend::open_store(&dir);
    let created = seeded
        .create_group(CreateGroupRequest {
            name: "Fixture Room".into(),
            reply_mode: Some(BotGroupReplyMode::Mentions),
            default_bot_id: Some("bot-a".into()),
            member_bot_ids: vec!["bot-a".into(), "bot-b".into()],
            allow_peer_mentions: Some(true),
            group_md: Some("# Fixture Room\nKeep replies short.\n".into()),
        })
        .unwrap();

    // Fresh backend over the same directory reads the persisted groups.json.
    let reopened = GroupsBackend::open_store(&dir);
    let groups = reopened.list_groups().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].id, created.id);
    assert_eq!(groups[0].members.len(), 2);

    let mut state = GroupsUiState::new(reopened.mode());
    assert_eq!(state.backend_mode, BackendMode::StoreOnly);
    state.apply_snapshot(groups, reopened.list_bots());
    assert_eq!(state.selected_group_id.as_deref(), Some(created.id.as_str()));

    let rows = state.sidebar_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "Fixture Room");
    assert_eq!(rows[0].member_count, 2);
    assert_eq!(rows[0].active_member_count, 2);

    // Timeline: empty first, then populated from the backend page.
    let empty_page = reopened.messages_page(&created.id, None, Some(50)).unwrap();
    state.apply_latest_page(empty_page);
    assert!(state.rounds_for_group(&created.id).is_empty());

    // Composer: mention autocomplete + expected responder preview.
    state.set_draft(&created.id, "Please check @Be".into(), 18);
    assert!(state.mention.is_open());
    assert_eq!(state.mention.candidates[0].bot_id, "bot-b");
    let accepted = state.accept_mention(&created.id).unwrap();
    assert_eq!(accepted.text, "Please check @Beta ");
    let preview = state.draft_preview(&created.id).unwrap();
    assert_eq!(preview.responders.len(), 1);
    assert_eq!(preview.responders[0].name, "Beta");
    assert_eq!(preview.summary, "Will reply: Beta");

    // Send through the store backend (dispatch unavailable): message persists,
    // turns fail, state surfaces the explicit error and round placeholders.
    let (text, cid, revision) = state.begin_send(&created.id).unwrap();
    let sent = reopened
        .send(&created.id, &text, Some(&cid), Some(revision))
        .unwrap();
    assert!(!sent.dispatched);
    state.apply_send_outcome(sent);
    assert!(state.draft(&created.id).is_empty());
    assert!(state
        .chat_state(&created.id)
        .unwrap()
        .error
        .as_deref()
        .is_some_and(|e| e.contains("dispatch backend")));
    let rounds = state.rounds_for_group(&created.id);
    assert_eq!(rounds.len(), 1);
    assert_eq!(rounds[0].kind, RoundKind::Round);
    assert_eq!(
        rounds[0]
            .owner_message
            .as_ref()
            .map(|m| m.text.as_str()),
        Some("Please check @Beta")
    );
    assert_eq!(rounds[0].replies.len(), 1);
    assert_eq!(rounds[0].replies[0].bot_name.as_deref(), Some("Beta"));

    // Reload the latest page merges without duplicating the owner message.
    let page = reopened.messages_page(&created.id, None, Some(50)).unwrap();
    assert_eq!(page.total, 1);
    state.apply_latest_page(page);
    let rounds = state.rounds_for_group(&created.id);
    assert_eq!(rounds.len(), 1);
    assert_eq!(
        rounds[0]
            .owner_message
            .as_ref()
            .map(|m| m.text.as_str()),
        Some("Please check @Beta")
    );

    // Stop flow updates revision and stopped-through on the state copy.
    let stopped = reopened.stop(&created.id, None).unwrap();
    state.apply_stop_outcome(stopped);
    assert_eq!(state.group(&created.id).unwrap().stopped_through_sequence, 1);
    assert!(state
        .notice
        .as_deref()
        .is_some_and(|n| n.starts_with("Stopped ")));

    // Charter & artifacts drawer state wired to the real store.
    let md = reopened.read_group_md(&created.id).unwrap();
    assert!(md.contains("Fixture Room"));
    state.ensure_files_state(&created.id).open = true;
    state.ensure_files_state(&created.id).tab = DrawerTab::Charter;
    state.apply_charter_loaded(&created.id, md);
    assert!(!state.files_state(&created.id).unwrap().charter_dirty());
    state.ensure_files_state(&created.id).charter_draft =
        "# Fixture Room\nUpdated charter.\n".into();
    let save_content = state.begin_charter_save(&created.id).unwrap();
    reopened.write_group_md(&created.id, &save_content).unwrap();
    state.apply_charter_saved(&created.id);
    assert_eq!(
        reopened.read_group_md(&created.id).unwrap(),
        "# Fixture Room\nUpdated charter.\n"
    );

    let entry = reopened
        .write_artifact(&created.id, "reports/summary.md", "All green\n")
        .unwrap();
    let root_entries = reopened.list_artifacts(&created.id, None).unwrap();
    state.apply_artifacts_dir(&created.id, String::new(), root_entries);
    assert_eq!(
        state.files_state(&created.id).unwrap().dir_entries[""][0].name,
        "reports"
    );
    let sub_entries = reopened
        .list_artifacts(&created.id, Some("reports"))
        .unwrap();
    state.apply_artifacts_dir(&created.id, "reports".into(), sub_entries);
    state.ensure_files_state(&created.id).selected_path = Some(entry.rel_path.clone());
    let data = reopened
        .read_artifact(&created.id, &entry.rel_path)
        .unwrap();
    state.apply_artifact_file(&created.id, &entry.rel_path, data);
    assert_eq!(
        state.files_state(&created.id).unwrap().file_draft,
        "All green\n"
    );

    // Rename + peer toggle through settings patch builders and backend.
    let peer_patch = state.peer_toggle_request(&created.id).unwrap();
    let updated = reopened.update_group(&created.id, peer_patch).unwrap();
    state.upsert_group(updated);
    let rename_patch = state.rename_request(&created.id, "  Renamed Room ").unwrap();
    let renamed = reopened.update_group(&created.id, rename_patch).unwrap();
    state.apply_renamed(renamed);
    assert_eq!(state.group(&created.id).unwrap().name, "Renamed Room");
    assert!(!state.group(&created.id).unwrap().allow_peer_mentions);
    assert_eq!(
        format_reply_mode_label(state.group(&created.id).unwrap().reply_mode),
        "Mentions only"
    );

    // Delete removes group and clears the drawer/selection cleanly.
    state.request_delete(&created.id);
    reopened.delete_group(&created.id, true).unwrap();
    state.remove_group(&created.id);
    assert!(state.groups.is_empty());
    assert!(state.selected_group_id.is_none());
    assert!(state.delete_confirm_id.is_none());
    assert!(state.group_states.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}
