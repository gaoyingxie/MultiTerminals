//! Regression tests for agent-host lifecycle, wire limits, idempotency,
//! fallback routing, reattach recovery, and shutdown child cleanup.

use std::collections::{HashSet, VecDeque};
use std::io::BufReader;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use crate::chat_process::{
    ChatEventSink, ChatProcessInfo, ChatProcessSpec, ChatProcessStatus, ChatProcessSummary,
    ChatRpcEvent, PromptImage,
};

use super::chaos_mock_tests::{install_mock_agent, write_mock_config};
use super::chaos_support_tests::{
    event_items, pi_spec, pid_alive, read_pid, wait_until, TempDir,
};
use super::protocol::{
    self, ClientRole, DiscoveryRecord, HelloRequest, Request, Response, PROTOCOL_VERSION,
};
use crate::lock::LockOrRecover;
use super::remote_types::{CallFailure, RemoteShared, SessionSub};
use super::session_buf::{PreSpawnWatermark, SessionEventLog};
use super::{
    AgentHost, AgentHostConfig, ChatBackend, ChatBackendRouter, RemoteChatBackend,
    SessionLogConfig,
};

fn fast_config() -> AgentHostConfig {
    AgentHostConfig {
        idle_exit: Duration::from_secs(60),
        watchdog_interval: Duration::from_millis(20),
        log_config: SessionLogConfig::default(),
        enable_orchestration: false,
        install_orchestration_global: false,
    }
}

fn client_rid() -> u64 {
    static RID: AtomicU64 = AtomicU64::new(10_000);
    RID.fetch_add(1, Ordering::SeqCst)
}

/// Self-contained raw NDJSON test client with 20 s per-request timeouts (independent
/// of `chaos_support_tests::TestClient` constants so parallel spawn queues never
/// trip a 2 s test timeout, and `read_event` never leaks a short timeout to `request`).
struct RawHostClient {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    queued: VecDeque<Response>,
    next_rid: u64,
}

impl RawHostClient {
    fn connect(record: &DiscoveryRecord) -> Self {
        let addr: SocketAddr = record.addr.parse().unwrap();
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10)).unwrap();
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(20)));
        let mut client = Self {
            reader: BufReader::new(stream.try_clone().unwrap()),
            stream,
            queued: VecDeque::new(),
            next_rid: 1,
        };
        protocol::write_json_line(
            &mut client.stream,
            &Request::Hello(HelloRequest {
                protocol: PROTOCOL_VERSION,
                token: record.token.clone(),
                client_id: format!("raw-lifecycle-{}", std::process::id()),
                role: ClientRole::Controller,
            }),
        )
        .unwrap();
        let line = protocol::read_line_bounded(&mut client.reader, protocol::MAX_LINE_BYTES)
            .unwrap()
            .unwrap();
        assert!(matches!(serde_json::from_str::<Response>(&line).unwrap(), Response::Ready { .. }));
        client
    }

    fn request(&mut self, build: impl FnOnce(u64) -> Request) -> Result<Value, String> {
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(20)));
        let rid = self.next_rid;
        self.next_rid += 1;
        let req = build(rid);
        protocol::write_json_line(&mut self.stream, &req).map_err(|e| e.to_string())?;
        loop {
            let line = protocol::read_line_bounded(&mut self.reader, protocol::MAX_LINE_BYTES)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "connection closed".to_string())?;
            let response: Response = serde_json::from_str(&line).map_err(|e| e.to_string())?;
            match response {
                Response::Reply { rid: got, ok, result, error } if got == rid => {
                    return if ok {
                        Ok(result.unwrap_or(Value::Null))
                    } else {
                        Err(error.unwrap_or_else(|| "request failed".into()))
                    };
                }
                Response::Event { .. } => self.queued.push_back(response),
                _ => {}
            }
        }
    }

    fn open(&mut self, spec: ChatProcessSpec) -> Value {
        self.request(move |rid| Request::OpenSession {
            rid,
            envelope: Box::new(super::LaunchEnvelope::from_spec(spec)),
        })
        .unwrap()
    }

    fn attach(&mut self, tab_id: &str, after_seq: u64) -> Value {
        self.request(|rid| Request::AttachSession {
            rid,
            tab_id: tab_id.to_string(),
            after_seq,
        })
        .unwrap()
    }

    fn send_line(&mut self, tab_id: &str, line: Value, op_id: Option<&str>) -> Value {
        let line = line.to_string();
        let op = op_id.map(str::to_string);
        self.request(move |rid| Request::SendLine {
            rid,
            tab_id: tab_id.to_string(),
            line,
            client_op_id: op,
        })
        .unwrap()
    }

    fn stats(&mut self) -> Value {
        self.request(|rid| Request::Stats { rid }).unwrap()
    }

    fn close(&mut self, tab_id: &str) {
        let _ = self.request(|rid| Request::CloseSession {
            rid,
            tab_id: tab_id.to_string(),
            reason: "test".into(),
        });
    }

    fn read_event(&mut self, timeout: Duration) -> Option<Response> {
        if let Some(event) = self.queued.pop_front() {
            return Some(event);
        }
        let _ = self.stream.set_read_timeout(Some(timeout));
        let line = protocol::read_line_bounded(&mut self.reader, protocol::MAX_LINE_BYTES).ok()?;
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(20)));
        serde_json::from_str::<Response>(&line?).ok()
    }
}

// ----------------------------------------------------------------- A1: orphan / draining / child cleanup

