//! Unit tests for Completed/Failed worker idle process reaping & transparent follow-up auto-resume.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::tests::{raw_http, temp_dir, FakeRuntime};
use super::*;
use crate::lock::LockOrRecover;

fn spawn_test_worker(svc: &OrchestrationService, parent: &str, task: &str) -> Value {
    let auth = format!("Bearer {}", svc.token());
    let (st, res) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", parent),
            ("X-MT-Orch-Role", "coordinator"),
        ],
        Some(&json!({ "task": task, "agent": "claude", "title": "Reap test" }).to_string()),
    );
    assert_eq!(st, 200, "spawn failed: {res}");
    res["worker"].clone()
}

fn post_done(svc: &OrchestrationService, worker_id: &str, worker_sess: &str, status: &str) {
    let auth = format!("Bearer {}", svc.token());
    let (st, res) = raw_http(
        svc.addr,
        "POST",
        "/v1/done",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", worker_sess),
            ("X-MT-Worker-Id", worker_id),
            ("X-MT-Orch-Role", "worker"),
        ],
        Some(&json!({ "summary": "finished work", "status": status }).to_string()),
    );
    assert_eq!(st, 200, "done failed: {res}");
}

fn post_send(svc: &OrchestrationService, parent: &str, worker_id: &str, message: &str) -> (u16, Value) {
    let auth = format!("Bearer {}", svc.token());
    raw_http(
        svc.addr,
        "POST",
        "/v1/send",
        &[("Authorization", &auth), ("X-MT-Session-Id", parent)],
        Some(&json!({ "workerId": worker_id, "message": message }).to_string()),
    )
}

