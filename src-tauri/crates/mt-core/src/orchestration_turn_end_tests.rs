use super::*;

#[test]
fn error_or_empty_zero_output_turn_end_marks_worker_failed_not_implicit_done() {
    let root = temp_dir("imp-err-root");
    let data = temp_dir("imp-err-data");
    let rt = FakeRuntime::new(root.clone());
    rt.set_parent_state(
        "parent-imp-err",
        ParentSessionState::RpcIdle {
            tab_id: "tab-imp-err".into(),
            agent: "pi".into(),
        },
    );
    let svc =
        OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();
    let auth = format!("Bearer {}", svc.token());

    // 1. Worker ends its turn with an API error (e.g. HTTP 400/502).
    let (st, res1) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "parent-imp-err")],
        Some(&json!({ "task": "Run build" }).to_string()),
    );
    assert_eq!(st, 200);
    let tab1 = res1["worker"]["tabId"].as_str().unwrap().to_string();
    svc.on_worker_turn_end(&tab1, "HTTP 502 upstream_stream_incomplete", true);

    let w1 = svc
        .list_workers("parent-imp-err")
        .into_iter()
        .find(|w| w.tab_id == tab1)
        .unwrap();
    assert_eq!(w1.status, WorkerStatus::Failed);
    assert_eq!(w1.stop_reason.as_deref(), Some("error"));
    assert_eq!(
        w1.summary.as_deref(),
        Some("HTTP 502 upstream_stream_incomplete")
    );

    // 2. Worker ends its turn with zero assistant text and zero output tokens.
    svc.on_session_idle("parent-imp-err");
    let (st2, res2) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "parent-imp-err")],
        Some(&json!({ "task": "Run tests" }).to_string()),
    );
    assert_eq!(st2, 200);
    let tab2 = res2["worker"]["tabId"].as_str().unwrap().to_string();
    svc.on_worker_turn_end(&tab2, "", false);

    let w2 = svc
        .list_workers("parent-imp-err")
        .into_iter()
        .find(|w| w.tab_id == tab2)
        .unwrap();
    assert_eq!(w2.status, WorkerStatus::Failed);
    assert_eq!(w2.stop_reason.as_deref(), Some("error"));
    assert!(w2
        .summary
        .as_deref()
        .unwrap_or("")
        .contains("without any assistant output"));

    let prompts: Vec<String> = rt
        .prompts
        .lock_or_recover()
        .iter()
        .filter(|p| p.0 == "tab-imp-err")
        .map(|p| p.2.clone())
        .collect();
    assert_eq!(prompts.len(), 2);
    for p in &prompts {
        assert!(
            !p.contains("completed (implicit on turn end)"),
            "failed worker must never wake as implicit completed: {p}"
        );
        assert!(p.contains("failed"), "expected failed wake prompt: {p}");
    }

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn stop_failed_worker_transitions_to_cancelled_persists_and_emits_worker_stopped() {
    let root = temp_dir("stop-failed-root");
    let data = temp_dir("stop-failed-data");
    let rt = FakeRuntime::new(root.clone());
    let svc =
        OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();
    let auth = format!("Bearer {}", svc.token());

    // 1. Spawn a worker and fail it via error turn end (e.g. API 400/502).
    let (status, body) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "title": "API 502 worker", "task": "Run task", "agent": "pi" }).to_string()),
    );
    assert_eq!(status, 200, "body={body}");
    let wid = body["worker"]["id"].as_str().unwrap().to_string();
    svc.on_worker_turn_end_with_limit(&format!("orch-{wid}"), "502 Bad Gateway", true, false);
    let failed = svc
        .list_workers("p1")
        .into_iter()
        .find(|w| w.id == wid)
        .unwrap();
    assert_eq!(failed.status, WorkerStatus::Failed);

    // 2. Main coordinator stops/dismisses the failed worker via `mt-orch stop --worker <id>`.
    let (stop_status, stop_body) = raw_http(
        svc.addr,
        "POST",
        "/v1/stop",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "workerId": wid }).to_string()),
    );
    assert_eq!(stop_status, 200, "stop_body={stop_body}");
    assert_eq!(stop_body["ok"], true);
    let stopped_arr = stop_body["stopped"].as_array().unwrap();
    assert_eq!(stopped_arr.len(), 1);
    assert_eq!(stopped_arr[0]["id"], wid);
    assert_eq!(stopped_arr[0]["status"], "cancelled");
    assert_eq!(stopped_arr[0]["stopReason"], "cancelled");

    // 3. `WorkerStopped` event must be emitted with Cancelled status so Bot Task sync removes it.
    let events = rt.events.lock_or_recover().clone();
    assert!(events.iter().any(|ev| matches!(
        ev,
        OrchEvent::WorkerStopped { worker }
            if worker.id == wid && worker.status == WorkerStatus::Cancelled
    )));

    // 4. Persisted state on disk must reflect Cancelled (not stale Failed) across restart.
    let persisted = load_persisted_state(&data.join("orchestration.json"));
    let reloaded = persisted.workers.get(&wid).expect("persisted worker");
    assert_eq!(reloaded.status, WorkerStatus::Cancelled);
    assert_eq!(reloaded.stop_reason.as_deref(), Some("cancelled"));

    // 5. Stale manual notices for the dismissed worker must be cleared.
    assert!(svc
        .peek_manual_notices("p1")
        .iter()
        .all(|item| item.worker_id != wid));

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}