#[test]
fn a1_superseded_host_exits_closes_idle_children_and_leaves_new_discovery_and_spill() {
    install_mock_agent();
    let root = TempDir::new("a1-supersede");
    let work = root.path().join("work");
    let data = root.path().join("data");
    let pid_log = work.join("pid.log");
    write_mock_config(
        &work,
        json!({"scenario": "idempotent", "stdinLog": work.join("stdin.log"), "pidLog": pid_log}),
    );
    let host = AgentHost::start_with_config(&data, fast_config()).unwrap();
    let record = protocol::read_discovery(&data).unwrap();

    let mut client = RawHostClient::connect(&record);
    client.open(pi_spec("tab-a1-orphan", &work));
    assert!(wait_until(Duration::from_secs(10), || pid_log.exists()));
    let child_pid = read_pid(&pid_log);
    assert!(pid_alive(child_pid), "mock child must be running before takeover");

    // A marker belonging to the replacement host's spill directory must survive
    // the old host's exit (sweep_spill_dir must not wipe it on orphan exit).
    let spill_dir = data.join("chat-spill");
    std::fs::create_dir_all(&spill_dir).unwrap();
    let sentinel = spill_dir.join("replacement-host-session.jsonl");
    std::fs::write(&sentinel, b"{\"seq\":1}\n").unwrap();

    let fake_new_pid = std::process::id().saturating_add(200_000);
    assert_ne!(fake_new_pid, record.pid);
    let mut new_record = record.clone();
    new_record.pid = fake_new_pid;
    new_record.host_epoch = record.host_epoch.saturating_add(10_000);
    new_record.addr = "127.0.0.1:1".to_string();
    protocol::write_discovery(&data, &new_record).unwrap();

    assert!(
        wait_until(Duration::from_secs(10), || host.is_shutdown()),
        "superseded host must observe discovery ownership change and shut down"
    );
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        host.wait();
        let _ = done_tx.send(());
    });
    done_rx
        .recv_timeout(Duration::from_secs(15))
        .expect("superseded host wait() must finish within bounded time");

    assert!(
        !pid_alive(child_pid),
        "idle child process {child_pid} must be closed when host exits"
    );
    let after = protocol::read_discovery(&data)
        .expect("new host's discovery record must NOT be deleted by old host");
    assert_eq!(after.pid, fake_new_pid, "discovery still belongs to new host");
    assert!(sentinel.exists(), "new host's spill files must not be swept by orphan");
}

#[test]
fn a1_discovery_draining_true_exits_host_and_closes_idle_pi_processes() {
    install_mock_agent();
    let root = TempDir::new("a1-drain-file");
    let work = root.path().join("work");
    let data = root.path().join("data");
    let pid_log = work.join("pid.log");
    write_mock_config(
        &work,
        json!({"scenario": "idempotent", "stdinLog": work.join("stdin.log"), "pidLog": pid_log}),
    );
    let host = AgentHost::start_with_config(&data, fast_config()).unwrap();
    let record = protocol::read_discovery(&data).unwrap();
    let mut client = RawHostClient::connect(&record);
    client.open(pi_spec("tab-a1-drain", &work));
    assert!(wait_until(Duration::from_secs(10), || pid_log.exists()));
    let child_pid = read_pid(&pid_log);

    // Verify the child is live and idle (no active turn), proving the drain path
    // does not require live == 0.
    assert!(wait_until(Duration::from_secs(10), || {
        client.stats()["liveSessions"].as_u64() == Some(1)
    }));
    let stats = client.stats();
    assert_eq!(stats["activeTurns"].as_u64(), Some(0), "session must be idle: {stats}");

    let mut marked = protocol::read_discovery(&data).unwrap();
    marked.draining = true;
    protocol::write_discovery(&data, &marked).unwrap();

    assert!(
        wait_until(Duration::from_secs(10), || host.is_shutdown()),
        "draining discovery record must shut down host even with idle pi process"
    );
    host.wait();
    assert!(wait_until(Duration::from_secs(10), || !pid_alive(child_pid)), "idle child {child_pid} must die");
    assert!(!protocol::discovery_path(&data).exists(), "owned discovery removed on exit");
}

