use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Condvar;
use std::time::Instant;

use mt_plugin_bots::now_ms;
use mt_plugin_bots::scheduler::{AutomationExecRequest, AutomationExecResult, AutomationRunner};
use mt_plugin_bots::store::BotStore;
use mt_plugin_bots::types::{
    BotCreateInput, BotRegistryFile,
    BOTS_STORE_VERSION,
};

use super::groups::{
    group_member_session_id, BotGroupMember, BotGroupStore, BotGroupsFile,
    BOT_GROUPS_STORE_VERSION,
};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct NoopRunner;

impl AutomationRunner for NoopRunner {
    fn execute(&self, _req: AutomationExecRequest) -> Result<AutomationExecResult, String> {
        Ok(AutomationExecResult {
            reply_text: "NO_REPLY".to_string(),
            session_id: None,
            activity: Vec::new(),
            has_transcript: false,
        })
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "mt-groups-svc-{label}-{}-{}-{seq}",
        std::process::id(),
        now_ms()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn wait_until<F>(timeout: std::time::Duration, mut pred: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    pred()
}

#[test]
fn phase4_group_crud_snapshot_and_member_cleanup() {
    let dir = temp_dir("p4-group-crud");
    let bots_svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let svc = GroupsService::new_for_test(Arc::clone(&bots_svc));

    let alpha = bots_svc
        .create_bot(BotCreateInput {
            name: "Alpha".to_string(),
            ..Default::default()
        })
        .unwrap();
    let beta = bots_svc
        .create_bot(BotCreateInput {
            name: "Beta".to_string(),
            ..Default::default()
        })
        .unwrap();

    let created = svc
        .group_create(BotGroupCreateInput {
            name: "Release Squad".to_string(),
            reply_mode: Some(BotGroupReplyMode::Bot),
            default_bot_id: Some(alpha.id.clone()),
            member_bot_ids: vec![alpha.id.clone()],
            allow_peer_mentions: Some(false),
            group_md: Some("# Release Squad\nShip cleanly.".to_string()),
        })
        .unwrap();

    assert_eq!(created.name, "Release Squad");
    assert_eq!(created.members.len(), 1);
    assert_eq!(svc.group_list().len(), 1);
    assert_eq!(bots_svc.snapshot().groups.len(), 1);
    assert_eq!(
        bots_svc.snapshot().groups[0].get("id").and_then(|v| v.as_str()),
        Some(created.id.as_str())
    );

    let with_beta = svc.group_member_add(&created.id, &beta.id).unwrap();
    assert_eq!(with_beta.members.len(), 2);

    let updated = svc
        .group_update(
            &created.id,
            BotGroupUpdateInput {
                name: Some("Core Release".to_string()),
                reply_mode: Some(BotGroupReplyMode::All),
                default_bot_id: Some(Some(beta.id.clone())),
                allow_peer_mentions: Some(true),
                group_md: Some("# Core Release\nUpdated rules.".to_string()),
            },
        )
        .unwrap();
    assert_eq!(updated.name, "Core Release");
    assert_eq!(updated.reply_mode, BotGroupReplyMode::All);
    assert_eq!(updated.default_bot_id.as_deref(), Some(beta.id.as_str()));
    assert!(updated.allow_peer_mentions);

    // Reloading from disk preserves groups.json and group home directory.
    let reloaded_bots = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let reloaded = GroupsService::new_for_test(Arc::clone(&reloaded_bots));
    assert_eq!(reloaded_bots.snapshot().groups.len(), 1);
    assert_eq!(
        reloaded_bots.snapshot().groups[0]
            .get("name")
            .and_then(|v| v.as_str()),
        Some("Core Release")
    );

    // Deleting a bot automatically cleans up its group membership via BotsGroupExtension.
    reloaded_bots.delete_bot(&beta.id, true).unwrap();
    let after_bot_del = reloaded.group_list();
    assert_eq!(after_bot_del[0].members.len(), 1);
    assert_eq!(after_bot_del[0].members[0].bot_id, alpha.id);

    reloaded.group_member_remove(&created.id, &alpha.id).unwrap();
    assert!(reloaded.group_list()[0].members.is_empty());

    reloaded.group_delete(&created.id, true).unwrap();
    assert!(reloaded.group_list().is_empty());
    assert!(!Path::new(&created.home_path).exists());

    let _ = fs::remove_dir_all(&dir);
}

struct GroupRelayRunner {
    prompts: Arc<Mutex<Vec<(String, String)>>>,
}

impl AutomationRunner for GroupRelayRunner {
    fn execute(&self, req: AutomationExecRequest) -> Result<AutomationExecResult, String> {
        self.prompts
            .lock_or_recover()
            .push((req.bot.name.clone(), req.prompt.clone()));
        let reply = match req.bot.name.as_str() {
            // Deliberately includes @Alpha (self-mention) to prove self-mention is ignored.
            "Alpha" => "Alpha done. Checking @Alpha and handing off to @Beta.".to_string(),
            "Beta" => "Beta reviewed. Passing to @Gamma.".to_string(),
            // Gamma is at hop 2 (max); mentioning @Alpha here must NOT schedule hop 3.
            "Gamma" => "Gamma final sign-off, cc @Alpha.".to_string(),
            other => format!("{other} ack"),
        };
        Ok(AutomationExecResult {
            reply_text: reply,
            session_id: Some(req.run_session_id),
            activity: Vec::new(),
            has_transcript: false,
        })
    }
}

#[test]
fn phase4_group_send_async_reply_and_hop2_relay_cap() {
    let dir = temp_dir("p4-group-relay");
    let prompts = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let bots_svc = BotsService::new_for_test(
        dir.clone(),
        Arc::new(GroupRelayRunner {
            prompts: Arc::clone(&prompts),
        }),
    );
    let svc = GroupsService::new_for_test(Arc::clone(&bots_svc));

    let alpha = bots_svc
        .create_bot(BotCreateInput {
            name: "Alpha".to_string(),
            ..Default::default()
        })
        .unwrap();
    let beta = bots_svc
        .create_bot(BotCreateInput {
            name: "Beta".to_string(),
            ..Default::default()
        })
        .unwrap();
    let gamma = bots_svc
        .create_bot(BotCreateInput {
            name: "Gamma".to_string(),
            ..Default::default()
        })
        .unwrap();

    let group = svc
        .group_create(BotGroupCreateInput {
            name: "Triage Room".to_string(),
            reply_mode: Some(BotGroupReplyMode::Mentions),
            default_bot_id: None,
            member_bot_ids: vec![alpha.id.clone(), beta.id.clone(), gamma.id.clone()],
            allow_peer_mentions: Some(true),
            group_md: Some("# Triage Room\nCoordinate bugs.".to_string()),
        })
        .unwrap();

    let sent = svc
        .group_send(
            &group.id,
            "Please investigate @Alpha".to_string(),
            Some("cid-100".to_string()),
            Some(group.revision),
        )
        .unwrap();
    assert!(!sent.deduplicated);
    assert_eq!(sent.turns.len(), 1);
    assert_eq!(sent.turns[0].bot_id, alpha.id);

    // Idempotent retry with the same client_message_id deduplicates cleanly.
    let dup = svc
        .group_send(
            &group.id,
            "Please investigate @Alpha".to_string(),
            Some("cid-100".to_string()),
            Some(group.revision),
        )
        .unwrap();
    assert!(dup.deduplicated);
    assert_eq!(dup.message.sequence, sent.message.sequence);

    // Wait for hop 0 (Alpha) -> hop 1 (Beta) -> hop 2 (Gamma) to settle with no hop 3.
    let settled = wait_until(std::time::Duration::from_secs(5), || {
        let page = svc.group_messages_page(&group.id, None, Some(20)).unwrap();
        page.total >= 4 && page.active_turns.is_empty()
    });
    assert!(settled, "timed out waiting for hop-2 relay chain to settle");

    // Give a brief window to prove no hop-3 turn is spawned after Gamma's `@Alpha`.
    std::thread::sleep(std::time::Duration::from_millis(80));
    let page = svc.group_messages_page(&group.id, None, Some(20)).unwrap();
    assert_eq!(page.total, 4, "expected owner + Alpha + Beta + Gamma only");
    assert!(page.active_turns.is_empty());

    let mut msgs_asc = page.messages.clone();
    msgs_asc.sort_by_key(|m| m.sequence);
    assert_eq!(msgs_asc[0].author, BotGroupMessageAuthor::Owner);
    assert_eq!(msgs_asc[1].bot_id.as_deref(), Some(alpha.id.as_str()));
    assert_eq!(msgs_asc[1].hop_count, 0);
    assert_eq!(msgs_asc[2].bot_id.as_deref(), Some(beta.id.as_str()));
    assert_eq!(msgs_asc[2].hop_count, 1);
    assert_eq!(msgs_asc[3].bot_id.as_deref(), Some(gamma.id.as_str()));
    assert_eq!(msgs_asc[3].hop_count, 2);

    // Verify prompts carried shared group directory and incremental context.
    let captured = prompts.lock_or_recover();
    assert_eq!(captured.len(), 3);
    assert!(captured[0].1.contains(&group.home_path));
    assert!(captured[0].1.contains("Please investigate @Alpha"));
    assert!(captured[1].1.contains("handing off to @Beta"));
    assert!(!captured[0].1.contains("## MultiTerminals Bot Identity"));
    assert!(!captured[0].1.contains("Bot CLI:"));
    assert!(captured[0].1.contains("## Bot Group Context"));

    let _ = fs::remove_dir_all(&dir);
}

struct BlockingGroupRunner {
    started: Arc<(Mutex<bool>, Condvar)>,
    release: Arc<(Mutex<bool>, Condvar)>,
}

impl AutomationRunner for BlockingGroupRunner {
    fn execute(&self, req: AutomationExecRequest) -> Result<AutomationExecResult, String> {
        {
            let (lock, cv) = &*self.started;
            let mut flag = lock.lock_or_recover();
            *flag = true;
            cv.notify_all();
        }
        {
            let (lock, cv) = &*self.release;
            let mut flag = lock.lock_or_recover();
            while !*flag {
                flag = cv.wait(flag).unwrap_or_else(|e| e.into_inner());
            }
        }
        Ok(AutomationExecResult {
            reply_text: "Late reply that must be discarded after Stop".to_string(),
            session_id: Some(req.run_session_id),
            activity: Vec::new(),
            has_transcript: false,
        })
    }
}

#[test]
fn phase4_group_stop_revision_conflict_and_late_reply_discard() {
    let dir = temp_dir("p4-group-stop");
    let started = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let bots_svc = BotsService::new_for_test(
        dir.clone(),
        Arc::new(BlockingGroupRunner {
            started: Arc::clone(&started),
            release: Arc::clone(&release),
        }),
    );
    let svc = GroupsService::new_for_test(Arc::clone(&bots_svc));

    let alpha = bots_svc
        .create_bot(BotCreateInput {
            name: "Alpha".to_string(),
            ..Default::default()
        })
        .unwrap();
    let group = svc
        .group_create(BotGroupCreateInput {
            name: "Stop Test".to_string(),
            reply_mode: Some(BotGroupReplyMode::Bot),
            default_bot_id: Some(alpha.id.clone()),
            member_bot_ids: vec![alpha.id.clone()],
            allow_peer_mentions: Some(true),
            group_md: None,
        })
        .unwrap();
    let initial_rev = group.revision;

    let sent = svc
        .group_send(
            &group.id,
            "Long running task".to_string(),
            None,
            Some(initial_rev),
        )
        .unwrap();
    assert_eq!(sent.turns.len(), 1);

    // Wait until the runner actually enters Running state.
    {
        let (lock, cv) = &*started;
        let mut flag = lock.lock_or_recover();
        let timeout = std::time::Duration::from_secs(3);
        let deadline = Instant::now() + timeout;
        while !*flag {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let (guard, _) = cv.wait_timeout(flag, rem).unwrap_or_else(|e| e.into_inner());
            flag = guard;
        }
        assert!(*flag, "blocking runner did not start in time");
    }

    // Stop the group: bumps revision, marks running turn stopped, returns session id to abort.
    let stop_res = svc.group_stop(&group.id, None).unwrap();
    assert_eq!(stop_res.new_revision, initial_rev + 1);
    assert_eq!(stop_res.stopped_running_count, 1);
    assert_eq!(
        stop_res.running_session_ids_to_abort,
        vec![group_member_session_id(&group.id, &alpha.id)]
    );

    // Stale expected_revision must fail with revision conflict.
    let stale_err = svc
        .group_send(
            &group.id,
            "Stale send".to_string(),
            None,
            Some(initial_rev),
        )
        .unwrap_err();
    assert!(
        stale_err.contains("revision conflict"),
        "unexpected error: {stale_err}"
    );

    // Release the blocked runner; its late reply must NOT be appended to messages.jsonl.
    {
        let (lock, cv) = &*release;
        *lock.lock_or_recover() = true;
        cv.notify_all();
    }
    std::thread::sleep(std::time::Duration::from_millis(80));

    let page = svc.group_messages_page(&group.id, None, Some(20)).unwrap();
    assert_eq!(page.revision, initial_rev + 1);
    assert_eq!(page.total, 1, "late reply after Stop must be discarded");
    assert!(page.active_turns.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn group_md_and_artifacts_service_crud_and_traversal_safety() {
    let dir = temp_dir("group-files");
    let bots_svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let svc = GroupsService::new_for_test(Arc::clone(&bots_svc));

    let bot = bots_svc
        .create_bot(BotCreateInput {
            name: "Planner".to_string(),
            ..Default::default()
        })
        .unwrap();
    let group = svc
        .group_create(BotGroupCreateInput {
            name: "Design Group".to_string(),
            reply_mode: Some(BotGroupReplyMode::All),
            default_bot_id: None,
            member_bot_ids: vec![bot.id.clone()],
            allow_peer_mentions: Some(false),
            group_md: Some("# Initial Charter\nBe concise.\n".to_string()),
        })
        .unwrap();

    let initial_md = svc.group_md_read(&group.id).unwrap();
    assert!(initial_md.contains("Initial Charter"));

    svc.group_md_write(&group.id, "# Updated Charter\nShip tests.\n")
        .unwrap();
    assert_eq!(
        svc.group_md_read(&group.id).unwrap(),
        "# Updated Charter\nShip tests.\n"
    );

    let entry = svc
        .group_artifact_write(&group.id, "reports/summary.md", "All green\n")
        .unwrap();
    assert_eq!(entry.rel_path, "reports/summary.md");
    assert!(!entry.is_dir);

    let root_list = svc.group_artifacts_list(&group.id, None).unwrap();
    assert_eq!(root_list.len(), 1);
    assert!(root_list[0].is_dir);
    assert_eq!(root_list[0].name, "reports");

    let sub_list = svc
        .group_artifacts_list(&group.id, Some("reports"))
        .unwrap();
    assert_eq!(sub_list.len(), 1);
    assert_eq!(sub_list[0].rel_path, "reports/summary.md");

    let content = svc
        .group_artifact_read(&group.id, "reports/summary.md")
        .unwrap();
    assert_eq!(content.content.as_deref(), Some("All green\n"));
    assert!(!content.binary);

    // Path traversal and invalid paths must be rejected.
    assert!(svc.group_artifact_read(&group.id, "../GROUP.md").is_err());
    assert!(svc
        .group_artifact_write(&group.id, "../../escape.txt", "nope")
        .is_err());
    assert!(svc
        .group_artifact_write(&group.id, "/abs/path.txt", "nope")
        .is_err());
    assert!(svc
        .group_artifact_write(&group.id, "CON.txt", "nope")
        .is_err());
    assert!(svc.group_artifacts_list(&group.id, Some("..")).is_err());

    svc.group_artifact_delete(&group.id, "reports/summary.md")
        .unwrap();
    assert!(svc
        .group_artifacts_list(&group.id, Some("reports"))
        .unwrap()
        .is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn groups_reverse_page_read_latency_guard() {
    const HEAVY_BOT_COUNT: usize = 20;
    const HEAVY_GROUP_COUNT: usize = 5;
    const HEAVY_GROUP_MESSAGES_PER_GROUP: usize = 80;
    const PAGE_READ_BUDGET_MS: f64 = 50.0;

    let dir = temp_dir("perf-groups");
    let store = BotStore::new(&dir);
    let base_ts = now_ms().saturating_sub(3_600_000);

    let mut bots = Vec::with_capacity(HEAVY_BOT_COUNT);
    for idx in 0..HEAVY_BOT_COUNT {
        let bot_id = format!("bot-{idx:02}");
        let bot_home = store.bots_dir().join(&bot_id);
        fs::create_dir_all(&bot_home).unwrap();
        let bot: BotRecord = serde_json::from_value(serde_json::json!({
            "id": bot_id,
            "name": format!("Perf Bot {idx:02}"),
            "folder": format!("bot-{idx:02}"),
            "homePath": bot_home.to_string_lossy().to_string(),
            "role": "Perf",
            "avatar": "PB",
            "accentColor": "blue",
            "agent": "pi",
            "permission": "acceptEdits",
            "status": "active",
            "sessions": [],
            "linkedProjects": [],
            "createdAt": base_ts,
            "updatedAt": base_ts
        }))
        .unwrap();
        bots.push(bot);
    }
    store
        .save_registry(&BotRegistryFile {
            version: BOTS_STORE_VERSION,
            bots: bots.clone(),
            preserved_bots: Vec::new(),
            extra: serde_json::Map::new(),
        })
        .unwrap();

    let group_store = BotGroupStore::new(&dir);
    let mut groups = Vec::with_capacity(HEAVY_GROUP_COUNT);
    for g_idx in 0..HEAVY_GROUP_COUNT {
        let group_id = format!("grp-perf-{g_idx:02}");
        let group_name = format!("Perf Squad {g_idx:02}");
        let group_dir = group_store
            .ensure_group_dir(&group_id, &group_name, None)
            .unwrap();

        let mut members = Vec::with_capacity(4);
        for m_idx in 0..4 {
            let bot = &bots[(g_idx * 4 + m_idx) % bots.len()];
            members.push(BotGroupMember {
                bot_id: bot.id.clone(),
                session_id: group_member_session_id(&group_id, &bot.id),
                joined_at: base_ts + m_idx as u64,
                last_seen_sequence: HEAVY_GROUP_MESSAGES_PER_GROUP as u64,
                extra: serde_json::Map::new(),
            });
        }

        for seq in 1..=(HEAVY_GROUP_MESSAGES_PER_GROUP as u64) {
            let is_owner = seq % 3 == 1;
            let member = &members[(seq as usize) % members.len()];
            let msg = BotGroupMessage {
                id: format!("gmsg-{g_idx:02}-{seq:04}"),
                client_message_id: if is_owner {
                    Some(format!("cmsg-{g_idx:02}-{seq:04}"))
                } else {
                    None
                },
                sequence: seq,
                author: if is_owner {
                    BotGroupMessageAuthor::Owner
                } else {
                    BotGroupMessageAuthor::Bot
                },
                bot_id: if is_owner {
                    None
                } else {
                    Some(member.bot_id.clone())
                },
                bot_name: if is_owner {
                    None
                } else {
                    Some(format!("Perf Bot {}", &member.bot_id[4..]))
                },
                text: format!(
                    "Group {g_idx:02} message #{seq:03}: reviewing branch diffs and coordinating next step."
                ),
                hop_count: if is_owner { 0 } else { (seq % 2) as u8 },
                created_at: base_ts + seq * 1000,
                extra: serde_json::Map::new(),
            };
            group_store.append_message(&group_dir, &msg).unwrap();
        }

        groups.push(BotGroup {
            id: group_id,
            name: group_name,
            home_path: group_dir.to_string_lossy().to_string(),
            reply_mode: BotGroupReplyMode::All,
            default_bot_id: Some(members[0].bot_id.clone()),
            members,
            revision: 1,
            last_sequence: HEAVY_GROUP_MESSAGES_PER_GROUP as u64,
            stopped_through_sequence: 0,
            allow_peer_mentions: false,
            created_at: base_ts,
            updated_at: base_ts + HEAVY_GROUP_MESSAGES_PER_GROUP as u64 * 1000,
            extra: serde_json::Map::new(),
        });
    }
    group_store
        .save_groups(&BotGroupsFile {
            version: BOT_GROUPS_STORE_VERSION,
            groups: groups.clone(),
            preserved_raw: Vec::new(),
            extra: serde_json::Map::new(),
        })
        .unwrap();

    let mut max_page_ms = 0.0f64;
    for group in &groups {
        let start = Instant::now();
        let page = group_store
            .read_messages_page(&group.id, None, Some(40))
            .expect("read latest 40 group messages");
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        if elapsed_ms > max_page_ms {
            max_page_ms = elapsed_ms;
        }

        assert_eq!(page.total, HEAVY_GROUP_MESSAGES_PER_GROUP);
        assert_eq!(page.messages.len(), 40);
        assert!(page.has_more);
        assert_eq!(page.skipped_corrupt_lines, 0);
        assert_eq!(page.messages[0].sequence, HEAVY_GROUP_MESSAGES_PER_GROUP as u64);
        assert_eq!(page.messages[39].sequence, 41);
        assert_eq!(page.next_before_sequence, Some(41));

        let older = group_store
            .read_messages_page(&group.id, page.next_before_sequence, Some(40))
            .expect("read second page");
        assert_eq!(older.messages.len(), 40);
        assert!(!older.has_more);
        assert_eq!(older.next_before_sequence, None);
        assert_eq!(older.messages[0].sequence, 40);
        assert_eq!(older.messages[39].sequence, 1);
    }

    assert!(
        max_page_ms < PAGE_READ_BUDGET_MS,
        "groups::read_messages_page took {max_page_ms:.2} ms (budget < {PAGE_READ_BUDGET_MS:.0} ms)"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn group_transcript_search_cross_source_via_extension() {
    let dir = temp_dir("search-ext");
    let bots_svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let svc = GroupsService::new_for_test(Arc::clone(&bots_svc));

    let alpha = bots_svc
        .create_bot(BotCreateInput {
            name: "Alpha".to_string(),
            ..Default::default()
        })
        .unwrap();
    let group = svc
        .group_create(BotGroupCreateInput {
            name: "Release Squad".to_string(),
            reply_mode: Some(BotGroupReplyMode::Mentions),
            default_bot_id: None,
            member_bot_ids: vec![alpha.id.clone()],
            allow_peer_mentions: Some(false),
            group_md: None,
        })
        .unwrap();

    let msg = BotGroupMessage {
        id: "gmsg_1".to_string(),
        client_message_id: None,
        sequence: 1,
        author: BotGroupMessageAuthor::Bot,
        bot_id: Some(alpha.id.clone()),
        bot_name: None,
        text: "Deployment to production finished with zero alerts.".to_string(),
        hop_count: 0,
        created_at: 20_000,
        extra: serde_json::Map::new(),
    };
    fs::write(
        Path::new(&group.home_path).join("messages.jsonl"),
        format!("{}\n", serde_json::to_string(&msg).unwrap()),
    )
    .unwrap();

    let res = bots_svc.transcript_search("deployment", None, Some(&group.id), Some(20));
    assert_eq!(res.total_matches, 1);
    assert_eq!(res.hits[0].source, "group");
    assert_eq!(res.hits[0].group_id.as_deref(), Some(group.id.as_str()));
    assert_eq!(res.hits[0].bot_name.as_deref(), Some("Alpha"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn runtime_enable_disable_stops_turns_rejects_commands_and_hides_extension_data() {
    use std::sync::mpsc;
    use mt_plugin_bots::scheduler::{
        AutomationExecRequest, AutomationExecResult, AutomationRunner,
    };

    struct BlockingRunner {
        started_tx: Mutex<Option<mpsc::Sender<String>>>,
        release_rx: Mutex<mpsc::Receiver<()>>,
    }

    impl AutomationRunner for BlockingRunner {
        fn execute(&self, req: AutomationExecRequest) -> Result<AutomationExecResult, String> {
            if let Some(tx) = self.started_tx.lock_or_recover().take() {
                let _ = tx.send(req.run_session_id.clone());
            }
            let _ = self.release_rx.lock_or_recover().recv();
            Ok(AutomationExecResult {
                reply_text: "late reply".to_string(),
                session_id: Some(req.run_session_id),
                activity: Vec::new(),
                has_transcript: false,
            })
        }
    }

    let dir = temp_dir("groups-toggle");
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let runner = Arc::new(BlockingRunner {
        started_tx: Mutex::new(Some(started_tx)),
        release_rx: Mutex::new(release_rx),
    });
    let bots_svc = BotsService::new_for_test(dir.clone(), runner);
    let svc = GroupsService::new_for_test(Arc::clone(&bots_svc));

    let alpha = bots_svc
        .create_bot(BotCreateInput {
            name: "Alpha".to_string(),
            ..Default::default()
        })
        .unwrap();
    let group = svc
        .group_create(BotGroupCreateInput {
            name: "Toggle Squad".to_string(),
            reply_mode: Some(BotGroupReplyMode::Mentions),
            default_bot_id: Some(alpha.id.clone()),
            member_bot_ids: vec![alpha.id.clone()],
            allow_peer_mentions: Some(true),
            group_md: None,
        })
        .unwrap();

    // Write a message into transcript so search_group_transcripts can match when enabled.
    let msg = BotGroupMessage {
        id: "gmsg_toggle".to_string(),
        client_message_id: None,
        sequence: 1,
        author: BotGroupMessageAuthor::Bot,
        bot_id: Some(alpha.id.clone()),
        bot_name: None,
        text: "Release readiness checklist verified.".to_string(),
        hop_count: 0,
        created_at: 10_000,
        extra: serde_json::Map::new(),
    };
    {
        use std::io::Write;
        let mut f = fs::File::create(Path::new(&group.home_path).join("messages.jsonl")).unwrap();
        writeln!(f, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
    }

    // While enabled: extension exposes group and search hits.
    assert_eq!(svc.list_groups_json().len(), 1);
    assert_eq!(
        bots_svc
            .transcript_search("readiness", None, Some(&group.id), Some(10))
            .total_matches,
        1
    );

    // Start a running group turn.
    let send_res = svc
        .group_send(
            &group.id,
            "@Alpha Please check deployment".to_string(),
            None,
            None,
        )
        .unwrap();
    assert_eq!(send_res.turns.len(), 1);
    let _running_sid = started_rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .expect("group turn should start running");

    // Disable groups plugin: stops running turns, hides from extension, rejects commands.
    svc.set_enabled(false);
    assert!(!svc.is_enabled());
    assert!(svc.list_groups_json().is_empty());
    assert_eq!(
        bots_svc
            .transcript_search("readiness", None, Some(&group.id), Some(10))
            .total_matches,
        0
    );
    let turns_after_disable = svc.manager.lock_or_recover().turns_for_group(&group.id);
    assert_eq!(turns_after_disable[0].state, BotGroupTurnState::Stopped);


    // Unblock the in-flight runner and verify its late reply is ignored.
    let _ = release_tx.send(());
    std::thread::sleep(std::time::Duration::from_millis(50));
    let page = svc.group_messages_page(&group.id, None, Some(20)).unwrap();
    assert!(
        !page.messages.iter().any(|m| m.text == "late reply"),
        "late reply must not be committed after plugin disable"
    );

    // Re-enable restores groups visibility and search.
    svc.set_enabled(true);
    assert!(svc.is_enabled());
    assert_eq!(svc.list_groups_json().len(), 1);
    assert_eq!(
        bots_svc
            .transcript_search("readiness", None, Some(&group.id), Some(10))
            .total_matches,
        1
    );

    let _ = fs::remove_dir_all(&dir);
}
