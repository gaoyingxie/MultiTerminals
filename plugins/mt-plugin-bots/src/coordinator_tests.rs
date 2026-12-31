//! Tests for the Main Coordinator Thread & Task Thread lifecycle.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use mt_host::lock::LockOrRecover;
use serde_json::Value;

use crate::http;
use crate::scheduler::{AutomationExecRequest, AutomationExecResult, AutomationRunner};
use crate::types::{
    BotCreateInput, BotItemCreateInput, BotItemQuestion, BotItemStatus, BotSessionSource,
};
use crate::BotsService;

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
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!(
        "mt-bots-coord-test-{label}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn main_coordinator_lifecycle_reset_task_sync_and_role_preamble() {
    let dir = temp_dir("main-coordinator-lifecycle");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Coordinator".to_string(),
            ..Default::default()
        })
        .unwrap();
    let main_id = bot.main_session_id.clone().expect("main_session_id populated");
    let main_sess_id = bot.sessions[0].session_id.clone();

    // 1. Main thread cannot be closed/deleted.
    let err = svc.session_delete(&bot.id, &main_id).unwrap_err();
    assert!(err.contains("Main thread cannot be closed"), "err={err}");

    // 2. Role-aware preamble injects Coordinator rules ONLY for Main, not Chat/Task/Automation.
    let main_preamble = svc
        .preamble_for_bot_tab(&bot.id, &main_sess_id, false)
        .expect("main preamble");
    assert!(main_preamble.contains("## Main Coordinator Thread Rules"));
    assert!(main_preamble.contains("Mandatory delegation to Task Threads"));

    let manual_chat = svc
        .session_create(&bot.id, Some("Manual Scratch".to_string()), None)
        .unwrap();
    let chat_preamble = svc
        .preamble_for_bot_tab(&bot.id, &manual_chat.session_id, false)
        .expect("chat preamble");
    assert!(!chat_preamble.contains("## Main Coordinator Thread"));

    let auto_preamble = svc
        .preamble_for_bot_tab(&bot.id, &main_sess_id, true)
        .expect("automation preamble");
    assert!(!auto_preamble.contains("## Main Coordinator Thread"));

    // 3. Syncing an orchestration worker creates a Task Thread tab without stealing active_session_id.
    svc.session_select(&bot.id, &main_id).unwrap();
    svc.sync_worker_session(
        &bot.id,
        &mt_host::host_spi::BotWorkerSessionSync {
            worker_id: "wrk-101".into(),
            tab_id: "wrk-101".into(),
            session_id: "wrk-101".into(),
            parent_session_id: main_sess_id.clone(),
            title: "Fix login bug".into(),
            agent: "claude".into(),
            status: "running".into(),
            cwd: "C:/Users/alice/projects/Demo".into(),
            worktree_path: Some("C:/Users/alice/projects/Demo-wt".into()),
        },
    );
    let after_sync = svc.get_bot(&bot.id).unwrap();
    assert_eq!(after_sync.active_session_id.as_deref(), Some(main_id.as_str()));
    let task_rec = after_sync
        .sessions
        .iter()
        .find(|s| s.worker_id.as_deref() == Some("wrk-101"))
        .expect("task tab synced")
        .clone();
    assert_eq!(task_rec.source, BotSessionSource::Task);
    assert_eq!(task_rec.worker_status.as_deref(), Some("running"));
    assert!(!task_rec.archived);

    let task_preamble = svc
        .preamble_for_bot_tab(&bot.id, &task_rec.session_id, false)
        .expect("task preamble");
    assert!(!task_preamble.contains("## Main Coordinator Thread"));

    // Status update mutates in place.
    svc.sync_worker_session(
        &bot.id,
        &mt_host::host_spi::BotWorkerSessionSync {
            worker_id: "wrk-101".into(),
            tab_id: "wrk-101".into(),
            session_id: "wrk-101".into(),
            parent_session_id: main_sess_id.clone(),
            title: "Fix login bug".into(),
            agent: "claude".into(),
            status: "completed".into(),
            cwd: "C:/Users/alice/projects/Demo".into(),
            worktree_path: Some("C:/Users/alice/projects/Demo-wt".into()),
        },
    );
    let after_done = svc.get_bot(&bot.id).unwrap();
    let updated_task = after_done
        .sessions
        .iter()
        .find(|s| s.id == task_rec.id)
        .unwrap();
    assert_eq!(updated_task.worker_status.as_deref(), Some("completed"));

    // Closing an active Task tab archives it into history instead of removing it.
    let after_archive = svc.session_delete(&bot.id, &task_rec.id).unwrap();
    let archived_row = after_archive
        .sessions
        .iter()
        .find(|s| s.id == task_rec.id)
        .expect("archived task preserved");
    assert!(archived_row.archived);

    // Active thread list hides archived Task; include_archived reveals it.
    let (_, _, active_only) = svc.session_list(&bot.id, false).unwrap();
    assert!(!active_only.iter().any(|s| s.id == task_rec.id));
    let (_, _, with_archived) = svc.session_list(&bot.id, true).unwrap();
    assert!(with_archived.iter().any(|s| s.id == task_rec.id));

    // Deleting an already-archived Task removes it permanently.
    let after_perm_del = svc.session_delete(&bot.id, &task_rec.id).unwrap();
    assert!(!after_perm_del.sessions.iter().any(|s| s.id == task_rec.id));

    // 4. Resetting Main archives previous Main, rotates a fresh Main at index 0,
    //    and migrates queued deliveries to the fresh Main session.
    let item = svc
        .create_item(BotItemCreateInput {
            bot_id: bot.id.clone(),
            session_id: Some(main_sess_id.clone()),
            title: "Pending answer".to_string(),
            status: Some(BotItemStatus::NeedsYou),
            question: Some(BotItemQuestion {
                prompt: "Proceed?".to_string(),
                options: Vec::new(),
            }),
            ..Default::default()
        })
        .unwrap();
    svc.answer_item(&item.id, "Yes", false, Vec::new()).unwrap();
    assert_eq!(svc.snapshot().queued_deliveries[0].session_id, main_sess_id);

    let fresh_main = svc.session_reset_main(&bot.id).unwrap();
    assert_ne!(fresh_main.id, main_id);
    assert_eq!(fresh_main.title, "Main");
    assert!(!fresh_main.archived);

    let rotated_bot = svc.get_bot(&bot.id).unwrap();
    assert_eq!(rotated_bot.main_session_id.as_deref(), Some(fresh_main.id.as_str()));
    assert_eq!(rotated_bot.active_session_id.as_deref(), Some(fresh_main.id.as_str()));
    assert_eq!(rotated_bot.sessions[0].id, fresh_main.id);
    let old_main_row = rotated_bot.sessions.iter().find(|s| s.id == main_id).unwrap();
    assert!(old_main_row.archived);
    assert!(old_main_row.title.contains("archived"));
    assert_eq!(
        svc.snapshot().queued_deliveries[0].session_id,
        fresh_main.session_id
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn http_threads_and_main_reset_endpoints_work() {
    let dir = temp_dir("http-threads-main-reset");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "HttpCoord".to_string(),
            ..Default::default()
        })
        .unwrap();
    let old_main_id = bot.main_session_id.clone().unwrap();
    let mut headers = HashMap::new();
    headers.insert("X-MT-Bot-Id".to_string(), bot.id.clone());

    let (status, body) = http::dispatch(&svc, "GET", "/v1/bots/threads", "", &headers, b"");
    assert_eq!(status, 200, "body={body}");
    let list_val: Value = serde_json::from_str(&body).unwrap();
    let threads = list_val["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(list_val["mainSessionId"], old_main_id);
    assert_eq!(threads[0]["id"], old_main_id);

    let (status, body) = http::dispatch(&svc, "POST", "/v1/bots/main/reset", "", &headers, b"{}");
    assert_eq!(status, 200, "body={body}");
    let reset_val: Value = serde_json::from_str(&body).unwrap();
    let new_main_id = reset_val["session"]["id"].as_str().unwrap().to_string();
    assert_ne!(new_main_id, old_main_id);

    let (status, body) = http::dispatch(&svc, "GET", "/v1/bots/threads", "", &headers, b"");
    assert_eq!(status, 200);
    let active_val: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(active_val["threads"].as_array().unwrap().len(), 1);

    let (status, body) = http::dispatch(
        &svc,
        "GET",
        "/v1/bots/threads",
        "includeArchived=true",
        &headers,
        b"",
    );
    assert_eq!(status, 200);
    let all_val: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(all_val["threads"].as_array().unwrap().len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn owner_answer_to_run_raised_item_routes_to_a_chat_thread() {
    let dir = temp_dir("item-answer-run-session");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Run Item Bot".to_string(),
            ..Default::default()
        })
        .unwrap();
    let session = svc
        .session_create(&bot.id, Some("Main".to_string()), None)
        .unwrap();

    // Items raised from a scheduled run carry `botrun_*`: no tab owns that id.
    let item = svc
        .create_item(BotItemCreateInput {
            bot_id: bot.id.clone(),
            session_id: Some("botrun_run_abc".to_string()),
            title: "Publish 0.9.1".to_string(),
            status: Some(BotItemStatus::NeedsYou),
            question: Some(BotItemQuestion {
                prompt: "Publish now?".to_string(),
                options: Vec::new(),
            }),
            ..Default::default()
        })
        .unwrap();

    // No host session in the tests, so the answer queues — but it has to queue
    // against the chat thread. Queueing on `botrun_*` parks it forever.
    svc.answer_item(&item.id, "Ship it", false, Vec::new())
        .unwrap();
    let queued = svc.snapshot().queued_deliveries;
    assert_eq!(queued.len(), 1);
    // Run-raised items route to the bot's Main Coordinator thread, even when another
    // secondary chat thread was created and selected afterwards.
    let main_session_id = bot.sessions[0].session_id.clone();
    assert_ne!(session.session_id, main_session_id);
    assert_eq!(queued[0].session_id, main_session_id);
    assert_eq!(queued[0].item_id.as_deref(), Some(item.id.as_str()));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_bot_with_only_topic_chats_gets_dedicated_main_and_preserves_existing_chats() {
    let dir = temp_dir("legacy-topic-chats");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Legacy Bot".to_string(),
            ..Default::default()
        })
        .unwrap();
    let topic = svc
        .session_create(&bot.id, Some("GPUI Migration Research".to_string()), None)
        .unwrap();
    // Simulate a legacy registry.json whose sessions only had topic chats and a stale
    // mainSessionId accidentally bound to a topic chat instead of a "Main" thread.
    {
        let mut inner = svc.inner.lock_or_recover();
        let rec = inner.bots.iter_mut().find(|b| b.id == bot.id).unwrap();
        rec.sessions.retain(|s| s.id == topic.id);
        rec.main_session_id = Some(topic.id.clone());
        rec.active_session_id = Some(topic.id.clone());
        svc.persist_registry_locked(&inner).unwrap();
    }

    // Re-open the service from disk — startup migration must mint a dedicated "Main"
    // thread at index 0 while leaving the existing topic chat intact and closable.
    let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let migrated = reloaded
        .snapshot()
        .bots
        .into_iter()
        .find(|b| b.id == bot.id)
        .unwrap();
    assert_eq!(migrated.sessions.len(), 2);
    assert_eq!(migrated.sessions[0].title, "Main");
    assert_eq!(
        migrated.main_session_id.as_deref(),
        Some(migrated.sessions[0].id.as_str())
    );
    assert_ne!(migrated.sessions[0].id, topic.id);
    assert!(migrated.sessions.iter().any(|s| s.id == topic.id));
    // Existing topic chat remains closable, while Main cannot be deleted.
    assert!(reloaded.session_delete(&bot.id, &migrated.sessions[0].id).is_err());
    reloaded.session_delete(&bot.id, &topic.id).unwrap();

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn session_select_does_not_bump_bot_updated_at() {
    let dir = temp_dir("select-stable-updated-at");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Stable Order Bot".to_string(),
            ..Default::default()
        })
        .unwrap();
    let other = svc
        .session_create(&bot.id, Some("Side chat".to_string()), None)
        .unwrap();
    let updated_before = svc
        .snapshot()
        .bots
        .into_iter()
        .find(|b| b.id == bot.id)
        .unwrap()
        .updated_at;

    std::thread::sleep(std::time::Duration::from_millis(5));
    let after = svc.session_select(&bot.id, &other.id).unwrap();
    assert_eq!(after.updated_at, updated_before);
    assert_eq!(after.active_session_id.as_deref(), Some(other.id.as_str()));

    let _ = std::fs::remove_dir_all(&dir);
}