#[cfg(windows)]
#[test]
fn a1_retire_legacy_host_speaks_protocol1_and_drains_and_marks_discovery() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // A real live pid that is not this host, to exercise pid_alive without spawning
    // a replacement host.
    let mut sleeper = std::process::Command::new("cmd")
        .args(["/c", "ping -n 30 127.0.0.1"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = sleeper.id();

    let root = TempDir::new("a1-retire-legacy");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let token = "cd".repeat(32);
    let record = DiscoveryRecord {
        protocol: 1,
        min_compatible_protocol: 1,
        app_version: "0.9.0-old".to_string(),
        addr: addr.to_string(),
        token: token.clone(),
        pid,
        host_epoch: 111,
        draining: false,
        started_at: "2026-01-01T00:00:00.000Z".to_string(),
    };
    protocol::write_discovery(root.path(), &record).unwrap();

    let saw_protocol1_hello = Arc::new(AtomicBool::new(false));
    let saw_soft_drain = Arc::new(AtomicBool::new(false));
    let raw_lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let server = {
        let saw_hello = Arc::clone(&saw_protocol1_hello);
        let saw_drain = Arc::clone(&saw_soft_drain);
        let raw_lines_outer = Arc::clone(&raw_lines);
        let stop = Arc::clone(&stop);
        thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let token = token.clone();
                let saw_hello = Arc::clone(&saw_hello);
                let saw_drain = Arc::clone(&saw_drain);
                let raw_lines = Arc::clone(&raw_lines_outer);
                thread::spawn(move || {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    let Ok(half) = stream.try_clone() else { return; };
                    let mut reader = BufReader::new(half);
                    loop {
                        let line = match protocol::read_line_bounded(
                            &mut reader,
                            protocol::MAX_LINE_BYTES,
                        ) {
                            Ok(Some(line)) => line,
                            _ => return,
                        };
                        raw_lines.lock().unwrap().push(line.clone());
                        let value: Value = match serde_json::from_str(&line) {
                            Ok(value) => value,
                            Err(_) => return,
                        };
                        if value["type"] == "hello" {
                            if value["protocol"].as_u64() == Some(1)
                                && value["token"].as_str() == Some(token.as_str())
                            {
                                saw_hello.store(true, Ordering::SeqCst);
                                let _ = protocol::write_json_line(
                                    &mut stream,
                                    &Response::ready(1, "0.9.0-old", pid, 111, false),
                                );
                            } else {
                                return;
                            }
                            continue;
                        }
                        let op = value["op"].as_str().unwrap_or("");
                        let rid = value["rid"].as_u64().unwrap_or(1);
                        if op == "soft_drain" {
                            saw_drain.store(true, Ordering::SeqCst);
                            let _ = protocol::write_json_line(
                                &mut stream,
                                &Response::ok(rid, json!({
                                    "draining": true, "exiting": false,
                                    "activeSessions": 1, "liveSessions": 1, "pendingApprovals": 0
                                })),
                            );
                        } else if op == "shutdown_if_idle" {
                            let _ = protocol::write_json_line(
                                &mut stream,
                                &Response::ok(rid, json!({
                                    "shuttingDown": false,
                                    "liveSessions": 1, "activeTurns": 1, "pendingApprovals": 0
                                })),
                            );
                        }
                    }
                });
            }
        })
    };

    let drained = super::remote_connect::retire_legacy_host(
        root.path(),
        &record,
        "test-client",
        Duration::from_millis(500),
    );
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    let _ = sleeper.kill();
    let _ = sleeper.wait();

    assert!(drained, "legacy protocol-1 handshake must succeed");
    assert!(saw_protocol1_hello.load(Ordering::SeqCst), "Hello carried protocol 1; lines={:?}", raw_lines.lock().unwrap());
    assert!(saw_soft_drain.load(Ordering::SeqCst), "legacy host received SoftDrain; drained={drained} lines={:?}", raw_lines.lock().unwrap());
    let marked = protocol::read_discovery(root.path()).unwrap();
    assert!(marked.draining, "discovery record marked draining: true");
    assert_eq!(marked.pid, pid, "pid untouched while old host still draining");
}

// ----------------------------------------------------------------- A2: line limit + local failures + seq continuity

#[test]
fn a2_twenty_mb_image_prompt_fits_wire_and_roundtrips() {
    // 20 MB raw image -> ~26.67 MB base64 (well over the old 8 MiB limit).
    let raw_bytes = 20 * 1024 * 1024;
    let base64_len = (raw_bytes / 3) * 4 + 4;
    let data = "A".repeat(base64_len);
    let request = Request::SendPromptImages {
        rid: 77,
        tab_id: "tab-big-image".into(),
        agent: "claude".into(),
        text: "describe this".into(),
        images: vec![PromptImage { data, mime_type: "image/png".into() }],
        client_op_id: Some("op-img".into()),
    };
    let line = protocol::encode_line(&request).expect("20 MB image frame must encode under 64 MiB");
    assert!(line.len() > 8 * 1024 * 1024, "test must exceed old 8 MiB cap");
    assert!(line.len() < protocol::MAX_LINE_BYTES);
    let mut cursor = std::io::Cursor::new(line.into_bytes());
    let decoded = protocol::read_line_bounded(&mut cursor, protocol::MAX_LINE_BYTES)
        .unwrap()
        .unwrap();
    let back: Request = serde_json::from_str(&decoded).unwrap();
    assert_eq!(back, request);
}

#[test]
fn a2_local_oversize_and_timeout_failures_never_kill_shared_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let token = "ab".repeat(32);
    let data = TempDir::new("a2-local-fail");
    let record = DiscoveryRecord {
        protocol: PROTOCOL_VERSION,
        min_compatible_protocol: PROTOCOL_VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        addr: addr.to_string(),
        token: token.clone(),
        pid: std::process::id(),
        host_epoch: 5,
        draining: false,
        started_at: "2026-01-01T00:00:00.000Z".to_string(),
    };
    protocol::write_discovery(data.path(), &record).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let first_ping = Arc::new(AtomicBool::new(true));
    let server = {
        let stop = Arc::clone(&stop);
        let first_ping = Arc::clone(&first_ping);
        thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let first_ping = Arc::clone(&first_ping);
                thread::spawn(move || {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let Ok(half) = stream.try_clone() else { return; };
                    let mut reader = BufReader::new(half);
                    loop {
                        let line = match protocol::read_line_bounded(
                            &mut reader,
                            protocol::MAX_LINE_BYTES,
                        ) {
                            Ok(Some(line)) => line,
                            _ => return,
                        };
                        let Ok(req) = serde_json::from_str::<Request>(&line) else { return; };
                        match req {
                            Request::Hello(_) => {
                                let ready = Response::ready(
                                    PROTOCOL_VERSION,
                                    env!("CARGO_PKG_VERSION"),
                                    std::process::id(),
                                    5,
                                    false,
                                );
                                if protocol::write_json_line(&mut stream, &ready).is_err() {
                                    return;
                                }
                            }
                            Request::Ping { rid } => {
                                if first_ping.swap(false, Ordering::SeqCst) {
                                    // Slow first reply: client times out, then reply arrives late.
                                    thread::sleep(Duration::from_millis(300));
                                }
                                if protocol::write_json_line(
                                    &mut stream,
                                    &Response::ok(rid, json!({"pong": true})),
                                )
                                .is_err()
                                {
                                    return;
                                }
                            }
                            _ => return,
                        }
                    }
                });
            }
        })
    };

    let shared = RemoteShared::new(data.path().to_path_buf(), "a2-client".into());
    shared.connect_host().unwrap();
    let gen1 = shared.alive_conn().unwrap().gen;

    // 1) Local encode failure (> 64 MiB line): rejected locally, socket untouched.
    let huge = "x".repeat(protocol::MAX_LINE_BYTES);
    let err = shared
        .call(|rid| Request::SendLine {
            rid,
            tab_id: "tab-a".into(),
            line: huge.clone(),
            client_op_id: None,
        })
        .unwrap_err();
    assert!(err.contains("frame exceeds"), "{err}");
    assert_eq!(
        shared.alive_conn().map(|c| c.gen),
        Some(gen1),
        "local encode error must NOT kill or reconnect the shared connection"
    );

    // 2) Timeout on one Ping: conn stays alive, late reply to old rid is ignored,
    //    subsequent requests on the SAME connection succeed.
    let conn = shared.alive_conn().unwrap();
    let timed = conn.request(Request::Ping { rid: 424_242 }, Duration::from_millis(60));
    assert!(matches!(timed, Err(CallFailure::Timeout(_))), "expected timeout, got {timed:?}");
    assert_eq!(shared.alive_conn().map(|c| c.gen), Some(gen1));
    thread::sleep(Duration::from_millis(450)); // let late reply arrive and be discarded by rid
    let pong = shared
        .call(|rid| Request::Ping { rid })
        .expect("subsequent ping on same connection must succeed");
    assert_eq!(pong["pong"], true);
    assert_eq!(shared.alive_conn().map(|c| c.gen), Some(gen1));

    shared.shutdown.store(true, Ordering::SeqCst);
    if let Some(conn) = shared.alive_conn() {
        conn.kill();
    }
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
}

