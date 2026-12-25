//! Headless chaos tests for the agent host: real mock-agent subprocesses,
//! mid-stream disconnects, approvals held across disconnects, idempotent sends,
//! slow-client isolation, soft drain and idle exit.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use crate::chat_process::ChatEventSink;

use super::chaos_mock_tests::{install_mock_agent, write_mock_config};
use super::chaos_support_tests::{
    assert_contiguous, claude_spec, event_items, fast_host_config, pid_alive, pi_spec, read_pid,
    record_n, seen_exits, seen_ns, seen_records, wait_until, TempDir, TestClient,
};
use super::protocol::Response;
use super::{
    AgentHost, AgentHostConfig, ChatBackend, LaunchEnvelope, RemoteChatBackend, Request,
    SessionLogConfig,
};


#[test]
fn streaming_disconnect_replays_zero_gap_zero_duplicate() {
    install_mock_agent();
    let root = TempDir::new("stream");
    let work = root.path().join("work");
    let data = root.path().join("data");
    let config = json!({"scenario": "stream", "total": 360, "chunk": 60, "pauseMs": 50});
    write_mock_config(&work, config);
    let host = AgentHost::start(&data).unwrap();
    let record = super::protocol::read_discovery(&data).unwrap();
    let mut client = TestClient::connect(&record, super::ClientRole::Controller);
    let opened = client.open(pi_spec("tab-stream", &work));
    assert_eq!(opened["tabId"], "tab-stream");
    client.attach("tab-stream", 0);

    let mut first_seqs = Vec::new();
    let mut wire_ns = Vec::new();
    let mut last_seq = 0;
    let cut_at = 12;
    while first_seqs.len() < cut_at {
        let Some(event) = client.read_event(Duration::from_secs(3)) else {
            break;
        };
        let (items, _) = event_items(event);
        for item in items {
            if item.seq <= last_seq {
                continue;
            }
            last_seq = item.seq;
            first_seqs.push(item.seq);
            if let Some(n) = item.record.as_ref().and_then(record_n) {
                wire_ns.push(n);
            }
        }
    }
    assert!(first_seqs.len() >= cut_at, "expected partial stream before cut");
    drop(client);
    std::thread::sleep(Duration::from_millis(40));

    let mut reconnected = TestClient::connect(&record, super::ClientRole::Controller);
    let attach = reconnected.attach("tab-stream", last_seq);
    assert_eq!(attach["overflow"], false);
    let mut all_seqs = first_seqs.clone();
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    while all_seqs.last().copied().unwrap_or(0) < 361 {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for stream");
        let Some(event) = reconnected.read_event(Duration::from_secs(2)) else {
            continue;
        };
        let (items, _) = event_items(event);
        for item in items {
            if item.seq <= all_seqs.last().copied().unwrap_or(0) {
                continue;
            }
            if item.kind == "wire" {
                if let Some(n) = item.record.as_ref().and_then(record_n) {
                    wire_ns.push(n);
                }
            }
            all_seqs.push(item.seq);
        }
    }
    assert_contiguous(&all_seqs);
    assert_eq!(all_seqs.last().copied(), Some(361), "expected 360 records + exit");
    let expected_ns: Vec<u64> = (1..=360).collect();
    assert_eq!(wire_ns, expected_ns, "wire records lost or duplicated across reconnect");
    host.shutdown();
    host.wait();
}

#[test]
fn remote_backend_auto_reconnects_and_reattaches_from_last_seq() {
    install_mock_agent();
    let root = TempDir::new("remote-stream");
    let work = root.path().join("work");
    let data = root.path().join("data");
    write_mock_config(&work, json!({"scenario": "stream", "total": 240, "chunk": 60, "pauseMs": 50}));
    let host = AgentHost::start(&data).unwrap();
    let backend = RemoteChatBackend::new(data.clone());
    let events = Arc::new(Mutex::new(Vec::<crate::chat_process::ChatRpcEvent>::new()));
    let sink_events = Arc::clone(&events);
    let sink: ChatEventSink = Arc::new(move |event| {
        sink_events.lock().unwrap().push(event);
    });
    let info = backend.open(pi_spec("tab-remote-stream", &work), sink).unwrap();
    assert_eq!(info.tab_id, "tab-remote-stream");
    assert!(wait_until(Duration::from_secs(10), || {
        seen_ns(&events).len() >= 10
    }));
    backend.force_disconnect_for_test();
    assert!(wait_until(Duration::from_secs(10), || {
        seen_ns(&events).len() >= 240 && seen_exits(&events) >= 1
    }));
    let ns = seen_ns(&events);
    assert_eq!(ns, (1..=240).collect::<Vec<u64>>(), "auto reconnect lost or duplicated records");
    let _ = backend.close("tab-remote-stream", "test");
    host.shutdown();
    host.wait();
}


