//! Regression tests for C9 bot orphan recovery & restart recovery readiness gating.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use mt_host::lock::LockOrRecover;

use mt_host::host_spi::{
    HostLiveWork, HostSessionState, HostWorkerRecord, HostWorkerStatus,
};
use serde_json::{json, Value};

use crate::recovery::{
    parse_host_workers, probe_agent_host_registry, run_startup_recovery_once_with_query,
    ORPHAN_GRACE_MS, ORPHAN_NOTE,
};
use crate::scheduler::{AutomationExecRequest, AutomationExecResult, AutomationRunner};
use crate::types::{
    BotAutomationRun, BotAutomationRunStatus, BotAutomationTrigger, BotCreateInput,
    BotItemCreateInput, BotItemStatus,
};
use crate::{now_ms, BotsService};

struct NoopRunner;

impl AutomationRunner for NoopRunner {
    fn execute(&self, _req: AutomationExecRequest) -> Result<AutomationExecResult, String> {
        Ok(AutomationExecResult {
            reply_text: "NO_REPLY".into(),
            session_id: None,
            activity: Vec::new(),
            has_transcript: false,
        })
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mt-bots-c9-{tag}-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn idle(_: &str) -> HostSessionState {
    HostSessionState::RpcIdle { tab_id: "tab-1".into(), agent: "claude".into() }
}

fn worker_rec(id: &str, status: HostWorkerStatus, item_id: Option<&str>) -> HostWorkerRecord {
    HostWorkerRecord {
        id: id.to_string(),
        title: id.to_string(),
        status,
        parent_session_id: "parent-1".into(),
        bot_item_id: item_id.map(ToOwned::to_owned),
    }
}

struct Fixture {
    svc: Arc<BotsService>,
    bot_id: String,
    main_session_id: String,
}

fn setup_fixture(tag: &str) -> Fixture {
    let dir = temp_dir(tag);
    let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
    let bot = svc.create_bot(BotCreateInput { name: format!("Bot {tag}"), ..Default::default() }).unwrap();
    Fixture {
        main_session_id: bot.sessions[0].session_id.clone(),
        bot_id: bot.id,
        svc,
    }
}

fn add_working_item(f: &Fixture, title: &str, session_id: &str, now: u64) -> String {
    let item = f
        .svc
        .create_item(BotItemCreateInput {
            bot_id: f.bot_id.clone(),
            session_id: Some(session_id.to_string()),
            title: title.into(),
            description: None,
            status: Some(BotItemStatus::Working),
            priority: None,
            question: None,
            artifacts: None,
            kind: None,
            attachments: None,
        })
        .unwrap();
    let mut inner = f.svc.inner.lock_or_recover();
    let stored = inner.items.iter_mut().find(|i| i.id == item.id).unwrap();
    stored.updated_at = now.saturating_sub(ORPHAN_GRACE_MS + 60_000);
    drop(inner);
    item.id
}

fn add_task_session(f: &Fixture, worker_id: &str, status: &str, parent_session_id: &str) {
    f.svc.sync_worker_session(
        &f.bot_id,
        &mt_host::host_spi::BotWorkerSessionSync {
            worker_id: worker_id.to_string(),
            parent_session_id: parent_session_id.to_string(),
            tab_id: format!("tab-{worker_id}"),
            session_id: format!("conv-{worker_id}"),
            title: format!("Task {worker_id}"),
            agent: "claude".into(),
            cwd: "C:/work".into(),
            status: status.to_string(),
            worktree_path: None,
        },
    );
}

fn add_running_run(f: &Fixture, run_id: &str, item_id: &str, now: u64) {
    let mut inner = f.svc.inner.lock_or_recover();
    inner.runs.push(BotAutomationRun {
        id: run_id.into(),
        automation_id: "auto_1".into(),
        bot_id: f.bot_id.clone(),
        trigger: BotAutomationTrigger::Schedule,
        status: BotAutomationRunStatus::Running,
        started_at: now - 60_000,
        finished_at: None,
        duration_ms: 0,
        summary: None,
        error: None,
        session_id: None,
        item_id: Some(item_id.into()),
        attempts: 1,
        retried_reason: None,
        activity: Vec::new(),
        has_transcript: false,
        kind: None,
        extra: serde_json::Map::new(),
    });
}

#[test]
fn missing_worker_in_known_list_is_not_live_and_orphan_item_recovers() {
    let f = setup_fixture("known-missing");
    let now = now_ms();
    // Stale session cache still says "running", and item is linked to a worker that is
    // no longer in the authoritative worker list.
    add_task_session(&f, "wrk-dead", "running", &f.main_session_id);
    let item_id = add_working_item(&f, "Orphaned worker item", &f.main_session_id, now);
    f.svc.link_worker_to_item(&f.bot_id, &item_id, "wrk-dead", None).unwrap();
    {
        let mut inner = f.svc.inner.lock_or_recover();
        let stored = inner.items.iter_mut().find(|i| i.id == item_id).unwrap();
        stored.updated_at = now.saturating_sub(ORPHAN_GRACE_MS + 60_000);
    }

    let sent = Arc::new(Mutex::new(Vec::<String>::new()));
    let sent_ref = Arc::clone(&sent);
    let send = move |_: &str, _: &str, prompt: &str| -> Result<(), String> {
        sent_ref.lock_or_recover().push(prompt.to_string());
        Ok(())
    };
    // `&[]` is a confirmed worker list that does NOT contain wrk-dead.
    assert_eq!(f.svc.sweep_orphaned_items_with_workers(now, &[], idle, send), 1);
    assert_eq!(sent.lock_or_recover().len(), 1);
    assert!(sent.lock_or_recover()[0].contains(&item_id));
    let item = f.svc.get_item(&item_id).unwrap();
    assert!(item.updates.iter().any(|u| u.text == ORPHAN_NOTE));
}

#[test]
fn unknown_backend_skips_restart_settlement_and_orphan_sweep() {
    let f = setup_fixture("unknown-backend");
    let now = now_ms();
    add_task_session(&f, "wrk-live", "running", &f.main_session_id);
    let item_main = add_working_item(&f, "Main session stale item", &f.main_session_id, now);
    let item_task = add_working_item(&f, "Task item", "conv-wrk-live", now);
    f.svc.link_worker_to_item(&f.bot_id, &item_task, "wrk-live", None).unwrap();
    {
        let mut inner = f.svc.inner.lock_or_recover();
        for item in &mut inner.items {
            if item.id == item_main || item.id == item_task {
                item.updated_at = now.saturating_sub(ORPHAN_GRACE_MS + 60_000);
            }
        }
    }
    add_running_run(&f, "run-live", &item_main, now);

    // Unknown backend (`None`): must not mark Task sessions interrupted or fail runs.
    assert_eq!(f.svc.recover_with_worker_query(now, |_| None), None);
    let bot = f.svc.get_bot(&f.bot_id).unwrap();
    let task_sess = bot.sessions.iter().find(|s| s.worker_id.as_deref() == Some("wrk-live")).unwrap();
    assert_eq!(task_sess.worker_status.as_deref(), Some("running"));
    assert_eq!(
        f.svc.snapshot().runs.iter().find(|r| r.id == "run-live").unwrap().status,
        BotAutomationRunStatus::Running
    );

    // Unknown backend: orphan sweep must send nothing, even for stale main-session items.
    let sent = Arc::new(Mutex::new(Vec::<String>::new()));
    let sent_ref = Arc::clone(&sent);
    let send = move |_: &str, _: &str, prompt: &str| -> Result<(), String> {
        sent_ref.lock_or_recover().push(prompt.to_string());
        Ok(())
    };
    assert_eq!(f.svc.sweep_orphaned_items_with_query(now, |_| None, idle, send), 0);
    assert!(sent.lock_or_recover().is_empty());

    // Public entry points on a test instance also treat unregistered backend as Unknown.
    assert_eq!(f.svc.recover_after_restart(now), 0);
    assert_eq!(f.svc.sweep_orphaned_items(now), 0);
}

#[test]
fn startup_recovery_retries_after_not_ready_and_preserves_live_worker() {
    let f = setup_fixture("startup-defer");
    let now = now_ms();
    add_task_session(&f, "wrk-live", "running", &f.main_session_id);
    add_task_session(&f, "wrk-dead", "running", &f.main_session_id);
    let item_live = add_working_item(&f, "Live worker item", &f.main_session_id, now);
    let item_dead = add_working_item(&f, "Dead worker item", &f.main_session_id, now);
    f.svc.link_worker_to_item(&f.bot_id, &item_live, "wrk-live", None).unwrap();
    f.svc.link_worker_to_item(&f.bot_id, &item_dead, "wrk-dead", None).unwrap();
    {
        let mut inner = f.svc.inner.lock_or_recover();
        for item in &mut inner.items {
            item.updated_at = now.saturating_sub(ORPHAN_GRACE_MS + 60_000);
        }
    }

    let sent = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut startup_recovery_done = false;

    // Simulate scheduler ticks: backend not ready on ticks 1 and 2.
    for tick in 1..=2 {
        let done = run_startup_recovery_once_with_query(
            &f.svc,
            now + tick * 1000,
            |_| None,
            idle,
            |_, _, _| Ok(()),
        );
        assert!(!done, "tick {tick} must defer startup recovery while backend unknown");
        startup_recovery_done |= done;
    }
    assert!(!startup_recovery_done);
    assert!(sent.lock_or_recover().is_empty());

    // Tick 3: backend ready; live worker list has wrk-live (bound to item_live), not wrk-dead.
    let item_live_for_query = item_live.clone();
    let ready_query = move |_: &BotsService| {
        Some((
            vec![worker_rec("wrk-live", HostWorkerStatus::Running, Some(&item_live_for_query))],
            HostLiveWork { worker_ids: vec!["wrk-live".into()], automation_run_ids: Vec::new() },
        ))
    };
    let sent_ref = Arc::clone(&sent);
    let done = run_startup_recovery_once_with_query(
        &f.svc,
        now + 3_000,
        ready_query,
        idle,
        move |_, _, prompt: &str| -> Result<(), String> {
            sent_ref.lock_or_recover().push(prompt.to_string());
            Ok(())
        },
    );
    assert!(done, "startup recovery must run once backend becomes ready");
    startup_recovery_done = true;
    assert!(startup_recovery_done);

    let bot = f.svc.get_bot(&f.bot_id).unwrap();
    let live_sess = bot.sessions.iter().find(|s| s.worker_id.as_deref() == Some("wrk-live")).unwrap();
    assert_eq!(live_sess.worker_status.as_deref(), Some("running"), "live worker must never be marked interrupted");
    let dead_sess = bot.sessions.iter().find(|s| s.worker_id.as_deref() == Some("wrk-dead")).unwrap();
    assert_eq!(dead_sess.worker_status.as_deref(), Some("interrupted"));

    let prompts = sent.lock_or_recover();
    assert_eq!(prompts.len(), 1, "only the dead worker's item should be woken: {prompts:?}");
    assert!(prompts[0].contains(&item_dead));
    assert!(!prompts[0].contains(&item_live), "live worker's item must not be double-woken");
    drop(prompts);

    let item_live_after = f.svc.get_item(&item_live).unwrap();
    assert!(!item_live_after.updates.iter().any(|u| u.text == ORPHAN_NOTE));

    // Next sweep once done: note latches, nothing re-woken.
    assert_eq!(
        f.svc.sweep_orphaned_items_with_query(
            now + 4_000,
            |_| Some((vec![worker_rec("wrk-live", HostWorkerStatus::Running, Some("dummy"))], HostLiveWork::default())),
            idle,
            |_, _, _| Ok(()),
        ),
        0
    );
}

fn read_line(stream: &mut BufReader<TcpStream>) -> Value {
    let mut line = String::new();
    stream.read_line(&mut line).unwrap();
    serde_json::from_str(line.trim()).unwrap()
}

fn write_json(stream: &mut TcpStream, v: &Value) {
    let mut bytes = serde_json::to_vec(v).unwrap();
    bytes.push(b'\n');
    stream.write_all(&bytes).unwrap();
    stream.flush().unwrap();
}

fn write_discovery(dir: &Path, addr: std::net::SocketAddr) {
    std::fs::write(
        dir.join("agent-host.json"),
        serde_json::to_vec_pretty(&json!({
            "protocol": 2,
            "min_compatible_protocol": 2,
            "app_version": "0.0.0",
            "addr": addr.to_string(),
            "token": "probe-secret",
            "pid": std::process::id(),
            "host_epoch": 1,
            "draining": false,
            "started_at": "2026-12-25T00:00:00Z",
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn ndjson_probe_reads_authoritative_workers_and_propagates_host_errors() {
    // 1. Healthy agent host mock server.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let hello = read_line(&mut reader);
        assert_eq!(hello["type"], "hello");
        assert_eq!(hello["token"], "probe-secret");
        write_json(&mut stream, &json!({
            "type": "ready", "protocol": 2, "appVersion": "0.0.0", "pid": 1, "hostEpoch": 1, "draining": false,
        }));
        let list_req = read_line(&mut reader);
        assert_eq!(list_req["op"], "orch");
        assert_eq!(list_req["orchOp"], "list_workers");
        write_json(&mut stream, &json!({
            "type": "reply", "rid": list_req["rid"], "ok": true,
            "result": [
                { "id": "wrk-a", "title": "A", "status": "waiting_answer", "parentSessionId": "p1", "botItemId": "item-a" },
                { "id": "wrk-b", "title": "B", "status": "completed", "parentSessionId": "p1", "botItemId": null }
            ]
        }));
        let stats_req = read_line(&mut reader);
        assert_eq!(stats_req["op"], "stats");
        write_json(&mut stream, &json!({
            "type": "reply", "rid": stats_req["rid"], "ok": true,
            "result": { "liveWorkerIds": ["wrk-a"], "liveAutomationRunIds": ["run-7"] }
        }));
    });

    let dir = temp_dir("ndjson-ok");
    write_discovery(&dir, addr);
    let (workers, live) = probe_agent_host_registry(&dir).unwrap().expect("ready host");
    server.join().unwrap();

    assert_eq!(workers.len(), 2);
    assert_eq!(workers[0].id, "wrk-a");
    assert_eq!(workers[0].status, HostWorkerStatus::WaitingAnswer);
    assert_eq!(workers[0].bot_item_id.as_deref(), Some("item-a"));
    assert_eq!(workers[1].status, HostWorkerStatus::Completed);
    assert_eq!(live.worker_ids, vec!["wrk-a".to_string()]);
    assert_eq!(live.automation_run_ids, vec!["run-7".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);

    // 2. Agent host reachable but orchestration not running yet: must return Err (Unknown), NOT empty Vec.
    let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let server2 = thread::spawn(move || {
        let (mut stream, _) = listener2.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let _hello = read_line(&mut reader);
        write_json(&mut stream, &json!({
            "type": "ready", "protocol": 2, "appVersion": "0.0.0", "pid": 1, "hostEpoch": 1, "draining": false,
        }));
        let list_req = read_line(&mut reader);
        write_json(&mut stream, &json!({
            "type": "reply", "rid": list_req["rid"], "ok": false,
            "error": "orchestration service is not running in this host"
        }));
    });
    let dir2 = temp_dir("ndjson-not-ready");
    write_discovery(&dir2, addr2);
    let res = probe_agent_host_registry(&dir2);
    server2.join().unwrap();
    assert!(res.is_err(), "host-side orchestration not running must be Unknown (Err), got {res:?}");
    let _ = std::fs::remove_dir_all(&dir2);
}

#[test]
fn parse_host_workers_rejects_malformed_payload_instead_of_treating_as_empty() {
    assert!(parse_host_workers(&Value::Null).is_err());
    assert!(parse_host_workers(&json!({ "workers": [] })).is_err());
    assert!(parse_host_workers(&json!([{ "title": "no id" }])).is_err());
    let parsed = parse_host_workers(&json!([])).unwrap();
    assert!(parsed.is_empty());
}