#[test]
fn a2_replay_after_spill_corruption_reports_true_ring_oldest_not_one() {
    let dir = TempDir::new("a2-spill-oldest");
    let config = SessionLogConfig {
        ring_max_entries: 4,
        ring_max_bytes: 64 * 1024,
        spill_max_bytes: 4 * 1024 * 1024,
    };
    let mut log = SessionEventLog::new(
        dir.path(),
        "tab-spill-corrupt",
        PreSpawnWatermark::default(),
        config,
    );
    for i in 0..20 {
        log.append_wire(json!({"type": "note", "n": i}));
    }
    assert_eq!(log.latest_seq(), 20);
    assert_eq!(
        log.oldest_available_seq(),
        1,
        "intact spill makes every seq replayable from 1"
    );
    assert!(!log.replay_after(0).overflow);

    // Corrupt spill on disk: replay from 0 can no longer read seq 1..=16.
    std::fs::write(log.spill_path(), b"this is not json\n").unwrap();
    let replay = log.replay_after(0);
    assert!(replay.overflow, "corrupt spill must report overflow");
    assert_eq!(
        replay.oldest_available_seq,
        log.ring_oldest_seq(),
        "overflow oldest_available_seq must be real ring oldest, not 1"
    );
    assert!(replay.oldest_available_seq > 1);
    // from ring_oldest - 1 (i.e. after_seq = ring_oldest - 1) contiguous delta still works
    let ring_oldest = log.ring_oldest_seq();
    let partial = log.replay_after(ring_oldest - 1);
    assert!(!partial.overflow);
    assert_eq!(partial.items.len(), (21 - ring_oldest) as usize);
}

// ----------------------------------------------------------------- A3: client_op_id three-state + timeouts

#[test]
fn a2_attach_overflow_json_reports_oldest_available_seq_above_one() {
    install_mock_agent();
    let root = TempDir::new("a2-attach-oldest");
    let work = root.path().join("work");
    let data = root.path().join("data");
    write_mock_config(&work, json!({"scenario": "idempotent"}));
    let mut config = fast_config();
    config.log_config = SessionLogConfig {
        ring_max_entries: 2,
        ring_max_bytes: 64 * 1024,
        spill_max_bytes: 1, // spill disabled by byte cap -> ring only
    };
    let host = AgentHost::start_with_config(&data, config).unwrap();
    let record = protocol::read_discovery(&data).unwrap();
    let mut client = RawHostClient::connect(&record);
    client.open(pi_spec("tab-a2-oldest", &work));
    // Drive enough wire events through the session to evict early seqs from the 2-entry ring.
    for i in 0..8 {
        client.send_line("tab-a2-oldest", json!({"type":"note","i":i}), None);
    }
    assert!(wait_until(Duration::from_secs(10), || {
        client.stats()["liveSessions"].as_u64() == Some(1)
    }));
    // Attach from seq 0 must report overflow and an honest oldestAvailableSeq (> 1)
    // once enough mock_ack records have arrived to evict early entries from the ring.
    let mut latest = 0u64;
    let ready = wait_until(Duration::from_secs(10), || {
        if let Ok(value) = client.request(|rid| Request::AttachSession {
            rid,
            tab_id: "tab-a2-oldest".into(),
            after_seq: u64::MAX,
        }) {
            latest = value["latestSeq"].as_u64().unwrap_or(0);
        }
        latest >= 5
    });
    assert!(ready, "expected session to emit enough records for overflow attach, latest={latest}");
    let value = client
        .request(|rid| Request::AttachSession {
            rid,
            tab_id: "tab-a2-oldest".into(),
            after_seq: 0,
        })
        .unwrap();
    assert_eq!(value["overflow"], true, "tiny ring must overflow: {value}");
    assert!(
        value["oldestAvailableSeq"].as_u64().unwrap_or(1) > 1,
        "overflow attach must not claim oldestAvailableSeq=1: {value}"
    );
    client.close("tab-a2-oldest");
    host.shutdown();
    host.wait();
}

