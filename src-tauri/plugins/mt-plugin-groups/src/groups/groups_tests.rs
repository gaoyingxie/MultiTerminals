use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use mt_plugin_bots::types::BotStatus;

use super::*;

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_data_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "mt-bot-groups-test-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn status(bot_id: &str, name: &str, st: BotStatus) -> GroupMemberStatus {
    GroupMemberStatus {
        bot_id: bot_id.to_string(),
        name: name.to_string(),
        status: st,
    }
}

fn sample_statuses() -> Vec<GroupMemberStatus> {
    vec![
        status("bot_a", "Alpha", BotStatus::Active),
        status("bot_b", "Code Reviewer", BotStatus::Active),
        status("bot_c", "QA-Bot", BotStatus::Paused),
    ]
}

fn create_sample_group(
    mgr: &mut GroupManager,
    mode: BotGroupReplyMode,
    default_bot: Option<&str>,
    allow_peer_mentions: bool,
) -> BotGroup {
    mgr.create_group(CreateBotGroupInput {
        name: "Core Team".into(),
        reply_mode: mode,
        default_bot_id: default_bot.map(str::to_string),
        member_bot_ids: vec!["bot_a".into(), "bot_b".into(), "bot_c".into()],
        allow_peer_mentions: Some(allow_peer_mentions),
        group_md: Some("# Core Team\nKeep answers concise.".into()),
    })
    .expect("create sample group")
}