fn sync_worker(svc: &BotsService, bot_id: &str, worker_id: &str, status: &str) {
    svc.sync_worker_session(
        bot_id,
        &mt_host::host_spi::BotWorkerSessionSync {
            worker_id: worker_id.into(),
            parent_session_id: String::new(),
            tab_id: format!("orch-{worker_id}"),
            session_id: format!("conv-{worker_id}"),
            title: format!("Task {worker_id}"),
            agent: "pi".into(),
            cwd: "C:/work".into(),
            status: status.into(),
            worktree_path: None,
        },
    );
}

#[test]
fn cancelled_and_stopped_workers_drop_task_threads_but_keep_running_completed_and_chat_threads() {
    let dir = temp_dir("cancelled-worker-cleanup");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Cleanup Coordinator".to_string(),
            ..Default::default()
        })
        .unwrap();
    let main_id = bot.main_session_id.clone().expect("main_session_id populated");
    let side = svc
        .session_create(&bot.id, Some("Side chat".to_string()), None)
        .unwrap();
    svc.session_select(&bot.id, &main_id).unwrap();

    // Running task stays visible. Selecting it then cancelling removes the thread
    // and moves the active selection back onto a surviving thread.
    sync_worker(&svc, &bot.id, "wrk-cancel", "running");
    let cancel_id = svc
        .get_bot(&bot.id)
        .unwrap()
        .sessions
        .into_iter()
        .find(|s| s.worker_id.as_deref() == Some("wrk-cancel"))
        .expect("running task synced")
        .id;
    svc.session_select(&bot.id, &cancel_id).unwrap();
    assert_eq!(
        svc.get_bot(&bot.id).unwrap().active_session_id.as_deref(),
        Some(cancel_id.as_str())
    );

    sync_worker(&svc, &bot.id, "wrk-cancel", "cancelled");
    let after_cancel = svc.get_bot(&bot.id).unwrap();
    assert!(!after_cancel.sessions.iter().any(|s| s.id == cancel_id));
    assert!(after_cancel.sessions.iter().any(|s| s.id == main_id));
    assert!(after_cancel.sessions.iter().any(|s| s.id == side.id));
    assert_ne!(after_cancel.active_session_id.as_deref(), Some(cancel_id.as_str()));
    assert!(after_cancel
        .active_session_id
        .as_deref()
        .is_some_and(|aid| after_cancel.sessions.iter().any(|s| s.id == aid)));
    let (_, _, all_threads) = svc.session_list(&bot.id, true).unwrap();
    assert!(!all_threads.iter().any(|s| s.id == cancel_id));

    // `stopped` is accepted as a cancelled worker status as well.
    sync_worker(&svc, &bot.id, "wrk-stop", "running");
    sync_worker(&svc, &bot.id, "wrk-stop", "stopped");
    assert!(!svc
        .get_bot(&bot.id)
        .unwrap()
        .sessions
        .iter()
        .any(|s| s.worker_id.as_deref() == Some("wrk-stop")));

    // Completed and failed task threads stay; cancelling an unknown worker
    // must not create a thread or touch Main/normal Chat threads.
    sync_worker(&svc, &bot.id, "wrk-done", "running");
    sync_worker(&svc, &bot.id, "wrk-done", "completed");
    sync_worker(&svc, &bot.id, "wrk-fail", "failed");
    sync_worker(&svc, &bot.id, "wrk-ghost", "cancelled");
    let final_bot = svc.get_bot(&bot.id).unwrap();
    let done = final_bot
        .sessions
        .iter()
        .find(|s| s.worker_id.as_deref() == Some("wrk-done"))
        .expect("completed task remains");
    assert_eq!(done.worker_status.as_deref(), Some("completed"));
    assert!(!done.archived);
    assert!(final_bot
        .sessions
        .iter()
        .any(|s| s.worker_id.as_deref() == Some("wrk-fail")));
    assert!(!final_bot
        .sessions
        .iter()
        .any(|s| s.worker_id.as_deref() == Some("wrk-ghost")));
    assert!(final_bot.sessions.iter().any(|s| s.id == main_id));
    assert!(final_bot.sessions.iter().any(|s| s.id == side.id));

    // Explicitly closing a completed Task still archives it into history.
    let done_id = done.id.clone();
    svc.session_delete(&bot.id, &done_id).unwrap();
    let (_, _, with_archived) = svc.session_list(&bot.id, true).unwrap();
    assert!(with_archived
        .iter()
        .any(|s| s.id == done_id && s.archived && s.worker_status.as_deref() == Some("completed")));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn startup_prunes_legacy_cancelled_task_threads_and_persists_clean_registry() {
    let dir = temp_dir("startup-cancelled-cleanup");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Legacy Cleanup Bot".to_string(),
            ..Default::default()
        })
        .unwrap();
    let main_id = bot.main_session_id.clone().expect("main_session_id populated");
    let side = svc
        .session_create(&bot.id, Some("Manual chat".to_string()), None)
        .unwrap();
    let make_task = |id: &str, worker_id: &str, status: &str, archived: bool| {
        let mut record = side.clone();
        record.id = id.into();
        record.session_id = format!("conv-{id}");
        record.title = format!("Task {id}");
        record.source = BotSessionSource::Task;
        record.worker_id = Some(worker_id.into());
        record.worker_status = Some(status.into());
        record.archived = archived;
        record.worktree_path = None;
        record.cwd = Some("C:/work".into());
        record
    };
    let cancelled = make_task("orch-wrk-cancel", "wrk-cancel", "cancelled", false);
    let archived_cancelled =
        make_task("orch-wrk-old-cancel", "wrk-old-cancel", "cancelled", true);
    let stopped = make_task("orch-wrk-stop", "wrk-stop", "stopped", false);
    let completed = make_task("orch-wrk-done", "wrk-done", "completed", false);
    {
        let mut inner = svc.inner.lock_or_recover();
        let rec = inner.bots.iter_mut().find(|b| b.id == bot.id).unwrap();
        rec.sessions.push(cancelled);
        rec.sessions.push(archived_cancelled);
        rec.sessions.push(stopped);
        rec.sessions.push(completed.clone());
        rec.active_session_id = Some("orch-wrk-cancel".into());
        svc.persist_registry_locked(&inner).unwrap();
    }
    drop(svc);

    let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let loaded = reloaded.get_bot(&bot.id).unwrap();
    assert!(!loaded.sessions.iter().any(|s| s.id.contains("cancel")));
    assert!(!loaded.sessions.iter().any(|s| s.id == "orch-wrk-stop"));
    assert!(loaded.sessions.iter().any(|s| s.id == main_id));
    assert!(loaded.sessions.iter().any(|s| s.id == side.id));
    assert!(loaded
        .sessions
        .iter()
        .any(|s| s.id == completed.id && s.worker_status.as_deref() == Some("completed")));
    assert_ne!(loaded.active_session_id.as_deref(), Some("orch-wrk-cancel"));
    assert!(loaded
        .active_session_id
        .as_deref()
        .is_some_and(|aid| loaded.sessions.iter().any(|s| s.id == aid)));
    let (_, _, threads) = reloaded.session_list(&bot.id, true).unwrap();
    assert!(!threads.iter().any(|s| s.is_cancelled_task()));
    assert_eq!(threads.len(), loaded.sessions.len());

    // Startup cleanup must also write the pruned registry back to disk so the
    // stale cancelled rows do not reappear on the next launch.
    let persisted = crate::store::BotStore::new(&dir).load_registry();
    let persisted_bot = persisted
        .bots
        .iter()
        .find(|b| b.id == bot.id)
        .expect("bot persisted");
    assert!(!persisted_bot
        .sessions
        .iter()
        .any(|s| s.is_cancelled_task()));
    assert!(!persisted_bot.sessions.iter().any(|s| s.id == "orch-wrk-stop"));
    assert!(persisted_bot.sessions.iter().any(|s| s.id == main_id));
    assert!(persisted_bot.sessions.iter().any(|s| s.id == side.id));
    assert!(persisted_bot.sessions.iter().any(|s| s.id == completed.id));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn closing_running_task_thread_archives_without_reviving_on_updates_or_restart() {
    let dir = temp_dir("close-running-task");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Close Coordinator".to_string(),
            ..Default::default()
        })
        .unwrap();
    let main_id = bot.main_session_id.clone().expect("main_session_id populated");
    svc.session_select(&bot.id, &main_id).unwrap();

    sync_worker(&svc, &bot.id, "wrk-close", "running");
    let task_id = svc
        .get_bot(&bot.id)
        .unwrap()
        .sessions
        .into_iter()
        .find(|s| s.worker_id.as_deref() == Some("wrk-close"))
        .expect("running task synced")
        .id;
    svc.session_select(&bot.id, &task_id).unwrap();
    assert_eq!(
        svc.get_bot(&bot.id).unwrap().active_session_id.as_deref(),
        Some(task_id.as_str())
    );

    // Closing the thread archives it and falls back to Main without stopping
    // the still-running worker.
    let after_close = svc.session_delete(&bot.id, &task_id).unwrap();
    let closed = after_close
        .sessions
        .iter()
        .find(|s| s.id == task_id)
        .expect("archived task kept in history");
    assert!(closed.archived);
    assert_eq!(closed.worker_status.as_deref(), Some("running"));
    assert_eq!(
        after_close.active_session_id.as_deref(),
        Some(main_id.as_str())
    );
    let (_, _, active_only) = svc.session_list(&bot.id, false).unwrap();
    assert!(!active_only.iter().any(|s| s.id == task_id));

    // Ongoing status updates for the same closed worker neither revive nor
    // duplicate the Task thread (including wait/answer/resume cycles).
    sync_worker(&svc, &bot.id, "wrk-close", "running");
    sync_worker(&svc, &bot.id, "wrk-close", "waiting_answer");
    sync_worker(&svc, &bot.id, "wrk-close", "running");
    let after_updates = svc.get_bot(&bot.id).unwrap();
    let closed = after_updates
        .sessions
        .iter()
        .filter(|s| s.id == task_id)
        .collect::<Vec<_>>();
    assert_eq!(closed.len(), 1, "no duplicate Task thread");
    assert!(closed[0].archived);
    let (_, _, active_only) = svc.session_list(&bot.id, false).unwrap();
    assert!(!active_only.iter().any(|s| s.id == task_id));
    assert_eq!(
        after_updates.active_session_id.as_deref(),
        Some(main_id.as_str())
    );

    // Persisted registry reload keeps the closed Task archived and Main active.
    drop(svc);
    let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let loaded = reloaded.get_bot(&bot.id).unwrap();
    assert!(loaded
        .sessions
        .iter()
        .any(|s| s.id == task_id && s.archived));
    assert_eq!(loaded.active_session_id.as_deref(), Some(main_id.as_str()));
    let (_, _, active_only) = reloaded.session_list(&bot.id, false).unwrap();
    assert!(!active_only.iter().any(|s| s.id == task_id));

    // A finished worker explicitly resumed back to running still restores its
    // tab, matching the existing resume-to-monitor behavior.
    sync_worker(reloaded.as_ref(), &bot.id, "wrk-close", "completed");
    sync_worker(reloaded.as_ref(), &bot.id, "wrk-close", "running");
    let resumed = reloaded.get_bot(&bot.id).unwrap();
    assert!(resumed
        .sessions
        .iter()
        .any(|s| s.id == task_id && !s.archived));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn closing_active_thread_never_falls_back_to_hidden_completed_task() {
    let dir = temp_dir("close-fallback-hidden");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Fallback Bot".to_string(),
            ..Default::default()
        })
        .unwrap();
    let main_id = bot.main_session_id.clone().expect("main_session_id");
    sync_worker(&svc, &bot.id, "wrk-done", "completed");
    let completed_id = svc
        .get_bot(&bot.id)
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.worker_id.as_deref() == Some("wrk-done"))
        .expect("completed task synced")
        .id
        .clone();

    // New chat created after the completed task, so it is the newest session.
    let fresh = svc
        .session_create(&bot.id, Some("Thread 5".to_string()), None)
        .unwrap();
    assert_eq!(
        svc.get_bot(&bot.id).unwrap().active_session_id.as_deref(),
        Some(fresh.id.as_str())
    );
    let after_delete = svc.session_delete(&bot.id, &fresh.id).unwrap();
    assert_ne!(
        after_delete.active_session_id.as_deref(),
        Some(completed_id.as_str()),
        "closing the active chat must not resurrect the hidden completed task"
    );
    assert_eq!(
        after_delete.active_session_id.as_deref(),
        Some(main_id.as_str()),
        "fallback goes to Main when no other visible thread exists"
    );

    // Same rule when the active Task thread is removed because its worker was cancelled.
    let visible_chat = svc
        .session_create(&bot.id, Some("Visible chat".to_string()), None)
        .unwrap();
    sync_worker(&svc, &bot.id, "wrk-run", "running");
    let running_id = svc
        .get_bot(&bot.id)
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.worker_id.as_deref() == Some("wrk-run"))
        .expect("running task synced")
        .id
        .clone();
    svc.session_select(&bot.id, &running_id).unwrap();
    sync_worker(&svc, &bot.id, "wrk-run", "cancelled");
    let after_cancel = svc.get_bot(&bot.id).unwrap();
    assert_ne!(
        after_cancel.active_session_id.as_deref(),
        Some(completed_id.as_str()),
        "cancelling the active task must not reveal the hidden completed task"
    );
    assert_eq!(
        after_cancel.active_session_id.as_deref(),
        Some(visible_chat.id.as_str())
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn http_thread_close_deletes_chat_and_finished_task_archives_live_task_and_rejects_main() {
    let dir = temp_dir("http-thread-close");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "ThreadCloseBot".to_string(),
            ..Default::default()
        })
        .unwrap();
    let main_id = bot.main_session_id.clone().expect("main_session_id");
    let main_conv = bot.sessions[0].session_id.clone();
    let side_chat = svc
        .session_create(&bot.id, Some("Side chat".to_string()), None)
        .unwrap();
    sync_worker(&svc, &bot.id, "wrk-live", "running");
    sync_worker(&svc, &bot.id, "wrk-done", "completed");
    sync_worker(&svc, &bot.id, "wrk-fail", "failed");
    sync_worker(&svc, &bot.id, "wrk-fail-stop", "failed");

    let mut headers = HashMap::new();
    headers.insert("X-MT-Bot-Id".to_string(), bot.id.clone());

    // 1. Main protection: closing Main by record id or conversation id is strictly rejected (403).
    for target in [&main_id, &main_conv] {
        let payload = serde_json::json!({ "id": target }).to_string();
        let (status, body) = http::dispatch(
            &svc,
            "POST",
            "/v1/bots/threads/close",
            "",
            &headers,
            payload.as_bytes(),
        );
        assert_eq!(status, 403, "Main close must be rejected: {body}");
        assert!(body.contains("Main thread cannot be closed"), "body={body}");
    }
    assert!(svc
        .get_bot(&bot.id)
        .unwrap()
        .sessions
        .iter()
        .any(|s| s.id == main_id && !s.archived));

    // 2. Normal Chat thread: deleted from bot.sessions and active_session_id falls back cleanly.
    svc.session_select(&bot.id, &side_chat.id).unwrap();
    let payload = serde_json::json!({ "id": side_chat.id }).to_string();
    let (status, body) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/threads/close",
        "",
        &headers,
        payload.as_bytes(),
    );
    assert_eq!(status, 200, "body={body}");
    let val: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(val["ok"], true);
    assert_eq!(val["action"], "deleted");
    assert_eq!(val["threadId"], side_chat.id);
    assert!(!svc
        .get_bot(&bot.id)
        .unwrap()
        .sessions
        .iter()
        .any(|s| s.id == side_chat.id));

    // 3. Finished (completed & failed) Task threads: deleted directly from bot.sessions (not left in History).
    for (wid, tid) in [("wrk-done", "orch-wrk-done"), ("wrk-fail", "orch-wrk-fail")] {
        let payload = serde_json::json!({ "id": tid }).to_string();
        let (status, body) = http::dispatch(
            &svc,
            "POST",
            "/v1/bots/threads/close",
            "",
            &headers,
            payload.as_bytes(),
        );
        assert_eq!(status, 200, "close {wid}: {body}");
        let val: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(val["action"], "deleted");
        let (_, _, all_threads) = svc.session_list(&bot.id, true).unwrap();
        assert!(
            !all_threads.iter().any(|s| s.id == tid),
            "finished task {tid} must be deleted from sessions/history"
        );
    }

    // 4. Live running Task thread: archives without killing live worker; closing archived live worker returns 409.
    let live_payload = serde_json::json!({ "id": "orch-wrk-live" }).to_string();
    let (status, body) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/threads/close",
        "",
        &headers,
        live_payload.as_bytes(),
    );
    assert_eq!(status, 200, "body={body}");
    let val: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(val["action"], "archived");
    let (_, _, active_only) = svc.session_list(&bot.id, false).unwrap();
    assert!(!active_only.iter().any(|s| s.id == "orch-wrk-live"));

    let (status2, body2) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/threads/close",
        "",
        &headers,
        live_payload.as_bytes(),
    );
    assert_eq!(status2, 409, "archived live task must prompt mt-orch stop: {body2}");
    assert!(body2.contains("mt-orch stop"), "body2={body2}");

    // 5. Stopping either the archived live worker or a failed worker via `sync_worker_session("cancelled")`
    //    deletes both Task sessions completely and persists cleanly.
    sync_worker(&svc, &bot.id, "wrk-live", "cancelled");
    sync_worker(&svc, &bot.id, "wrk-fail-stop", "cancelled");
    let (_, _, all_after_stop) = svc.session_list(&bot.id, true).unwrap();
    assert!(!all_after_stop.iter().any(|s| s.id == "orch-wrk-live"));
    assert!(!all_after_stop.iter().any(|s| s.id == "orch-wrk-fail-stop"));
    assert!(all_after_stop.iter().any(|s| s.id == main_id));

    drop(svc);
    let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let (_, _, persisted_threads) = reloaded.session_list(&bot.id, true).unwrap();
    assert_eq!(persisted_threads.len(), 1);
    assert_eq!(persisted_threads[0].id, main_id);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reset_main_with_task_child_clears_stale_archived_active_and_resolves_stable_main_id() {
    let dir = temp_dir("reset-main-task-child");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "MultiTerminalManger".to_string(),
            ..Default::default()
        })
        .unwrap();
    let old_main_id = bot.main_session_id.clone().expect("main id");
    let old_main_conv = "conv-old-main".to_string();
    svc.session_update_conversation(&bot.id, &old_main_id, &old_main_conv)
        .unwrap();
    svc.sync_worker_session(
        &bot.id,
        &mt_host::host_spi::BotWorkerSessionSync {
            worker_id: "wrk-old-task".into(),
            tab_id: "orch-wrk-old-task".into(),
            session_id: "conv-task".into(),
            parent_session_id: old_main_conv.clone(),
            title: "修复 MultiTerminals GPUI 聊天页".into(),
            agent: "pi".into(),
            status: "running".into(),
            cwd: "C:/repo".into(),
            worktree_path: None,
        },
    );

    // First reset archives the old Main and installs Main B.
    let main_b = svc.session_reset_main(&bot.id).unwrap();
    assert_ne!(main_b.id, old_main_id);
    // Simulate a legacy persisted state: archived old Main keeps the plain
    // "Main" title, sorts before the new Main, and a stale active pointer still
    // references it (e.g. after a prior reset race or old app version).
    {
        let mut inner = svc.inner.lock_or_recover();
        let rec = inner.bots.iter_mut().find(|b| b.id == bot.id).unwrap();
        if let Some(pos) = rec.sessions.iter().position(|s| s.id == old_main_id) {
            let mut old = rec.sessions.remove(pos);
            old.title = "Main".into();
            rec.sessions.insert(0, old);
        }
        rec.main_session_id = None;
        rec.active_session_id = Some(old_main_id.clone());
        svc.persist_registry_locked(&inner).unwrap();
    }
    let legacy = svc.get_bot(&bot.id).unwrap();
    assert_eq!(legacy.main_session_id_resolved(), Some(main_b.id.as_str()));
    assert_eq!(legacy.main_session().map(|s| s.id.as_str()), Some(main_b.id.as_str()));

    // Second reset must archive Main B and make the fresh Main C active even
    // though active_session_id pointed at the already-archived old Main.
    let main_c = svc.session_reset_main(&bot.id).unwrap();
    let after = svc.get_bot(&bot.id).unwrap();
    assert_eq!(after.main_session_id.as_deref(), Some(main_c.id.as_str()));
    assert_eq!(
        after.active_session_id.as_deref(),
        Some(main_c.id.as_str()),
        "reset must activate the fresh Main, not keep a stale archived Main active"
    );
    let old_a = after.sessions.iter().find(|s| s.id == old_main_id).unwrap();
    assert!(old_a.archived);
    let task = after
        .sessions
        .iter()
        .find(|s| s.worker_id.as_deref() == Some("wrk-old-task"))
        .expect("task child preserved");
    assert!(!task.archived);
    assert_eq!(task.title, "修复 MultiTerminals GPUI 聊天页");
    assert_eq!(task.parent_session_id.as_deref(), Some(old_main_conv.as_str()));

    let (main_id, active_id, active_threads) = svc.session_list(&bot.id, false).unwrap();
    assert_eq!(main_id.as_deref(), Some(main_c.id.as_str()));
    assert_eq!(active_id.as_deref(), Some(main_c.id.as_str()));
    assert!(active_threads.iter().any(|s| s.id == main_c.id));
    assert!(active_threads.iter().any(|s| s.worker_id.as_deref() == Some("wrk-old-task")));
    assert!(!active_threads.iter().any(|s| s.id == old_main_id));
    assert!(!active_threads.iter().any(|s| s.id == main_b.id));
    let (_, _, all_threads) = svc.session_list(&bot.id, true).unwrap();
    assert!(all_threads.iter().any(|s| s.id == old_main_id && s.archived));

    // A stable pointer stored as a conversation alias still resolves to the
    // thread record id, and survives reload consistently.
    {
        let mut inner = svc.inner.lock_or_recover();
        let rec = inner.bots.iter_mut().find(|b| b.id == bot.id).unwrap();
        let new_main = rec.sessions.iter_mut().find(|s| s.id == main_c.id).unwrap();
        new_main.session_id = "conv-new-main".into();
        rec.main_session_id = Some("conv-new-main".into());
        svc.persist_registry_locked(&inner).unwrap();
    }
    let in_mem = svc.get_bot(&bot.id).unwrap();
    assert_eq!(in_mem.main_session_id_resolved(), Some(main_c.id.as_str()));
    assert_eq!(in_mem.main_session().map(|s| s.id.as_str()), Some(main_c.id.as_str()));
    let (listed_main, _, _) = svc.session_list(&bot.id, false).unwrap();
    assert_eq!(listed_main.as_deref(), Some(main_c.id.as_str()));

    drop(svc);
    let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let reloaded_bot = reloaded.get_bot(&bot.id).unwrap();
    assert_eq!(reloaded_bot.main_session_id.as_deref(), Some(main_c.id.as_str()));
    assert_eq!(reloaded_bot.main_session_id_resolved(), Some(main_c.id.as_str()));
    assert_eq!(reloaded_bot.active_session_id.as_deref(), Some(main_c.id.as_str()));
    let (reloaded_main, _, reloaded_active) = reloaded.session_list(&bot.id, false).unwrap();
    assert_eq!(reloaded_main.as_deref(), Some(main_c.id.as_str()));
    assert!(!reloaded_active.iter().any(|s| s.id == old_main_id));
    let (_, _, reloaded_all) = reloaded.session_list(&bot.id, true).unwrap();
    assert!(reloaded_all.iter().any(|s| s.id == old_main_id && s.archived));
    assert!(reloaded_all.iter().any(|s| s.worker_id.as_deref() == Some("wrk-old-task")));
}

#[test]
fn session_create_in_dir_pins_thread_cwd_and_ignores_blank() {
    let dir = temp_dir("session-create-in-dir");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput { name: "DirBot".to_string(), ..Default::default() })
        .unwrap();

    let pinned = svc
        .session_create_in_dir(&bot.id, Some("Pinned".to_string()), None, Some("C:/work/project".to_string()))
        .unwrap();
    assert_eq!(pinned.cwd.as_deref(), Some("C:/work/project"));
    assert_eq!(pinned.agent, bot.agent);

    let blank = svc
        .session_create_in_dir(&bot.id, Some("Blank".to_string()), None, Some("   ".to_string()))
        .unwrap();
    assert_eq!(blank.cwd, None);

    let _ = std::fs::remove_dir_all(&dir);
}