#[test]
fn approval_hold_survives_disconnect_claude_and_pi_overflow() {
    install_mock_agent();
    let root = TempDir::new("approval");
    let claude_work = root.path().join("claude-work");
    let claude_data = root.path().join("claude-data");
    let approval_log = root.path().join("claude-approval.log");
    write_mock_config(
        &claude_work,
        json!({"scenario": "claude_approval", "delayMs": 80, "approvalLog": approval_log}),
    );
    let host = AgentHost::start(&claude_data).unwrap();
    let record = super::protocol::read_discovery(&claude_data).unwrap();
    let mut client = TestClient::connect(&record, super::ClientRole::Controller);
    client.open(claude_spec("tab-claude", &claude_work));
    client.attach("tab-claude", 0);
    client.send_prompt("tab-claude", "claude", "run the command");
    drop(client);
    assert!(wait_until(Duration::from_secs(10), || approval_log.exists()));
    std::thread::sleep(Duration::from_millis(30));

    let mut reconnected = TestClient::connect(&record, super::ClientRole::Controller);
    let attach = reconnected.attach("tab-claude", 0);
    assert_eq!(attach["overflow"], false);
    let mut approval_seq = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while approval_seq.is_none() && std::time::Instant::now() < deadline {
        let Some(event) = reconnected.read_event(Duration::from_millis(500)) else {
            continue;
        };
        let (items, replay) = event_items(event);
        assert!(replay, "approval should arrive via replay");
        for item in items {
            if item.kind == "wire" {
                if let Some(record) = &item.record {
                    if record["type"] == "control_request" {
                        approval_seq = Some(item.seq);
                    }
                }
            }
        }
    }
    let approval_seq = approval_seq.expect("replayed Claude control_request");
    let _ = approval_seq;
    reconnected.send_line(
        "tab-claude",
        json!({"type": "control_response", "response": {"subtype": "success", "request_id": "req-1", "response": {"behavior": "allow"}}}),
        Some("claude-answer"),
    );
    let mut exited = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while !exited && std::time::Instant::now() < deadline {
        let Some(event) = reconnected.read_event(Duration::from_millis(500)) else {
            continue;
        };
        let (items, _) = event_items(event);
        exited = items.iter().any(|item| item.kind == "exit");
    }
    assert!(exited, "mock Claude should finish after the approval response");
    host.shutdown();
    host.wait();

    let pi_work = root.path().join("pi-work");
    let pi_data = root.path().join("pi-data");
    let pi_approval_log = root.path().join("pi-approval.log");
    write_mock_config(
        &pi_work,
        json!({"scenario": "pi_approval", "filler": 6, "approvalLog": pi_approval_log}),
    );
    let pi_host = AgentHost::start_with_config(&pi_data, fast_host_config(2, 1)).unwrap();
    let pi_record = super::protocol::read_discovery(&pi_data).unwrap();
    let mut raw = TestClient::connect(&pi_record, super::ClientRole::Controller);
    raw.open(pi_spec("tab-pi", &pi_work));
    raw.send_prompt("tab-pi", "pi", "ask the user");
    assert!(wait_until(Duration::from_secs(10), || pi_approval_log.exists()));
    std::thread::sleep(Duration::from_millis(80));

    let backend = RemoteChatBackend::new(pi_data.clone());
    let events = Arc::new(Mutex::new(Vec::<crate::chat_process::ChatRpcEvent>::new()));
    let sink_events = Arc::clone(&events);
    let sink: ChatEventSink = Arc::new(move |event| {
        sink_events.lock().unwrap().push(event);
    });
    let attach = backend.attach("tab-pi", 0, sink).unwrap();
    assert_eq!(attach["overflow"], true, "tiny ring/spill must overflow: {attach}");
    assert_eq!(attach["pendingApprovalRecord"]["type"], "extension_ui_request");
    assert_eq!(attach["pendingApprovalSeq"], 1);
    assert!(
        wait_until(Duration::from_secs(10), || {
            seen_records(&events)
                .iter()
                .any(|r| r["type"] == "extension_ui_request" && r["id"] == "ui-1")
        }),
        "overflow fallback must deliver pending approval record"
    );
    backend
        .send("tab-pi", &json!({"type": "extension_ui_response", "id": "ui-1", "value": "A"}).to_string())
        .unwrap();
    assert!(wait_until(Duration::from_secs(10), || seen_exits(&events) >= 1));
    let _ = backend.close("tab-pi", "test");
    let listed = raw.stats();
    assert_eq!(listed["pendingApprovals"], 0);
    pi_host.shutdown();
    pi_host.wait();
}