#[test]
fn a3_failed_stdin_write_is_not_marked_duplicate_and_client_timeout_exceeds_stdin_timeout() {
    use super::session_host::STDIN_TIMEOUT;
    let send_timeout = super::remote_client::request_timeout(&Request::SendLine {
        rid: 1,
        tab_id: "t".into(),
        line: String::new(),
        client_op_id: None,
    });
    assert!(send_timeout > STDIN_TIMEOUT, "client stdin timeout {send_timeout:?} must exceed host {STDIN_TIMEOUT:?}");
    let image_timeout = super::remote_client::request_timeout(&Request::SendPromptImages {
        rid: 2,
        tab_id: "t".into(),
        agent: "pi".into(),
        text: String::new(),
        images: Vec::new(),
        client_op_id: None,
    });
    assert!(image_timeout > STDIN_TIMEOUT);

    install_mock_agent();
    let root = TempDir::new("a3-fail-retry");
    let work = root.path().join("work");
    let data = root.path().join("data");
    let stdin_log = work.join("stdin.log");
    write_mock_config(
        &work,
        json!({"scenario": "idempotent", "stdinLog": stdin_log}),
    );
    let host = AgentHost::start_with_config(&data, fast_config()).unwrap();
    let record = protocol::read_discovery(&data).unwrap();
    let mut client = super::AgentHostClient::connect(&record, "a3-client", ClientRole::Controller)
        .unwrap();
    let open = client
        .request(Request::OpenSession {
            rid: client_rid(),
            envelope: Box::new(super::LaunchEnvelope::from_spec(pi_spec("tab-a3", &work))),
        })
        .unwrap();
    assert!(matches!(open, Response::Reply { ok: true, .. }));

    // First attempt with op id "op-reuse" fails inside chat_process (invalid JSON).
    let failed = client
        .request(Request::SendLine {
            rid: client_rid(),
            tab_id: "tab-a3".into(),
            line: "definitely-not-json".into(),
            client_op_id: Some("op-reuse".into()),
        })
        .unwrap();
    assert!(matches!(failed, Response::Reply { ok: false, .. }), "first write must fail: {failed:?}");

    // Retry with the SAME client_op_id must really write (not fake duplicate:true).
    let retried = client
        .request(Request::SendLine {
            rid: client_rid(),
            tab_id: "tab-a3".into(),
            line: json!({"type": "note", "tag": "real-write"}).to_string(),
            client_op_id: Some("op-reuse".into()),
        })
        .unwrap();
    let Response::Reply { ok, result, .. } = retried else {
        panic!("expected reply");
    };
    assert!(ok);
    assert_eq!(result.unwrap_or(Value::Null)["duplicate"], false);

    // Third call with same op id is now a true duplicate of a SUCCEEDED op.
    let dup = client
        .request(Request::SendLine {
            rid: client_rid(),
            tab_id: "tab-a3".into(),
            line: json!({"type": "note", "tag": "should-not-appear"}).to_string(),
            client_op_id: Some("op-reuse".into()),
        })
        .unwrap();
    let Response::Reply { result, .. } = dup else { panic!() };
    assert_eq!(result.unwrap_or(Value::Null)["duplicate"], true);

    assert!(wait_until(Duration::from_secs(10), || {
        std::fs::read_to_string(&stdin_log)
            .map(|body| body.contains("real-write"))
            .unwrap_or(false)
    }));
    thread::sleep(Duration::from_millis(100));
    let body = std::fs::read_to_string(&stdin_log).unwrap_or_default();
    assert_eq!(body.lines().count(), 1, "stdin written once: {body:?}");
    assert!(!body.contains("should-not-appear"));

    let _ = client.request(Request::CloseSession {
        rid: client_rid(),
        tab_id: "tab-a3".into(),
        reason: "test-done".into(),
    });
    host.shutdown();
    host.wait();
}

// ----------------------------------------------------------------- A5: per-tab router fallback + snapshot cache