#[test]
fn completed_worker_is_reaped_after_idle_delay_keeping_status_and_no_stopped_event() {
    let root = temp_dir("reap-complete");
    let data = temp_dir("reap-complete-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start_with_idle_reap_delay(
        &data,
        Arc::clone(&rt) as Arc<dyn OrchRuntime>,
        Duration::from_millis(40),
    )
    .unwrap();

    let w = spawn_test_worker(&svc, "sess-reap-1", "Run analysis");
    let worker_id = w["id"].as_str().unwrap().to_string();
    let tab_id = w["tabId"].as_str().unwrap().to_string();
    let worker_sess = w["sessionId"].as_str().unwrap().to_string();

    post_done(&svc, &worker_id, &worker_sess, "completed");

    // Wait for the background watchdog to reap after the short idle delay.
    let deadline = Instant::now() + Duration::from_secs(3);
    while rt.stopped.lock_or_recover().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(15));
    }

    let stopped = rt.stopped.lock_or_recover().clone();
    assert_eq!(stopped, vec![(tab_id, "idle-after-complete".to_string())]);

    // Worker status stays Completed, disk history intact, and NO WorkerStopped event emitted.
    let workers = svc.list_workers("sess-reap-1");
    assert_eq!(workers.len(), 1);
    assert_eq!(workers[0].status, WorkerStatus::Completed);
    assert_eq!(workers[0].summary.as_deref(), Some("finished work"));
    assert!(
        !rt.events
            .lock_or_recover()
            .iter()
            .any(|e| matches!(e, OrchEvent::WorkerStopped { .. })),
        "idle reap must not emit WorkerStopped"
    );
    assert!(data.join("orchestration.json").exists());

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn implicit_turn_end_and_failed_worker_also_reap_after_idle_delay() {
    let root = temp_dir("reap-implicit");
    let data = temp_dir("reap-implicit-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start_with_idle_reap_delay(
        &data,
        Arc::clone(&rt) as Arc<dyn OrchRuntime>,
        Duration::from_secs(30),
    )
    .unwrap();

    let w1 = spawn_test_worker(&svc, "sess-imp", "Implicit done task");
    let w2 = spawn_test_worker(&svc, "sess-imp", "Failed task");
    let id1 = w1["id"].as_str().unwrap().to_string();
    let tab1 = w1["tabId"].as_str().unwrap().to_string();
    let id2 = w2["id"].as_str().unwrap().to_string();
    let tab2 = w2["tabId"].as_str().unwrap().to_string();

    svc.on_worker_turn_end(&tab1, "Implicit summary output", false);
    svc.on_worker_turn_end(&tab2, "Build failed", true);

    // Not due yet at +5s.
    assert!(svc.reap_idle_workers(Instant::now() + Duration::from_secs(5)).is_empty());
    assert!(rt.stopped.lock_or_recover().is_empty());

    // Due at +31s: both Completed and Failed processes are reaped deterministically.
    let reaped = svc.reap_idle_workers(Instant::now() + Duration::from_secs(31));
    assert_eq!(reaped.len(), 2);
    assert!(reaped.contains(&id1));
    assert!(reaped.contains(&id2));

    let stopped = rt.stopped.lock_or_recover().clone();
    assert_eq!(stopped.len(), 2);
    assert!(stopped.contains(&(tab1, "idle-after-complete".into())));
    assert!(stopped.contains(&(tab2, "idle-after-complete".into())));

    let workers = svc.list_workers("sess-imp");
    assert_eq!(workers.iter().find(|w| w.id == id1).unwrap().status, WorkerStatus::Completed);
    assert_eq!(workers.iter().find(|w| w.id == id2).unwrap().status, WorkerStatus::Failed);
    assert!(!rt.events.lock_or_recover().iter().any(|e| matches!(e, OrchEvent::WorkerStopped { .. })));

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn send_within_grace_window_cancels_pending_reap_without_respawning() {
    let root = temp_dir("reap-cancel");
    let data = temp_dir("reap-cancel-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start_with_idle_reap_delay(
        &data,
        Arc::clone(&rt) as Arc<dyn OrchRuntime>,
        Duration::from_secs(30),
    )
    .unwrap();

    let w = spawn_test_worker(&svc, "sess-grace", "Initial task");
    let worker_id = w["id"].as_str().unwrap().to_string();
    let worker_sess = w["sessionId"].as_str().unwrap().to_string();
    post_done(&svc, &worker_id, &worker_sess, "completed");

    // Follow-up arrives within the 30s grace window -> delivered directly to the live process.
    let (st, res) = post_send(&svc, "sess-grace", &worker_id, "Quick follow-up");
    assert_eq!(st, 200, "send failed: {res}");
    assert_eq!(res["worker"]["status"], "running");
    assert_eq!(rt.spawned.lock_or_recover().len(), 1, "must reuse live process without respawning");

    // Even after the original 30s deadline passes, the reactivated worker must NOT be reaped.
    assert!(svc.reap_idle_workers(Instant::now() + Duration::from_secs(60)).is_empty());
    assert!(rt.stopped.lock_or_recover().is_empty(), "reactivated worker must not be reaped");
    assert_eq!(svc.list_workers("sess-grace")[0].status, WorkerStatus::Running);

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn send_after_idle_reap_transparently_respawns_with_resume_and_original_session_id() {
    let root = temp_dir("reap-resume");
    let data = temp_dir("reap-resume-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start_with_idle_reap_delay(
        &data,
        Arc::clone(&rt) as Arc<dyn OrchRuntime>,
        Duration::from_secs(30),
    )
    .unwrap();

    let w = spawn_test_worker(&svc, "sess-followup", "Audit module");
    let worker_id = w["id"].as_str().unwrap().to_string();
    let tab_id = w["tabId"].as_str().unwrap().to_string();
    let orig_session_id = w["sessionId"].as_str().unwrap().to_string();

    // Complete and deterministically trigger idle reap.
    post_done(&svc, &worker_id, &orig_session_id, "completed");
    let reaped = svc.reap_idle_workers(Instant::now() + Duration::from_secs(31));
    assert_eq!(reaped, vec![worker_id.clone()]);
    assert_eq!(rt.stopped.lock_or_recover().len(), 1);
    assert_eq!(rt.spawned.lock_or_recover().len(), 1);

    // Send a follow-up after process was reaped -> must transparently respawn with resume=true + same session_id!
    let (st, res) = post_send(&svc, "sess-followup", &worker_id, "Also check error paths.");
    assert_eq!(st, 200, "follow-up send failed: {res}");
    assert_eq!(res["worker"]["status"], "running");
    assert_eq!(res["worker"]["sessionId"], orig_session_id);

    let launches = rt.spawned.lock_or_recover().clone();
    assert_eq!(launches.len(), 2, "expected transparent respawn");
    assert!(!launches[0].resume);
    assert!(launches[1].resume);
    assert_eq!(launches[1].session_id, orig_session_id);
    assert_eq!(launches[1].tab_id, tab_id);
    assert_eq!(launches[1].agent, "claude");

    let prompts = rt.prompts.lock_or_recover().clone();
    assert_eq!(prompts.last().unwrap().2, "Also check error paths.");

    // Also verify follow-up works for a Failed worker after reap via direct `send_to_worker`.
    post_done(&svc, &worker_id, &orig_session_id, "failed");
    assert_eq!(svc.reap_idle_workers(Instant::now() + Duration::from_secs(31)), vec![worker_id.clone()]);
    let resumed = svc.send_to_worker(&worker_id, "Retry with smaller batch").unwrap();
    assert_eq!(resumed.status, WorkerStatus::Running);
    let launches = rt.spawned.lock_or_recover().clone();
    assert_eq!(launches.len(), 3);
    assert!(launches[2].resume);
    assert_eq!(launches[2].session_id, orig_session_id);

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn send_recovers_when_underlying_process_exited_unexpectedly() {
    struct DeadFirstSendRuntime {
        root: PathBuf,
        fail_first_send: AtomicBool,
        spawned: Mutex<Vec<WorkerLaunch>>,
        prompts: Mutex<Vec<(String, String, String)>>,
    }

    impl OrchRuntime for DeadFirstSendRuntime {
        fn allowed_project_roots(&self) -> Vec<PathBuf> { vec![self.root.clone()] }
        fn default_cwd_for_session(&self, _: &str) -> Option<PathBuf> { Some(self.root.clone()) }
        fn default_agent_for_session(&self, _: &str) -> Option<String> { Some("pi".into()) }
        fn parent_session_state(&self, _: &str) -> ParentSessionState { ParentSessionState::TerminalOrOffline }
        fn spawn_worker_process(&self, launch: &WorkerLaunch) -> Result<(), String> {
            self.spawned.lock_or_recover().push(launch.clone());
            Ok(())
        }
        fn send_prompt(&self, tab_id: &str, agent: &str, text: &str) -> Result<(), String> {
            // Let initial spawn prompt succeed; fail the first follow-up send as if the process died.
            if self.prompts.lock_or_recover().len() == 1
                && self.fail_first_send.swap(false, Ordering::SeqCst)
            {
                return Err("This tab has no chat process".into());
            }
            self.prompts.lock_or_recover().push((tab_id.into(), agent.into(), text.into()));
            Ok(())
        }
        fn stop_worker_process(&self, _: &str, _: &str) {}
        fn emit_event(&self, _: OrchEvent) {}
        fn list_models(&self, _: Option<&str>) -> Value { json!({}) }
    }

    let root = temp_dir("reap-dead-fallback");
    let data = temp_dir("reap-dead-fallback-data");
    let rt = Arc::new(DeadFirstSendRuntime {
        root: root.clone(),
        fail_first_send: AtomicBool::new(true),
        spawned: Mutex::new(Vec::new()),
        prompts: Mutex::new(Vec::new()),
    });
    let svc = OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();

    let w = spawn_test_worker(&svc, "sess-dead", "Initial run");
    let worker_id = w["id"].as_str().unwrap().to_string();
    let orig_session_id = w["sessionId"].as_str().unwrap().to_string();
    post_done(&svc, &worker_id, &orig_session_id, "completed");

    // Process not yet marked reaped, but send_prompt reports "This tab has no chat process".
    let (st, res) = post_send(&svc, "sess-dead", &worker_id, "Recover please");
    assert_eq!(st, 200, "unexpected failure: {res}");
    assert_eq!(res["worker"]["status"], "running");

    let launches = rt.spawned.lock_or_recover().clone();
    assert_eq!(launches.len(), 2);
    assert!(launches[1].resume);
    assert_eq!(launches[1].session_id, orig_session_id);
    assert_eq!(rt.prompts.lock_or_recover().last().unwrap().2, "Recover please");

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}