#[test]
fn duplicate_client_op_id_writes_stdin_once() {
    install_mock_agent();
    let root = TempDir::new("idempotent");
    let work = root.path().join("work");
    let data = root.path().join("data");
    let stdin_log = root.path().join("stdin.log");
    write_mock_config(
        &work,
        json!({"scenario": "idempotent", "stdinLog": stdin_log}),
    );
    let host = AgentHost::start(&data).unwrap();
    let record = super::protocol::read_discovery(&data).unwrap();
    let mut client = super::AgentHostClient::connect(&record, "idem-test", super::ClientRole::Controller)
        .unwrap();
    let envelope = LaunchEnvelope::from_spec(pi_spec("tab-idem", &work));
    let reply = client
        .request(Request::OpenSession {
            rid: 1,
            envelope: Box::new(envelope),
        })
        .unwrap();
    assert!(matches!(reply, Response::Reply { ok: true, .. }));
    let line = json!({"type": "note", "text": "once"}).to_string();
    let first = client
        .request(Request::SendLine {
            rid: 2,
            tab_id: "tab-idem".into(),
            line: line.clone(),
            client_op_id: Some("op-1".into()),
        })
        .unwrap();
    let second = client
        .request(Request::SendLine {
            rid: 3,
            tab_id: "tab-idem".into(),
            line: line.clone(),
            client_op_id: Some("op-1".into()),
        })
        .unwrap();
    assert_eq!(first_result(&first)["duplicate"], false);
    assert_eq!(first_result(&second)["duplicate"], true);
    assert!(wait_until(Duration::from_secs(10), || {
        std::fs::read_to_string(&stdin_log)
            .map(|text| text.lines().count() == 1)
            .unwrap_or(false)
    }));
    std::thread::sleep(Duration::from_millis(80));
    let body = std::fs::read_to_string(&stdin_log).unwrap_or_default();
    assert_eq!(body.lines().count(), 1, "duplicate op id reached mock stdin: {body:?}");
    let third = client
        .request(Request::SendLine {
            rid: 4,
            tab_id: "tab-idem".into(),
            line: json!({"type": "note", "text": "twice"}).to_string(),
            client_op_id: Some("op-2".into()),
        })
        .unwrap();
    assert_eq!(first_result(&third)["duplicate"], false);
    assert!(wait_until(Duration::from_secs(10), || {
        std::fs::read_to_string(&stdin_log)
            .map(|text| text.lines().count() == 2)
            .unwrap_or(false)
    }));
    let _ = client.request(Request::CloseSession {
        rid: 5,
        tab_id: "tab-idem".into(),
        reason: "test".into(),
    });
    let _ = client.request(Request::ShutdownIfIdle { rid: 6 }).unwrap();
    host.wait();
}

fn first_result(response: &Response) -> Value {
    match response {
        Response::Reply { result, ok, .. } => {
            assert!(*ok, "request failed: {response:?}");
            result.clone().unwrap_or(Value::Null)
        }
        other => panic!("expected reply, got {other:?}"),
    }
}