struct StubServer {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

enum StubReply {
    Ok(Value),
    Err(String),
    Close,
}

impl StubServer {
    fn start<F>(listener: TcpListener, handler: F) -> Self
    where
        F: Fn(&Request) -> StubReply + Send + Sync + 'static,
    {
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_loop = Arc::clone(&stop);
        let handler = Arc::new(handler);
        let handle = thread::spawn(move || {
            let mut workers = Vec::new();
            while !stop_loop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let handler = Arc::clone(&handler);
                        let stop_conn = Arc::clone(&stop_loop);
                        workers.push(thread::spawn(move || {
                            serve_stub_conn(stream, handler, stop_conn);
                        }));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
            for worker in workers {
                let _ = worker.join();
            }
        });
        Self { stop, handle: Some(handle) }
    }
}

impl Drop for StubServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake any accept blocked in nonblocking loop and close client sockets by
        // setting a stop flag; per-connection threads poll stop every 100ms.
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_stub_conn(
    stream: TcpStream,
    handler: Arc<dyn Fn(&Request) -> StubReply + Send + Sync>,
    stop: Arc<AtomicBool>,
) {
    let _ = stream.set_nonblocking(false);
    let Ok(stream_ref) = stream.try_clone() else { return; };
    let mut reader = BufReader::new(stream);
    let mut write_stream = stream_ref;
    let mut buf = Vec::new();
    loop {
        if stop.load(Ordering::SeqCst) {
            let _ = write_stream.shutdown(std::net::Shutdown::Both);
            return;
        }
        let _ = write_stream.set_write_timeout(Some(Duration::from_secs(2)));
        let _ = BufReader::get_ref(&reader).set_read_timeout(Some(Duration::from_millis(100)));
        match super::server_conn::read_frame(&mut reader, &mut buf, protocol::MAX_LINE_BYTES) {
            Ok(super::server_conn::FrameRead::Timeout) => continue,
            Ok(super::server_conn::FrameRead::Line(line)) => {
                let Ok(req) = serde_json::from_str::<Request>(&line) else { return; };
                let reply = if matches!(req, Request::Hello(_)) {
                    StubReply::Ok(Value::Null) // marker: send Ready below
                } else {
                    handler(&req)
                };
                if matches!(req, Request::Hello(_)) {
                    let ready = Response::ready(
                        PROTOCOL_VERSION,
                        env!("CARGO_PKG_VERSION"),
                        std::process::id(),
                        77,
                        false,
                    );
                    if protocol::write_json_line(&mut write_stream, &ready).is_err() {
                        return;
                    }
                    continue;
                }
                let rid = req.rid().unwrap_or(0);
                match reply {
                    StubReply::Ok(value) => {
                        if protocol::write_json_line(&mut write_stream, &Response::ok(rid, value)).is_err() {
                            return;
                        }
                    }
                    StubReply::Err(message) => {
                        if protocol::write_json_line(&mut write_stream, &Response::err(rid, message)).is_err() {
                            return;
                        }
                    }
                    StubReply::Close => {
                        let _ = write_stream.shutdown(std::net::Shutdown::Both);
                        return;
                    }
                }
            }
            Err(_) => return,
        }
    }
}

fn write_stub_discovery(data_dir: &Path, addr: SocketAddr) -> DiscoveryRecord {
    let record = DiscoveryRecord {
        protocol: PROTOCOL_VERSION,
        min_compatible_protocol: PROTOCOL_VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        addr: addr.to_string(),
        token: "ab".repeat(32),
        pid: std::process::id(),
        host_epoch: 77,
        draining: false,
        started_at: "2026-01-01T00:00:00.000Z".to_string(),
    };
    protocol::write_discovery(data_dir, &record).unwrap();
    record
}

#[test]
fn a5_router_host_snapshot_returns_cached_snapshot_and_keeps_remote_on_transient_failure() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let fail = Arc::new(AtomicBool::new(false));
    let fail_flag = Arc::clone(&fail);
    let _server = StubServer::start(listener, move |req| match req {
        Request::ListSessions { .. } => {
            if fail_flag.load(Ordering::SeqCst) {
                StubReply::Err("transient list_sessions hiccup".into())
            } else {
                StubReply::Ok(json!({
                    "hostEpoch": 77,
                    "draining": false,
                    "sessions": [{
                        "tabId": "tab-live-1",
                        "instanceId": "inst-1",
                        "pid": 555,
                        "live": true,
                        "working": false,
                        "latestSeq": 3,
                        "oldestAvailableSeq": 1,
                        "status": {"running": true, "pid": 555}
                    }]
                }))
            }
        }
        _ => StubReply::Ok(json!({})),
    });
    let data = TempDir::new("a5-snap-cache");
    write_stub_discovery(data.path(), addr);

    let router = ChatBackendRouter::with_data_dir(true, data.path().to_path_buf());
    let first = router.host_snapshot().expect("initial snapshot succeeds");
    assert!(first.sessions.contains_key("tab-live-1"));
    assert_eq!(first.host_epoch, 77);

    fail.store(true, Ordering::SeqCst);
    let cached = router
        .host_snapshot()
        .expect("transient failure must return cached snapshot, not empty Ok");
    assert!(cached.sessions.contains_key("tab-live-1"), "cached sessions preserved");
    assert!(router.using_remote(), "transient list failure must NOT disable remote globally");

    router.disconnect();
}

#[test]
fn a5_router_transient_snapshot_failure_without_cache_returns_err_not_fake_empty() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let _server = StubServer::start(listener, |_req| StubReply::Err("list_sessions unavailable".into()));
    let data = TempDir::new("a5-snap-err");
    write_stub_discovery(data.path(), addr);

    let router = ChatBackendRouter::with_data_dir(true, data.path().to_path_buf());
    let err = router.host_snapshot().expect_err("must not fabricate empty Ok snapshot");
    assert!(err.contains("list_sessions unavailable"), "{err}");
    assert!(router.using_remote(), "transient failure keeps remote_active for other tabs");
    router.disconnect();
}

struct RecordingLocalBackend {
    opens: Mutex<Vec<String>>,
    sends: Mutex<Vec<String>>,
    closes: Mutex<Vec<String>>,
}

impl ChatBackend for RecordingLocalBackend {
    fn open(&self, spec: ChatProcessSpec, _on_event: ChatEventSink) -> Result<ChatProcessInfo, String> {
        self.opens.lock().unwrap().push(spec.tab_id.clone());
        Ok(ChatProcessInfo {
            tab_id: spec.tab_id,
            reused: false,
            pid: 777,
            developer_instructions: None,
            thread_id: None,
        })
    }

    fn send(&self, tab_id: &str, _line: &str) -> Result<(), String> {
        self.sends.lock().unwrap().push(tab_id.to_string());
        Ok(())
    }

    fn send_prompt(&self, tab_id: &str, _agent: &str, _text: &str) -> Result<(), String> {
        self.sends.lock().unwrap().push(tab_id.to_string());
        Ok(())
    }

    fn send_prompt_with_images(
        &self,
        tab_id: &str,
        _agent: &str,
        _text: &str,
        _images: &[PromptImage],
    ) -> Result<(), String> {
        self.sends.lock().unwrap().push(tab_id.to_string());
        Ok(())
    }