#[test]
fn groups_json_roundtrip_and_extra_fields_preserved() {
    let dir = temp_data_dir("roundtrip-extra");
    let store = BotGroupStore::new(&dir);

    let raw = serde_json::json!({
        "version": 1,
        "futureTopFlag": "keep-me",
        "groups": [{
            "id": "grp_1",
            "name": "Engineering",
            "homePath": dir.join("bots/groups/grp_1").to_string_lossy(),
            "replyMode": "mentions",
            "defaultBotId": "bot_a",
            "members": [{
                "botId": "bot_a",
                "sessionId": "bgrp-grp_1-bot_a",
                "joinedAt": 1000,
                "lastSeenSequence": 7,
                "memberFutureBadge": "lead"
            }],
            "revision": 3,
            "lastSequence": 9,
            "stoppedThroughSequence": 2,
            "allowPeerMentions": true,
            "createdAt": 1000,
            "updatedAt": 2000,
            "groupFuturePin": true
        }]
    });
    fs::create_dir_all(store.bots_dir()).unwrap();
    fs::write(
        store.groups_index_path(),
        serde_json::to_string_pretty(&raw).unwrap(),
    )
    .unwrap();

    let loaded = store.load_groups();
    assert_eq!(loaded.version, 1);
    assert_eq!(loaded.groups.len(), 1);
    assert_eq!(loaded.preserved_raw.len(), 0);
    assert_eq!(
        loaded.extra.get("futureTopFlag").and_then(|v| v.as_str()),
        Some("keep-me")
    );
    let g = &loaded.groups[0];
    assert_eq!(g.reply_mode, BotGroupReplyMode::Mentions);
    assert_eq!(g.members[0].last_seen_sequence, 7);
    assert_eq!(
        g.extra.get("groupFuturePin").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        g.members[0]
            .extra
            .get("memberFutureBadge")
            .and_then(|v| v.as_str()),
        Some("lead")
    );

    // Save back and verify unknown fields survive verbatim.
    store.save_groups(&loaded).unwrap();
    let disk: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(store.groups_index_path()).unwrap()).unwrap();
    assert_eq!(disk["futureTopFlag"], "keep-me");
    assert_eq!(disk["groups"][0]["groupFuturePin"], true);
    assert_eq!(disk["groups"][0]["members"][0]["memberFutureBadge"], "lead");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn groups_json_per_record_resilient_decoding_preserves_unknown_entries() {
    let dir = temp_data_dir("resilient-groups");
    let store = BotGroupStore::new(&dir);
    fs::create_dir_all(store.bots_dir()).unwrap();

    let raw = serde_json::json!({
        "version": 2,
        "groups": [
            {
                "id": "grp_ok",
                "name": "Valid Room",
                "homePath": dir.join("bots/groups/grp_ok").to_string_lossy(),
                "replyMode": "all",
                "members": [],
                "revision": 1,
                "lastSequence": 0,
                "stoppedThroughSequence": 0,
                "allowPeerMentions": false,
                "createdAt": 100,
                "updatedAt": 100
            },
            {
                "id": "grp_future",
                "name": "Future Mode Room",
                "homePath": dir.join("bots/groups/grp_future").to_string_lossy(),
                "replyMode": "round_robin_v2",
                "members": [],
                "revision": 1,
                "lastSequence": 0,
                "stoppedThroughSequence": 0,
                "createdAt": 200,
                "updatedAt": 200
            },
            {
                "id": "grp_broken_missing_required"
            }
        ]
    });
    fs::write(
        store.groups_index_path(),
        serde_json::to_string_pretty(&raw).unwrap(),
    )
    .unwrap();

    let loaded = store.load_groups();
    assert_eq!(loaded.version, 2);
    assert_eq!(loaded.groups.len(), 1);
    assert_eq!(loaded.groups[0].id, "grp_ok");
    assert_eq!(loaded.preserved_raw.len(), 2);

    // Saving through GroupManager must keep both unrecognized entries intact.
    let mut mgr = GroupManager::from_store(store.clone());
    let _new_group = mgr
        .create_group(CreateBotGroupInput {
            name: "Second Room".into(),
            reply_mode: BotGroupReplyMode::Bot,
            ..Default::default()
        })
        .unwrap();

    let disk: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(store.groups_index_path()).unwrap()).unwrap();
    assert_eq!(disk["version"], 2);
    assert_eq!(disk["groups"].as_array().unwrap().len(), 4);
    assert!(disk["groups"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["id"] == "grp_future" && v["replyMode"] == "round_robin_v2"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn groups_json_corrupt_file_quarantined_and_falls_back_empty() {
    let dir = temp_data_dir("corrupt-groups");
    let store = BotGroupStore::new(&dir);
    fs::create_dir_all(store.bots_dir()).unwrap();
    fs::write(store.groups_index_path(), "{ not valid json").unwrap();

    let loaded = store.load_groups();
    assert_eq!(loaded.version, BOT_GROUPS_STORE_VERSION);
    assert!(loaded.groups.is_empty());
    assert!(!store.groups_index_path().exists());

    let quarantined = fs::read_dir(store.bots_dir())
        .unwrap()
        .filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().starts_with("groups.json.bad-"));
    assert!(quarantined, "corrupt groups.json must be set aside");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn messages_jsonl_append_and_reverse_pagination_default_40() {
    let dir = temp_data_dir("jsonl-paging");
    let store = BotGroupStore::new(&dir);
    let group_home = store.ensure_group_dir("grp_page", "Paging", None).unwrap();

    for seq in 1..=95u64 {
        let msg = BotGroupMessage {
            id: format!("m-{seq}"),
            client_message_id: None,
            sequence: seq,
            author: BotGroupMessageAuthor::Owner,
            bot_id: None,
            bot_name: None,
            text: format!("Message #{seq}"),
            hop_count: 0,
            created_at: 1000 + seq,
            extra: serde_json::Map::new(),
        };
        store.append_message(&group_home, &msg).unwrap();
    }

    // Page 1: newest 40 (95 down to 56).
    let p1 = store.read_messages_page("grp_page", None, None).unwrap();
    assert_eq!(p1.total, 95);
    assert_eq!(p1.messages.len(), DEFAULT_GROUP_MESSAGE_PAGE_SIZE);
    assert_eq!(p1.messages.first().unwrap().sequence, 95);
    assert_eq!(p1.messages.last().unwrap().sequence, 56);
    assert!(p1.has_more);
    assert_eq!(p1.next_before_sequence, Some(56));
    assert_eq!(p1.skipped_corrupt_lines, 0);

    // Page 2: next 40 (55 down to 16).
    let p2 = store
        .read_messages_page("grp_page", p1.next_before_sequence, None)
        .unwrap();
    assert_eq!(p2.messages.len(), 40);
    assert_eq!(p2.messages.first().unwrap().sequence, 55);
    assert_eq!(p2.messages.last().unwrap().sequence, 16);
    assert!(p2.has_more);
    assert_eq!(p2.next_before_sequence, Some(16));

    // Page 3: remaining 15 (15 down to 1).
    let p3 = store
        .read_messages_page("grp_page", p2.next_before_sequence, None)
        .unwrap();
    assert_eq!(p3.messages.len(), 15);
    assert_eq!(p3.messages.first().unwrap().sequence, 15);
    assert_eq!(p3.messages.last().unwrap().sequence, 1);
    assert!(!p3.has_more);
    assert_eq!(p3.next_before_sequence, None);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn messages_jsonl_skips_corrupt_json_and_invalid_utf8_lines() {
    let dir = temp_data_dir("jsonl-corrupt");
    let store = BotGroupStore::new(&dir);
    let group_home = store
        .ensure_group_dir("grp_corrupt", "Corrupt Tolerant", None)
        .unwrap();

    let m1 = BotGroupMessage {
        id: "m-1".into(),
        client_message_id: None,
        sequence: 1,
        author: BotGroupMessageAuthor::Owner,
        bot_id: None,
        bot_name: None,
        text: "First valid".into(),
        hop_count: 0,
        created_at: 1001,
        extra: serde_json::Map::new(),
    };
    let m2 = BotGroupMessage {
        id: "m-2".into(),
        client_message_id: None,
        sequence: 2,
        author: BotGroupMessageAuthor::Bot,
        bot_id: Some("bot_a".into()),
        bot_name: Some("Alpha".into()),
        text: "Second valid".into(),
        hop_count: 0,
        created_at: 1002,
        extra: serde_json::Map::new(),
    };

    store.append_message(&group_home, &m1).unwrap();
    {
        let mut f = OpenOptions::new()
            .append(true)
            .open(group_home.join(MESSAGES_FILE_NAME))
            .unwrap();
        writeln!(f, "{{\"truncated\": true").unwrap();
        writeln!(f).unwrap(); // blank line should be ignored, not corrupt
        f.write_all(&[0xff, 0xfe, b'{', b'}', b'\n']).unwrap();
    }
    store.append_message(&group_home, &m2).unwrap();

    let page = store
        .read_messages_page("grp_corrupt", None, Some(10))
        .unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(page.skipped_corrupt_lines, 2);
    assert_eq!(page.messages.len(), 2);
    assert_eq!(page.messages[0].sequence, 2);
    assert_eq!(page.messages[1].sequence, 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn crud_create_update_delete_group_and_scaffold_files() {
    let dir = temp_data_dir("crud");
    let mut mgr = GroupManager::open(&dir);

    let created = mgr
        .create_group(CreateBotGroupInput {
            name: "Platform Guild".into(),
            reply_mode: BotGroupReplyMode::Bot,
            default_bot_id: Some("bot_a".into()),
            member_bot_ids: vec!["bot_a".into(), "bot_b".into(), "bot_a".into()],
            allow_peer_mentions: None,
            group_md: None,
        })
        .unwrap();

    assert_eq!(created.revision, 1);
    assert_eq!(created.last_sequence, 0);
    assert_eq!(created.stopped_through_sequence, 0);
    assert!(!created.allow_peer_mentions);
    assert_eq!(created.members.len(), 2);
    assert_eq!(
        created.members[0].session_id,
        format!("bgrp-{}-bot_a", created.id)
    );
    assert!(Path::new(&created.home_path).join("GROUP.md").is_file());
    assert!(Path::new(&created.home_path).join("artifacts").is_dir());

    let updated = mgr
        .update_group(
            &created.id,
            UpdateBotGroupInput {
                name: Some("Platform Guild v2".into()),
                reply_mode: Some(BotGroupReplyMode::Mentions),
                default_bot_id: Some(None),
                allow_peer_mentions: Some(true),
                group_md: Some("# Updated Rules".into()),
            },
        )
        .unwrap();
    assert_eq!(updated.name, "Platform Guild v2");
    assert_eq!(updated.reply_mode, BotGroupReplyMode::Mentions);
    assert_eq!(updated.default_bot_id, None);
    assert!(updated.allow_peer_mentions);
    assert_eq!(updated.revision, 2);
    assert_eq!(
        mgr.store().read_group_md(&created.id).unwrap(),
        "# Updated Rules"
    );

    let home = PathBuf::from(&updated.home_path);
    mgr.delete_group(&created.id, true).unwrap();
    assert!(mgr.get_group(&created.id).is_none());
    assert!(!home.exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn delete_group_rejects_path_outside_groups_root() {
    let dir = temp_data_dir("delete-safety");
    let outside = dir.join("important-user-data");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "do not delete").unwrap();

    let mut mgr = GroupManager::open(&dir);
    let group = create_sample_group(&mut mgr, BotGroupReplyMode::All, None, false);

    // Tamper home_path to point outside `bots/groups/`.
    mgr.groups[0].home_path = outside.to_string_lossy().into_owned();
    let err = mgr.delete_group(&group.id, true).unwrap_err();
    assert!(matches!(err, GroupError::PathViolation(_)));
    assert!(outside.join("keep.txt").is_file());
    // Group entry remains untouched because validation runs before mutation.
    assert!(mgr.get_group(&group.id).is_some());

    // Traversal path inside home_path must also be rejected.
    mgr.groups[0].home_path = mgr
        .store()
        .groups_root_dir()
        .join("..")
        .join("important-user-data")
        .to_string_lossy()
        .into_owned();
    let err2 = mgr.delete_group(&group.id, true).unwrap_err();
    assert!(matches!(err2, GroupError::PathViolation(_)));
    assert!(outside.join("keep.txt").is_file());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn validate_group_id_rejects_traversal_and_windows_reserved_names() {
    for bad in [
        "",
        "../escape",
        "a/b",
        r"a\b",
        "CON",
        "nul",
        "LPT1",
        ".hidden",
        "trailing.",
        "has space",
        "C:drive",
    ] {
        assert!(
            validate_group_id(bad).is_err(),
            "expected '{bad}' to be rejected"
        );
    }
    assert!(validate_group_id("grp_abc123-xyz").is_ok());
}

#[test]
fn add_and_remove_member_bumps_revision_and_stops_removed_member_turns() {
    let dir = temp_data_dir("members-rev");
    let mut mgr = GroupManager::open(&dir);
    let group = create_sample_group(&mut mgr, BotGroupReplyMode::All, Some("bot_a"), false);
    assert_eq!(group.revision, 1);

    // Duplicate member rejected.
    let dup_err = mgr.add_member(&group.id, "bot_a").unwrap_err();
    assert!(matches!(dup_err, GroupError::AlreadyMember { .. }));

    // Add new member bumps revision to 2.
    let added = mgr.add_member(&group.id, "bot_d").unwrap();
    assert_eq!(added.revision, 2);
    assert_eq!(added.members.len(), 4);
    assert_eq!(
        added.members.last().unwrap().session_id,
        format!("bgrp-{}-bot_d", group.id)
    );

    // Reserve turns and put bot_a into Running state.
    let res = mgr
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: group.id.clone(),
                expected_revision: 2,
                client_message_id: None,
                text: "Kickoff".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    let turn_a = res
        .turns
        .iter()
        .find(|t| t.bot_id == "bot_a")
        .unwrap()
        .operation_id
        .clone();
    mgr.mark_turn_running(&turn_a).unwrap();

    // Removing bot_a bumps revision to 3, clears default_bot_id, and aborts its running session.
    let (after_remove, to_abort) = mgr.remove_member(&group.id, "bot_a").unwrap();
    assert_eq!(after_remove.revision, 3);
    assert_eq!(after_remove.default_bot_id, None);
    assert_eq!(to_abort, vec![format!("bgrp-{}-bot_a", group.id)]);
    assert_eq!(
        mgr.get_turn(&turn_a).unwrap().state,
        BotGroupTurnState::Stopped
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn parse_mentions_case_insensitive_spaces_hyphens_dedup_order() {
    let members = [
        ("b1", "Alpha"),
        ("b2", "Code Reviewer"),
        ("b3", "QA-Bot"),
    ];
    let text = "Hey @QA-Bot and @code reviewer, also please check with @ALPHA and @qa-bot! \
                Ignore email test@alpha.com and quoted @\"CODE REVIEWER\". 请@alpha看看";
    let got = parse_mentions(text, &members);
    assert_eq!(got, vec!["b3", "b2", "b1"]);
}

#[test]
fn parse_mentions_longest_match_and_boundary_safety() {
    let members = [
        ("b_short", "Code"),
        ("b_long", "Code Reviewer"),
        ("b_bot", "Bot"),
    ];
    assert_eq!(
        parse_mentions("Ask @Code Reviewer to audit @Botanist and @Bot-v2", &members),
        vec!["b_long"]
    );
    assert_eq!(
        parse_mentions("Ping @Code, then @Bot!", &members),
        vec!["b_short", "b_bot"]
    );
    assert_eq!(
        parse_mentions("Contact admin@bot.example or dev_1@code", &members),
        Vec::<String>::new()
    );
}

#[test]
fn reserve_turns_mode_all_skips_paused_members() {
    let dir = temp_data_dir("mode-all");
    let mut mgr = GroupManager::open(&dir);
    let group = create_sample_group(&mut mgr, BotGroupReplyMode::All, None, false);

    let res = mgr
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: group.id.clone(),
                expected_revision: group.revision,
                client_message_id: Some("cm-1".into()),
                text: "Status update?".into(),
            },
            &sample_statuses(),
        )
        .unwrap();

    assert!(!res.deduplicated);
    assert_eq!(res.message.sequence, 1);
    assert_eq!(res.turns.len(), 2);
    assert_eq!(res.turns[0].bot_id, "bot_a");
    assert_eq!(res.turns[1].bot_id, "bot_b");
    assert!(res
        .turns
        .iter()
        .all(|t| t.state == BotGroupTurnState::Queued && t.revision == group.revision));
    assert_eq!(mgr.get_group(&group.id).unwrap().last_sequence, 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reserve_turns_mode_bot_routes_default_or_last_responder_and_skips_paused() {
    let dir = temp_data_dir("mode-bot");
    let mut mgr = GroupManager::open(&dir);

    // 1. Explicit active default_bot_id -> routes only to bot_b.
    let g1 = create_sample_group(&mut mgr, BotGroupReplyMode::Bot, Some("bot_b"), false);
    let r1 = mgr
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: g1.id.clone(),
                expected_revision: g1.revision,
                client_message_id: None,
                text: "Hello lead".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    assert_eq!(r1.turns.len(), 1);
    assert_eq!(r1.turns[0].bot_id, "bot_b");

    // 2. Explicit default_bot_id is Paused (bot_c) -> skipped, 0 turns.
    let g2 = create_sample_group(&mut mgr, BotGroupReplyMode::Bot, Some("bot_c"), false);
    let r2 = mgr
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: g2.id.clone(),
                expected_revision: g2.revision,
                client_message_id: None,
                text: "Hello paused lead".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    assert!(r2.turns.is_empty());

    // 3. No default_bot_id -> first active member initially, then follows last responder.
    let g3 = create_sample_group(&mut mgr, BotGroupReplyMode::Bot, None, false);
    let r3a = mgr
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: g3.id.clone(),
                expected_revision: g3.revision,
                client_message_id: None,
                text: "First message".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    assert_eq!(r3a.turns.len(), 1);
    assert_eq!(r3a.turns[0].bot_id, "bot_a");

    // Simulate bot_b having been the last responder -> next Bot-mode turn routes to bot_b.
    mgr.last_responder_by_group
        .insert(g3.id.clone(), "bot_b".into());
    let r3b = mgr
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: g3.id.clone(),
                expected_revision: g3.revision,
                client_message_id: None,
                text: "Follow-up".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    assert_eq!(r3b.turns.len(), 1);
    assert_eq!(r3b.turns[0].bot_id, "bot_b");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reserve_turns_mode_mentions_routes_only_active_mentioned_in_order() {
    let dir = temp_data_dir("mode-mentions");
    let mut mgr = GroupManager::open(&dir);
    let group = create_sample_group(&mut mgr, BotGroupReplyMode::Mentions, None, false);

    let res = mgr
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: group.id.clone(),
                expected_revision: group.revision,
                client_message_id: None,
                text: "Ask @QA-Bot, @Code Reviewer, and @Alpha (not @Ghost)".into(),
            },
            &sample_statuses(),
        )
        .unwrap();

    // QA-Bot is paused so skipped; Code Reviewer comes before Alpha in message order.
    let routed: Vec<&str> = res.turns.iter().map(|t| t.bot_id.as_str()).collect();
    assert_eq!(routed, vec!["bot_b", "bot_a"]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reserve_turns_client_message_id_idempotency_in_memory_and_after_reload() {
    let dir = temp_data_dir("idempotency");
    let mut mgr = GroupManager::open(&dir);
    let group = create_sample_group(&mut mgr, BotGroupReplyMode::All, None, false);

    let first = mgr
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: group.id.clone(),
                expected_revision: group.revision,
                client_message_id: Some("req-abc-123".into()),
                text: "Deploy checklist".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    assert!(!first.deduplicated);
    assert_eq!(first.message.sequence, 1);

    // Retry in-memory returns exact same message & turns without incrementing sequence.
    let retry_mem = mgr
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: group.id.clone(),
                expected_revision: group.revision,
                client_message_id: Some("req-abc-123".into()),
                text: "Deploy checklist".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    assert!(retry_mem.deduplicated);
    assert_eq!(retry_mem.message.id, first.message.id);
    assert_eq!(retry_mem.message.sequence, 1);
    assert_eq!(retry_mem.turns, first.turns);
    assert_eq!(mgr.get_group(&group.id).unwrap().last_sequence, 1);

    // Reload fresh GroupManager from disk and retry same client_message_id -> still deduplicated.
    let mut reloaded = GroupManager::open(&dir);
    let retry_disk = reloaded
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: group.id.clone(),
                expected_revision: group.revision,
                client_message_id: Some("req-abc-123".into()),
                text: "Deploy checklist".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    assert!(retry_disk.deduplicated);
    assert_eq!(retry_disk.message.id, first.message.id);
    assert_eq!(retry_disk.message.sequence, 1);

    let page = reloaded
        .store()
        .read_messages_page(&group.id, None, Some(10))
        .unwrap();
    assert_eq!(page.total, 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reserve_turns_expected_revision_mismatch_returns_revision_conflict() {
    let dir = temp_data_dir("rev-conflict");
    let mut mgr = GroupManager::open(&dir);
    let group = create_sample_group(&mut mgr, BotGroupReplyMode::All, None, false);

    let err = mgr
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: group.id.clone(),
                expected_revision: group.revision + 5,
                client_message_id: Some("cm-conflict".into()),
                text: "Should fail".into(),
            },
            &sample_statuses(),
        )
        .unwrap_err();
    assert_eq!(
        err,
        GroupError::RevisionConflict {
            group_id: group.id.clone(),
            expected: group.revision + 5,
            actual: group.revision,
        }
    );
    assert_eq!(mgr.get_group(&group.id).unwrap().last_sequence, 0);
    let page = mgr
        .store()
        .read_messages_page(&group.id, None, Some(10))
        .unwrap();
    assert_eq!(page.total, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stop_group_all_bumps_revision_sets_stopped_through_and_aborts_running() {
    let dir = temp_data_dir("stop-all");
    let mut mgr = GroupManager::open(&dir);
    let group = create_sample_group(&mut mgr, BotGroupReplyMode::All, None, false);

    let res = mgr
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: group.id.clone(),
                expected_revision: group.revision,
                client_message_id: None,
                text: "Run audit".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    let op_a = res.turns[0].operation_id.clone();
    let op_b = res.turns[1].operation_id.clone();

    // Transition bot_a to Running; leave bot_b Queued.
    mgr.mark_turn_running(&op_a).unwrap();

    let stop = mgr.stop_group(&group.id, None).unwrap();
    assert_eq!(stop.new_revision, 2);
    assert_eq!(stop.stopped_through_sequence, 1);
    assert_eq!(stop.stopped_running_count, 1);
    assert_eq!(stop.stopped_queued_count, 1);
    assert_eq!(
        stop.running_session_ids_to_abort,
        vec![format!("bgrp-{}-bot_a", group.id)]
    );
    assert_eq!(mgr.get_turn(&op_a).unwrap().state, BotGroupTurnState::Stopped);
    assert_eq!(mgr.get_turn(&op_b).unwrap().state, BotGroupTurnState::Stopped);

    // Even a stale snapshot of the old Queued turn is blocked by `can_dispatch_turn`.
    let updated_group = mgr.get_group(&group.id).unwrap();
    assert!(!can_dispatch_turn(updated_group, &res.turns[1]));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stop_group_single_bot_targets_only_specified_member_and_keeps_stopped_through() {
    let dir = temp_data_dir("stop-single");
    let mut mgr = GroupManager::open(&dir);
    let group = create_sample_group(&mut mgr, BotGroupReplyMode::All, None, false);

    let res = mgr
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: group.id.clone(),
                expected_revision: group.revision,
                client_message_id: None,
                text: "Parallel work".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    let op_a = res.turns[0].operation_id.clone();
    let op_b = res.turns[1].operation_id.clone();
    mgr.mark_turn_running(&op_a).unwrap();
    mgr.mark_turn_running(&op_b).unwrap();

    let stop = mgr.stop_group(&group.id, Some("bot_a")).unwrap();
    assert_eq!(stop.new_revision, 2);
    assert_eq!(stop.stopped_through_sequence, 0);
    assert_eq!(stop.stopped_running_count, 1);
    assert_eq!(stop.stopped_queued_count, 0);
    assert_eq!(
        stop.running_session_ids_to_abort,
        vec![format!("bgrp-{}-bot_a", group.id)]
    );
    assert_eq!(mgr.get_turn(&op_a).unwrap().state, BotGroupTurnState::Stopped);
    assert_eq!(mgr.get_turn(&op_b).unwrap().state, BotGroupTurnState::Running);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn can_dispatch_turn_blocks_stale_revision_stopped_sequence_and_non_queued() {
    let base_group = BotGroup {
        id: "grp_x".into(),
        name: "Room".into(),
        home_path: "/tmp/grp_x".into(),
        reply_mode: BotGroupReplyMode::All,
        default_bot_id: None,
        members: vec![],
        revision: 4,
        last_sequence: 10,
        stopped_through_sequence: 7,
        allow_peer_mentions: false,
        created_at: 1,
        updated_at: 2,
        extra: serde_json::Map::new(),
    };
    let valid_turn = BotGroupTurn {
        operation_id: "op_1".into(),
        group_id: "grp_x".into(),
        bot_id: "bot_a".into(),
        session_id: "bgrp-grp_x-bot_a".into(),
        sequence: 8,
        revision: 4,
        hop_count: 0,
        state: BotGroupTurnState::Queued,
        created_at: 1,
        updated_at: 1,
    };
    assert!(can_dispatch_turn(&base_group, &valid_turn));

    // Sequence at or below stopped_through_sequence -> blocked.
    let mut stale_seq = valid_turn.clone();
    stale_seq.sequence = 7;
    assert!(!can_dispatch_turn(&base_group, &stale_seq));

    // Mismatched revision -> blocked.
    let mut stale_rev = valid_turn.clone();
    stale_rev.revision = 3;
    assert!(!can_dispatch_turn(&base_group, &stale_rev));

    // Non-Queued state -> blocked.
    for state in [
        BotGroupTurnState::Running,
        BotGroupTurnState::Completed,
        BotGroupTurnState::Stopped,
        BotGroupTurnState::Failed,
    ] {
        let mut non_queued = valid_turn.clone();
        non_queued.state = state;
        assert!(!can_dispatch_turn(&base_group, &non_queued));
    }

    // Wrong group_id -> blocked.
    let mut other_group = valid_turn.clone();
    other_group.group_id = "grp_other".into();
    assert!(!can_dispatch_turn(&base_group, &other_group));
}

#[test]
fn delta_context_includes_group_md_and_only_unseen_messages() {
    let dir = temp_data_dir("delta-basic");
    let store = BotGroupStore::new(&dir);
    let group_home = store
        .ensure_group_dir("grp_delta", "Delta Room", Some("# Rules\nAlways cite PRs."))
        .unwrap();

    for seq in 1..=6u64 {
        let msg = BotGroupMessage {
            id: format!("m-{seq}"),
            client_message_id: None,
            sequence: seq,
            author: if seq % 2 == 1 {
                BotGroupMessageAuthor::Owner
            } else {
                BotGroupMessageAuthor::Bot
            },
            bot_id: if seq % 2 == 0 {
                Some("bot_b".into())
            } else {
                None
            },
            bot_name: if seq % 2 == 0 {
                Some("Code Reviewer".into())
            } else {
                None
            },
            text: format!("Body {seq}"),
            hop_count: 0,
            created_at: 1000 + seq,
            extra: serde_json::Map::new(),
        };
        store.append_message(&group_home, &msg).unwrap();
    }

    let ctx = build_group_delta_context(
        &group_home,
        2,
        5,
        DEFAULT_DELTA_CONTEXT_BUDGET_BYTES,
    )
    .unwrap();
    assert_eq!(ctx.included_sequences, vec![3, 4, 5]);
    assert_eq!(ctx.dropped_messages, 0);
    assert!(!ctx.group_md_truncated);
    assert!(ctx.text.contains("Always cite PRs."));
    assert!(!ctx.text.contains("Body 1"));
    assert!(!ctx.text.contains("Body 2"));
    assert!(ctx.text.contains("Body 3"));
    assert!(ctx.text.contains("Body 5"));
    assert!(!ctx.text.contains("Body 6"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn delta_context_trims_oldest_to_newest_within_24kb_and_never_drops_trigger() {
    let dir = temp_data_dir("delta-24kb");
    let store = BotGroupStore::new(&dir);
    let group_home = store
        .ensure_group_dir("grp_trim", "Trim Room", Some("# Rules\nBe thorough."))
        .unwrap();

    // Write 40 messages of ~1.1 KB each (~44 KB total) so 24 KB budget must trim oldest.
    for seq in 1..=40u64 {
        let payload = format!("MSG-{seq:02}-{}", "x".repeat(1050));
        let msg = BotGroupMessage {
            id: format!("m-{seq}"),
            client_message_id: None,
            sequence: seq,
            author: BotGroupMessageAuthor::Owner,
            bot_id: None,
            bot_name: None,
            text: payload,
            hop_count: 0,
            created_at: 1000 + seq,
            extra: serde_json::Map::new(),
        };
        store.append_message(&group_home, &msg).unwrap();
    }

    let ctx = build_group_delta_context(
        &group_home,
        0,
        40,
        DEFAULT_DELTA_CONTEXT_BUDGET_BYTES,
    )
    .unwrap();

    assert!(
        ctx.total_bytes <= DEFAULT_DELTA_CONTEXT_BUDGET_BYTES,
        "context {} bytes exceeded 24 KiB budget",
        ctx.total_bytes
    );
    assert!(ctx.dropped_messages > 0);
    assert_eq!(ctx.included_sequences.last(), Some(&40));
    assert!(ctx.text.contains("MSG-40-"));
    assert!(!ctx.text.contains("MSG-01-"));
    // Kept sequences must form a contiguous suffix ending at 40.
    let first_kept = *ctx.included_sequences.first().unwrap();
    let expected_seq: Vec<u64> = (first_kept..=40).collect();
    assert_eq!(ctx.included_sequences, expected_seq);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn delta_context_truncates_oversized_group_md_and_handles_utf8_boundaries() {
    let dir = temp_data_dir("delta-utf8-md");
    let store = BotGroupStore::new(&dir);
    // 15 KB of 3-byte Chinese characters in GROUP.md.
    let huge_md = format!("# 群规\n{}", "规则条款测试。".repeat(800));
    assert!(huge_md.len() > MAX_GROUP_MD_BYTES);
    let group_home = store
        .ensure_group_dir("grp_utf8", "UTF8 Room", Some(&huge_md))
        .unwrap();

    let msg = BotGroupMessage {
        id: "m-1".into(),
        client_message_id: None,
        sequence: 1,
        author: BotGroupMessageAuthor::Owner,
        bot_id: None,
        bot_name: None,
        text: "Latest trigger message".into(),
        hop_count: 0,
        created_at: 1001,
        extra: serde_json::Map::new(),
    };
    store.append_message(&group_home, &msg).unwrap();

    let ctx = build_group_delta_context(
        &group_home,
        0,
        1,
        DEFAULT_DELTA_CONTEXT_BUDGET_BYTES,
    )
    .unwrap();
    assert!(ctx.group_md_truncated);
    assert!(ctx.text.contains("[GROUP.md truncated]"));
    assert!(ctx.text.contains("Latest trigger message"));
    assert!(ctx.total_bytes <= DEFAULT_DELTA_CONTEXT_BUDGET_BYTES);
    assert_eq!(ctx.included_sequences, vec![1]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn delta_context_preserves_trigger_even_when_trigger_alone_exceeds_budget() {
    let dir = temp_data_dir("delta-huge-trigger");
    let store = BotGroupStore::new(&dir);
    let group_home = store
        .ensure_group_dir("grp_giant", "Giant Trigger", Some("# Rules\nShort."))
        .unwrap();

    let older = BotGroupMessage {
        id: "m-1".into(),
        client_message_id: None,
        sequence: 1,
        author: BotGroupMessageAuthor::Owner,
        bot_id: None,
        bot_name: None,
        text: "Earlier message".into(),
        hop_count: 0,
        created_at: 1001,
        extra: serde_json::Map::new(),
    };
    let huge_trigger = BotGroupMessage {
        id: "m-2".into(),
        client_message_id: None,
        sequence: 2,
        author: BotGroupMessageAuthor::Owner,
        bot_id: None,
        bot_name: None,
        text: format!("TRIGGER-START-{}-TRIGGER-END", "z".repeat(28 * 1024)),
        hop_count: 0,
        created_at: 1002,
        extra: serde_json::Map::new(),
    };
    store.append_message(&group_home, &older).unwrap();
    store.append_message(&group_home, &huge_trigger).unwrap();

    let ctx = build_group_delta_context(
        &group_home,
        0,
        2,
        DEFAULT_DELTA_CONTEXT_BUDGET_BYTES,
    )
    .unwrap();
    assert_eq!(ctx.included_sequences, vec![2]);
    assert_eq!(ctx.dropped_messages, 1);
    assert!(ctx.text.contains("TRIGGER-START-"));
    assert!(ctx.text.contains("-TRIGGER-END"));
    assert!(!ctx.text.contains("Earlier message"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn peer_mention_relay_blocked_when_disabled() {
    let dir = temp_data_dir("relay-disabled");
    let mut mgr = GroupManager::open(&dir);
    let group = create_sample_group(&mut mgr, BotGroupReplyMode::All, None, false);
    assert!(!group.allow_peer_mentions);

    let relay = mgr
        .reserve_peer_mention_relay(
            PeerMentionRelayInput {
                group_id: group.id.clone(),
                source_bot_id: "bot_a".into(),
                source_sequence: 1,
                source_revision: group.revision,
                current_hop: 0,
                reply_text: "Passing to @Code Reviewer".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    assert!(relay.turns.is_empty());
    assert_eq!(relay.skipped_reason, Some(PeerRelaySkipReason::Disabled));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn peer_mention_relay_forbids_self_mention_and_skips_paused() {
    let dir = temp_data_dir("relay-self-paused");
    let mut mgr = GroupManager::open(&dir);
    let group = create_sample_group(&mut mgr, BotGroupReplyMode::Mentions, None, true);

    // Mentioning only self and a paused peer produces zero relay turns.
    let relay = mgr
        .reserve_peer_mention_relay(
            PeerMentionRelayInput {
                group_id: group.id.clone(),
                source_bot_id: "bot_a".into(),
                source_sequence: 2,
                source_revision: group.revision,
                current_hop: 0,
                reply_text: "Loop back to @Alpha and @QA-Bot".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    assert!(relay.turns.is_empty());
    assert_eq!(
        relay.skipped_reason,
        Some(PeerRelaySkipReason::NoEligibleMentions)
    );

    // Mentioning self + active peer schedules ONLY the active peer.
    let relay2 = mgr
        .reserve_peer_mention_relay(
            PeerMentionRelayInput {
                group_id: group.id.clone(),
                source_bot_id: "bot_a".into(),
                source_sequence: 2,
                source_revision: group.revision,
                current_hop: 0,
                reply_text: "@Alpha asks @Code Reviewer to verify".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    assert_eq!(relay2.skipped_reason, None);
    assert_eq!(relay2.turns.len(), 1);
    assert_eq!(relay2.turns[0].bot_id, "bot_b");
    assert_eq!(relay2.turns[0].hop_count, 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn peer_mention_relay_enforces_hard_hop_limit_0_to_1_to_2_then_blocks() {
    let dir = temp_data_dir("relay-hops");
    let mut mgr = GroupManager::open(&dir);
    let group = create_sample_group(&mut mgr, BotGroupReplyMode::Mentions, None, true);
    let all_active = vec![
        status("bot_a", "Alpha", BotStatus::Active),
        status("bot_b", "Code Reviewer", BotStatus::Active),
        status("bot_c", "QA-Bot", BotStatus::Active),
    ];

    assert_eq!(MAX_PEER_MENTION_HOPS, 2);

    // Hop 0 -> 1 (Alpha mentions Code Reviewer).
    let hop1 = mgr
        .reserve_peer_mention_relay(
            PeerMentionRelayInput {
                group_id: group.id.clone(),
                source_bot_id: "bot_a".into(),
                source_sequence: 2,
                source_revision: group.revision,
                current_hop: 0,
                reply_text: "Handing off to @Code Reviewer".into(),
            },
            &all_active,
        )
        .unwrap();
    assert_eq!(hop1.skipped_reason, None);
    assert_eq!(hop1.turns.len(), 1);
    assert_eq!(hop1.turns[0].bot_id, "bot_b");
    assert_eq!(hop1.turns[0].hop_count, 1);

    // Hop 1 -> 2 (Code Reviewer mentions QA-Bot).
    let hop2 = mgr
        .reserve_peer_mention_relay(
            PeerMentionRelayInput {
                group_id: group.id.clone(),
                source_bot_id: "bot_b".into(),
                source_sequence: 3,
                source_revision: group.revision,
                current_hop: hop1.turns[0].hop_count,
                reply_text: "Looks good, @QA-Bot please run smoke tests".into(),
            },
            &all_active,
        )
        .unwrap();
    assert_eq!(hop2.skipped_reason, None);
    assert_eq!(hop2.turns.len(), 1);
    assert_eq!(hop2.turns[0].bot_id, "bot_c");
    assert_eq!(hop2.turns[0].hop_count, 2);

    // Hop 2 -> BLOCKED (QA-Bot mentions Alpha, hits hard ceiling MAX_PEER_MENTION_HOPS = 2).
    let hop3 = mgr
        .reserve_peer_mention_relay(
            PeerMentionRelayInput {
                group_id: group.id.clone(),
                source_bot_id: "bot_c".into(),
                source_sequence: 4,
                source_revision: group.revision,
                current_hop: hop2.turns[0].hop_count,
                reply_text: "Back to @Alpha".into(),
            },
            &all_active,
        )
        .unwrap();
    assert!(hop3.turns.is_empty());
    assert_eq!(
        hop3.skipped_reason,
        Some(PeerRelaySkipReason::MaxHopsReached)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn peer_mention_relay_blocked_after_stop_or_stale_revision() {
    let dir = temp_data_dir("relay-stop");
    let mut mgr = GroupManager::open(&dir);
    let group = create_sample_group(&mut mgr, BotGroupReplyMode::All, None, true);

    let res = mgr
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: group.id.clone(),
                expected_revision: group.revision,
                client_message_id: None,
                text: "Start".into(),
            },
            &sample_statuses(),
        )
        .unwrap();

    // Owner clicks Stop while bot_a was replying.
    mgr.stop_group(&group.id, None).unwrap();

    let relay = mgr
        .reserve_peer_mention_relay(
            PeerMentionRelayInput {
                group_id: group.id.clone(),
                source_bot_id: "bot_a".into(),
                source_sequence: res.message.sequence,
                source_revision: group.revision,
                current_hop: 0,
                reply_text: "Hey @Code Reviewer".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    assert!(relay.turns.is_empty());
    assert_eq!(
        relay.skipped_reason,
        Some(PeerRelaySkipReason::StoppedOrStaleRevision)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn complete_turn_advances_member_last_seen_and_ignores_stopped_turn() {
    let dir = temp_data_dir("complete-turn");
    let mut mgr = GroupManager::open(&dir);
    let group = create_sample_group(&mut mgr, BotGroupReplyMode::All, None, false);

    let res = mgr
        .reserve_group_turns(
            ReserveGroupTurnsInput {
                group_id: group.id.clone(),
                expected_revision: group.revision,
                client_message_id: None,
                text: "Review diff".into(),
            },
            &sample_statuses(),
        )
        .unwrap();
    let op_a = res.turns[0].operation_id.clone();
    let op_b = res.turns[1].operation_id.clone();

    mgr.mark_turn_running(&op_a).unwrap();
    let reply = mgr
        .complete_turn_with_reply(&op_a, Some("Alpha".into()), "LGTM".into())
        .unwrap();
    assert_eq!(reply.sequence, 2);
    assert_eq!(reply.author, BotGroupMessageAuthor::Bot);
    assert_eq!(
        mgr.get_turn(&op_a).unwrap().state,
        BotGroupTurnState::Completed
    );
    let member_a = mgr
        .get_group(&group.id)
        .unwrap()
        .members
        .iter()
        .find(|m| m.bot_id == "bot_a")
        .unwrap();
    assert_eq!(member_a.last_seen_sequence, 2);

    // Stop group -> op_b becomes Stopped -> completing it must be rejected.
    mgr.stop_group(&group.id, None).unwrap();
    let err = mgr
        .complete_turn_with_reply(&op_b, Some("Code Reviewer".into()), "Late reply".into())
        .unwrap_err();
    assert!(matches!(err, GroupError::InvalidInput(_)));
    let member_b = mgr
        .get_group(&group.id)
        .unwrap()
        .members
        .iter()
        .find(|m| m.bot_id == "bot_b")
        .unwrap();
    assert_eq!(member_b.last_seen_sequence, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn group_md_and_artifacts_crud_and_path_traversal_guard() {
    let dir = temp_data_dir("artifacts-crud");
    let mut mgr = GroupManager::open(&dir);
    let group = create_sample_group(&mut mgr, BotGroupReplyMode::All, None, false);

    // GROUP.md read & write
    assert!(mgr.read_group_md(&group.id).unwrap().contains("Core Team"));
    mgr.write_group_md(&group.id, "# Charter\nCoordinate cleanly.\n")
        .unwrap();
    assert_eq!(
        mgr.read_group_md(&group.id).unwrap(),
        "# Charter\nCoordinate cleanly.\n"
    );

    // Artifacts CRUD including nested directory and binary detection
    let written = mgr
        .write_artifact(&group.id, "specs/api.md", "## API\nv1\n")
        .unwrap();
    assert_eq!(written.name, "api.md");
    assert_eq!(written.rel_path, "specs/api.md");
    assert!(!written.is_dir);

    let root_entries = mgr.list_artifacts(&group.id, None).unwrap();
    assert_eq!(root_entries.len(), 1);
    assert!(root_entries[0].is_dir);
    assert_eq!(root_entries[0].name, "specs");

    let spec_entries = mgr.list_artifacts(&group.id, Some("specs")).unwrap();
    assert_eq!(spec_entries.len(), 1);
    assert_eq!(spec_entries[0].rel_path, "specs/api.md");

    let read_back = mgr.read_artifact(&group.id, "specs/api.md").unwrap();
    assert_eq!(read_back.content.as_deref(), Some("## API\nv1\n"));
    assert!(!read_back.binary);
    assert!(!read_back.truncated);

    // Binary file detection
    let bin_path = mgr
        .store()
        .group_artifacts_dir(&group.id)
        .unwrap()
        .join("blob.bin");
    fs::write(&bin_path, [0_u8, 1, 2, 3]).unwrap();
    let bin_read = mgr.read_artifact(&group.id, "blob.bin").unwrap();
    assert!(bin_read.binary);
    assert_eq!(bin_read.size, 4);

    // Strict path traversal / unsafe path rejection
    for bad in [
        "",
        ".",
        "..",
        "../GROUP.md",
        "specs/../../escape.md",
        "/etc/passwd",
        "\\unc\\share\\a.txt",
        "C:\\Windows\\win.ini",
        "nul.txt",
        "specs/CON",
        "bad.",
        "bad ",
        "bad:name.txt",
    ] {
        assert!(
            mgr.write_artifact(&group.id, bad, "x").is_err(),
            "expected write_artifact to reject {bad:?}"
        );
        assert!(
            mgr.read_artifact(&group.id, bad).is_err(),
            "expected read_artifact to reject {bad:?}"
        );
        assert!(
            mgr.delete_artifact(&group.id, bad).is_err(),
            "expected delete_artifact to reject {bad:?}"
        );
    }
    assert!(mgr.list_artifacts(&group.id, Some("..")).is_err());
    assert!(mgr.list_artifacts(&group.id, Some("/abs")).is_err());

    // Delete file and directory tree
    mgr.delete_artifact(&group.id, "specs/api.md").unwrap();
    assert!(mgr.read_artifact(&group.id, "specs/api.md").is_err());
    mgr.delete_artifact(&group.id, "specs").unwrap();
    assert_eq!(mgr.list_artifacts(&group.id, None).unwrap().len(), 1); // only blob.bin

    let _ = fs::remove_dir_all(&dir);
}