#[test]
fn slow_client_is_kicked_without_blocking_reader() {
    install_mock_agent();
    let root = TempDir::new("flood");
    let work = root.path().join("work");
    let data = root.path().join("data");
    write_mock_config(&work, json!({"scenario": "flood", "total": 700, "pad": 10000}));
    let host = AgentHost::start(&data).unwrap();
    let record = super::protocol::read_discovery(&data).unwrap();

    let mut normal = TestClient::connect(&record, super::ClientRole::Controller);
    normal.open(pi_spec("tab-flood", &work));
    normal.attach("tab-flood", 0);

    let mut slow = TestClient::connect(&record, super::ClientRole::Controller);
    slow.attach("tab-flood", 0);
    slow.shrink_receive_buffer();
    let slow_stream = slow.into_stream();

    normal.send_line("tab-flood", json!({"type": "flood"}), Some("flood-start"));
    let mut seqs = Vec::new();
    let mut ns = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while seqs.len() < 700 {
        assert!(std::time::Instant::now() < deadline, "flood timed out at {}", seqs.len());
        let Some(event) = normal.read_event(Duration::from_secs(2)) else {
            continue;
        };
        let (items, _) = event_items(event);
        for item in items {
            if item.kind == "wire" {
                if let Some(record) = &item.record {
                    if let Some(n) = record_n(record) {
                        seqs.push(item.seq);
                        ns.push(n);
                    }
                }
            }
        }
    }
    assert_contiguous(&seqs);
    assert_eq!(ns, (1..=700).collect::<Vec<u64>>());
    normal.attach("tab-flood", 0);
    let mut replay_seqs = Vec::new();
    let mut chunks = 0usize;
    let replay_deadline = std::time::Instant::now() + Duration::from_secs(3);
    while replay_seqs.len() < 700 && std::time::Instant::now() < replay_deadline {
        let Some(replay_event) = normal.read_event(Duration::from_secs(1)) else {
            break;
        };
        let (items, replay) = event_items(replay_event);
        assert!(replay, "expected replay flag");
        chunks += 1;
        replay_seqs.extend(items.into_iter().map(|item| item.seq));
    }
    assert!(chunks >= 2, "expected replay to be chunked across frames, got {chunks}");
    assert_eq!(replay_seqs.len(), 700, "session buffer lost events under slow-client pressure");
    assert_eq!(replay_seqs, (1..=700).collect::<Vec<u64>>());
    let mut buffer = [0u8; 8192];
    use std::io::Read;
    let mut slow = slow_stream;
    let _ = slow.set_read_timeout(Some(Duration::from_millis(400)));
    let mut got = 0usize;
    loop {
        match slow.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => got += count,
            Err(_) => break,
        }
    }
    assert!(got < 700 * 10000, "slow client should not receive the whole flood");
    assert!(wait_until(Duration::from_secs(10), || {
        let stats = normal.stats();
        stats["clients"].as_u64() == Some(1)
    }), "slow client was not disconnected: {}", normal.stats());
    normal.close("tab-flood");
    host.shutdown();
    host.wait();
}

#[test]
fn soft_drain_waits_for_work_then_exits_clean_and_idle_exit_shuts_down() {
    install_mock_agent();
    let root = TempDir::new("drain");
    let work = root.path().join("work");
    let data = root.path().join("data");
    let pid_log = root.path().join("pid.log");
    let ready_log = root.path().join("ready.log");
    write_mock_config(
        &work,
        json!({"scenario": "soft_drain", "workMs": 350, "pidLog": pid_log, "readyLog": ready_log}),
    );
    let host = AgentHost::start_with_config(
        &data,
        AgentHostConfig {
            idle_exit: Duration::from_secs(5),
            watchdog_interval: Duration::from_millis(20),
            log_config: SessionLogConfig::default(),
            enable_orchestration: false,
            install_orchestration_global: false,
        },
    )
    .unwrap();
    let record = super::protocol::read_discovery(&data).unwrap();
    let mut client = TestClient::connect(&record, super::ClientRole::Controller);
    client.open(pi_spec("tab-drain", &work));
    client.send_prompt("tab-drain", "pi", "do work");
    assert!(wait_until(Duration::from_secs(10), || ready_log.exists()));
    let pid = read_pid(&pid_log);
    assert!(pid > 0, "mock agent did not record its pid");

    let drained = client.soft_drain();
    assert_eq!(drained["draining"], true);
    assert_eq!(drained["exiting"], false, "active work must not be killed by soft drain");
    std::thread::sleep(Duration::from_millis(80));
    assert!(!host.is_shutdown(), "host must stay alive while the turn is active");
    assert!(pid_alive(pid), "soft drain must not kill the running mock agent");

    assert!(
        wait_until(Duration::from_secs(10), || host.is_shutdown()),
        "host should exit after the session became idle"
    );
    host.wait();
    assert!(!super::protocol::discovery_path(&data).exists());
    assert!(
        wait_until(Duration::from_secs(10), || !pid_alive(pid)),
        "mock agent pid {pid} remained alive after host exit"
    );

    let idle_data = root.path().join("idle-data");
    let idle_host = AgentHost::start_with_config(
        &idle_data,
        AgentHostConfig {
            idle_exit: Duration::from_millis(150),
            watchdog_interval: Duration::from_millis(20),
            log_config: SessionLogConfig::default(),
            enable_orchestration: false,
            install_orchestration_global: false,
        },
    )
    .unwrap();
    assert!(super::protocol::discovery_path(&idle_data).exists());
    assert!(
        wait_until(Duration::from_secs(10), || idle_host.is_shutdown()),
        "idle host should exit after the idle threshold"
    );
    idle_host.wait();
    assert!(!super::protocol::discovery_path(&idle_data).exists());
}