    fn close(&self, tab_id: &str, _reason: &str) -> Result<(), String> {
        self.closes.lock().unwrap().push(tab_id.to_string());
        Ok(())
    }

    fn is_running(&self, tab_id: &str) -> bool {
        self.opens.lock().unwrap().iter().any(|t| t == tab_id)
    }

    fn status(&self, _tab_id: &str) -> Option<ChatProcessStatus> {
        Some(ChatProcessStatus {
            running: true,
            pid: 777,
            code: None,
            stderr: Vec::new(),
            model: None,
            permission: None,
        })
    }

    fn list(&self) -> Vec<ChatProcessSummary> {
        Vec::new()
    }

    fn shutdown_all(&self) {}
}

#[test]
fn a5_router_open_partial_failure_closes_remote_tab_and_pins_tab_to_local_backend() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let remote_closes = Arc::new(Mutex::new(Vec::<String>::new()));
    let remote_sends = Arc::new(Mutex::new(Vec::<String>::new()));
    let closes_srv = Arc::clone(&remote_closes);
    let sends_srv = Arc::clone(&remote_sends);
    let _server = StubServer::start(listener, move |req| match req {
        Request::OpenSession { envelope, .. } => {
            StubReply::Ok(json!({
                "tabId": envelope.spec.tab_id,
                "instanceId": "inst-host",
                "pid": 4321,
                "reused": false,
                "latestSeq": 0,
                "oldestAvailableSeq": 1,
                "status": {"running": true, "pid": 4321}
            }))
        }
        Request::AttachSession { tab_id, .. } => {
            if tab_id == "tab-fallback" {
                // OpenSession succeeded on host, then attach fails.
                StubReply::Err("attach timed out on host".into())
            } else {
                StubReply::Ok(json!({
                    "tabId": tab_id,
                    "instanceId": "inst-host",
                    "mode": "delta",
                    "overflow": false,
                    "latestSeq": 0,
                    "oldestAvailableSeq": 1,
                    "status": {"running": true, "pid": 4321}
                }))
            }
        }
        Request::CloseSession { tab_id, .. } => {
            closes_srv.lock().unwrap().push(tab_id.clone());
            StubReply::Ok(json!({"closed": true}))
        }
        Request::SendLine { tab_id, .. } => {
            sends_srv.lock().unwrap().push(tab_id.clone());
            StubReply::Ok(json!({"duplicate": false}))
        }
        _ => StubReply::Ok(json!({})),
    });
    let data = TempDir::new("a5-per-tab");
    write_stub_discovery(data.path(), addr);

    let local = Arc::new(RecordingLocalBackend {
        opens: Mutex::new(Vec::new()),
        sends: Mutex::new(Vec::new()),
        closes: Mutex::new(Vec::new()),
    });
    let remote = Arc::new(RemoteChatBackend::new(data.path().to_path_buf()));
    let router = ChatBackendRouter {
        remote: Some(Arc::clone(&remote)),
        in_process: local.clone(),
        remote_active: AtomicBool::new(true),
        local_tabs: Mutex::new(HashSet::new()),
        last_host_snapshot: Mutex::new(None),
    };

    let spec_local = pi_spec("tab-fallback", data.path());
    let info = router.open(spec_local, Arc::new(|_| {})).expect("local fallback open succeeds");
    assert_eq!(info.pid, 777, "returned info comes from local backend");
    assert!(router.using_remote(), "single-session error must NOT flip global remote_active");

    // Remote same tab was cleaned up before local open (both RemoteChatBackend::open's
    // attach-failure cleanup and router's fallback-cleanup are idempotent).
    let closed = remote_closes.lock().unwrap().clone();
    assert!(closed.iter().any(|t| t == "tab-fallback"), "remote CloseSession sent: {closed:?}");

    // Later operations for the fallback tab all go to local, never split to remote.
    router.send("tab-fallback", "{\"type\":\"user\"}").unwrap();
    router.send_prompt("tab-fallback", "pi", "hello").unwrap();
    assert_eq!(router.status("tab-fallback").map(|s| s.pid), Some(777));
    assert!(router.session_instance_id("tab-fallback").is_none());
    assert_eq!(local.sends.lock().unwrap().len(), 2);
    assert!(remote_sends.lock().unwrap().is_empty(), "no send leaked to remote for local tab");

    // A different tab still uses the healthy remote backend.
    let spec_remote = pi_spec("tab-healthy", data.path());
    let remote_info = router.open(spec_remote, Arc::new(|_| {})).expect("remote open ok");
    assert_eq!(remote_info.pid, 4321);
    router.send("tab-healthy", "{\"type\":\"user\"}").unwrap();
    assert_eq!(remote_sends.lock().unwrap().as_slice(), &["tab-healthy".to_string()]);
    assert!(!local.opens.lock().unwrap().iter().any(|t| t == "tab-healthy"));

    router.close("tab-fallback", "done").unwrap();
    assert!(local.closes.lock().unwrap().iter().any(|t| t == "tab-fallback"));
    router.disconnect();
}

// ----------------------------------------------------------------- A6: shutdown exit broadcast & reattach missing session

#[test]
fn a6_session_shutdown_broadcasts_exit_once_to_attached_clients() {
    install_mock_agent();
    let root = TempDir::new("a6-shutdown-exit");
    let work = root.path().join("work");
    let data = root.path().join("data");
    write_mock_config(&work, json!({"scenario": "idempotent", "stdinLog": work.join("in.log")}));
    let host = AgentHost::start_with_config(&data, fast_config()).unwrap();
    let record = protocol::read_discovery(&data).unwrap();

    let mut sub = RawHostClient::connect(&record);
    sub.open(pi_spec("tab-a6-exit", &work));
    sub.attach("tab-a6-exit", 0);
    // Drain any initial events briefly.
    thread::sleep(Duration::from_millis(100));
    while sub.read_event(Duration::from_millis(50)).is_some() {}

    let mut closer = super::AgentHostClient::connect(&record, "a6-closer", ClientRole::Controller)
        .unwrap();
    let closed = closer
        .request(Request::CloseSession {
            rid: 1,
            tab_id: "tab-a6-exit".into(),
            reason: "replaced-by-test".into(),
        })
        .unwrap();
    assert!(matches!(closed, Response::Reply { ok: true, .. }));

    let mut exit_items = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while exit_items.is_empty() && std::time::Instant::now() < deadline {
        if let Some(resp) = sub.read_event(Duration::from_millis(300)) {
            let (items, _replay) = event_items(resp);
            exit_items.extend(items.into_iter().filter(|i| i.kind == "exit"));
        }
    }
    assert_eq!(exit_items.len(), 1, "attached subscriber must receive exactly one exit item");
    assert_eq!(exit_items[0].reason.as_deref(), Some("replaced-by-test"));

    // No duplicate exit follows even though the child process was also killed.
    let mut extra_exits = 0;
    let drain_deadline = std::time::Instant::now() + Duration::from_millis(400);
    while std::time::Instant::now() < drain_deadline {
        if let Some(resp) = sub.read_event(Duration::from_millis(50)) {
            let (items, _replay) = event_items(resp);
            extra_exits += items.iter().filter(|i| i.kind == "exit").count();
        }
    }
    assert_eq!(extra_exits, 0, "exit must not be emitted twice");

    host.shutdown();
    host.wait();
}

#[test]
fn a6_reattach_missing_session_clears_sub_and_emits_exit_without_dropping_conn() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let _server = StubServer::start(listener, move |req| match req {
        Request::AttachSession { tab_id, .. } if tab_id == "tab-gone" => {
            StubReply::Err("This tab has no chat process".into())
        }
        Request::AttachSession { tab_id, .. } => StubReply::Ok(json!({
            "tabId": tab_id,
            "instanceId": "inst-live",
            "mode": "delta",
            "overflow": false,
            "latestSeq": 10,
            "oldestAvailableSeq": 1,
            "status": {"running": true, "pid": 1234}
        })),
        Request::Ping { .. } => StubReply::Ok(json!({"pong": true})),
        _ => StubReply::Ok(json!({})),
    });
    let data = TempDir::new("a6-reattach");
    write_stub_discovery(data.path(), addr);

    let shared = RemoteShared::new(data.path().to_path_buf(), "a6-reattach-client".into());
    shared.connect_host().unwrap();
    let gen = shared.alive_conn().unwrap().gen;

    let gone_events = Arc::new(Mutex::new(Vec::<ChatRpcEvent>::new()));
    {
        let mut state = shared.state.lock_or_recover();
        for (tab, sink, seq) in [
            ("tab-gone", {
                let events = Arc::clone(&gone_events);
                Arc::new(move |e: ChatRpcEvent| events.lock().unwrap().push(e)) as ChatEventSink
            }, 10u64),
            ("tab-alive", Arc::new(|_: ChatRpcEvent| {}) as ChatEventSink, 10u64),
        ] {
            state.sessions.insert(tab.to_string(), SessionSub {
                sink,
                last_seq: seq,
                instance_id: Some("inst-old".into()),
                running: true,
                pid: 1234,
                code: None,
                stderr: Vec::new(),
                model: None,
                permission: None,
            });
        }
    }

    assert!(shared.reattach_sessions(), "all tabs settled (attached or known-gone)");
    assert!(!shared.has_session("tab-gone"), "gone tab removed so has_session is false");
    assert!(shared.has_session("tab-alive"), "live tab subscription preserved");
    assert_eq!(shared.alive_conn().map(|c| c.gen), Some(gen), "connection not killed");

    let events = gone_events.lock().unwrap();
    let saw_exit = events.iter().any(|e| match e {
        ChatRpcEvent::Sequenced { seq, event } => {
            *seq == 11 && matches!(event.as_ref(), ChatRpcEvent::Exit { .. })
        }
        ChatRpcEvent::Exit { .. } => true,
        _ => false,
    });
    assert!(saw_exit, "subscriber sink received exit event, got {events:?}");
    drop(events);

    shared.shutdown.store(true, Ordering::SeqCst);
    if let Some(conn) = shared.alive_conn() {
        conn.kill();
    }
}

#[test]
fn a6_reattach_persistent_transport_failure_is_not_treated_as_healthy() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let _server = StubServer::start(listener, move |req| match req {
        Request::AttachSession { .. } => StubReply::Close,
        _ => StubReply::Ok(json!({})),
    });
    let data = TempDir::new("a6-reattach-transient");
    write_stub_discovery(data.path(), addr);

    let shared = RemoteShared::new(data.path().to_path_buf(), "a6-transient".into());
    shared.connect_host().unwrap();
    {
        let mut state = shared.state.lock_or_recover();
        state.sessions.insert("tab-flaky".to_string(), SessionSub {
            sink: Arc::new(|_| {}),
            last_seq: 0,
            instance_id: Some("inst-x".into()),
            running: true,
            pid: 1234,
            code: None,
            stderr: Vec::new(),
            model: None,
            permission: None,
        });
    }
    assert!(
        !shared.reattach_sessions(),
        "unresolved reattach transport failure must report not-healthy so reconnect loop continues"
    );
    // Cleanup: stop background reconnect thread spawned by handle_disconnect.
    shared.shutdown.store(true, Ordering::SeqCst);
    if let Some(conn) = shared.alive_conn() {
        conn.kill();
    }
}
