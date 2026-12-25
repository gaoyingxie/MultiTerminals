use std::fs;
use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::protocol::{
    self, ClientRole, DiscoveryRecord, HelloRequest, Request, Response, DISCOVERY_FILE,
    MIN_COMPATIBLE_PROTOCOL, PROTOCOL_VERSION,
};
use super::runtime;
use super::server::{self, AgentHost};
use super::{agent_host_enabled_from, chat_backend_for, parse_data_dir};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "mt-agent-host-test-{}-{label}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

// ----------------------------------------------------------------- runtime

#[test]
fn renamed_copy_lands_atomically_as_mt_agent_host_exe() {
    let data = TempDir::new("rename");
    let source = data.path().join("MultiTerminals.exe");
    fs::write(&source, b"binary-payload").unwrap();
    let root = data.path().join("agent-host");

    let runtime = runtime::copy_host_binary(&source, &root, "1.0.6").unwrap();

    assert_eq!(
        runtime.exe.file_name().and_then(|name| name.to_str()),
        Some("mt-agent-host.exe")
    );
    assert_ne!(runtime.exe, source);
    assert!(!runtime
        .exe
        .to_string_lossy()
        .to_ascii_lowercase()
        .contains("multiterminals.exe"));
    let version_dir = runtime.exe.parent().unwrap();
    let dir_name = version_dir.file_name().unwrap().to_string_lossy();
    assert!(dir_name.starts_with("1.0.6-"), "{dir_name}");
    assert_eq!(fs::read(&runtime.exe).unwrap(), b"binary-payload");
    assert!(runtime.is_copied());
    let leftovers: Vec<String> = names_in(version_dir)
        .into_iter()
        .filter(|name| name.ends_with(".part"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn fingerprint_is_eight_hex_chars_and_distinguishes_size_and_mtime() {
    let baseline = runtime::fingerprint(100, 1_700_000_000);
    assert_eq!(baseline.len(), 8);
    assert!(baseline
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
    assert_ne!(baseline, runtime::fingerprint(101, 1_700_000_000));
    assert_ne!(baseline, runtime::fingerprint(100, 1_700_000_001));

    let data = TempDir::new("fingerprint-dirs");
    let source = data.path().join("MultiTerminals.exe");
    let root = data.path().join("agent-host");
    fs::write(&source, b"one").unwrap();
    let first = runtime::copy_host_binary(&source, &root, "1.0.6").unwrap();
    fs::write(&source, b"two-longer").unwrap();
    let second = runtime::copy_host_binary(&source, &root, "1.0.6").unwrap();
    assert_ne!(first.exe.parent(), second.exe.parent());
}

#[test]
fn mark_in_use_writes_pid_and_prune_keeps_live_pid_removes_dead_pid() {
    let data = TempDir::new("prune");
    let source = data.path().join("MultiTerminals.exe");
    fs::write(&source, b"binary").unwrap();
    let root = data.path().join("agent-host-bin");
    let current = runtime::copy_host_binary(&source, &root, "1.0.6").unwrap();
    let current_dir = current.exe.parent().unwrap();
    let current_name = current_dir.file_name().unwrap().to_string_lossy().into_owned();

    current.mark_in_use(std::process::id());
    let record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(current_dir.join("in-use.json")).unwrap())
            .unwrap();
    assert_eq!(record["pid"].as_u64(), Some(u64::from(std::process::id())));

    let live = root.join("0.0.2-live");
    fs::create_dir_all(&live).unwrap();
    fs::write(live.join("mt-agent-host.exe"), b"live").unwrap();
    fs::write(
        live.join("in-use.json"),
        format!("{{\"pid\":{}}}", std::process::id()),
    )
    .unwrap();

    let dead = root.join("0.0.1-dead");
    fs::create_dir_all(&dead).unwrap();
    fs::write(dead.join("mt-agent-host.exe"), b"dead").unwrap();
    fs::write(dead.join("in-use.json"), r#"{"pid":4294967295}"#).unwrap();

    let orphan = root.join("0.0.3-no-record");
    fs::create_dir_all(&orphan).unwrap();

    runtime::prune_root(&root, Some(&current_name));

    assert!(current.exe.exists(), "the current version directory stays");
    assert!(live.exists(), "a copy whose host pid is alive stays");
    assert!(!dead.exists(), "a copy whose host pid exited is removed");
    assert!(orphan.exists(), "a directory with no in-use record is left alone");
}

#[test]
fn development_binaries_are_detected_by_target_profile() {
    assert!(runtime::is_dev_binary(Path::new(
        r"C:\repo\target\debug\deps\mt_core.exe"
    )));
    assert!(runtime::is_dev_binary(Path::new(
        "G:/Projects/MultiTerminals/target/release/multiterminals.exe"
    )));
    assert!(!runtime::is_dev_binary(Path::new(
        r"C:\Program Files\MultiTerminals\MultiTerminals.exe"
    )));
}

// ----------------------------------------------------------------- protocol

#[test]
fn request_and_response_dtos_match_the_ndjson_wire_shape() {
    let hello = Request::Hello(HelloRequest {
        protocol: PROTOCOL_VERSION,
        token: "ab".repeat(32),
        client_id: "ui-19420".to_string(),
        role: ClientRole::Controller,
    });
    let value: serde_json::Value = serde_json::to_value(&hello).unwrap();
    assert_eq!(value["type"], "hello");
    assert_eq!(value["protocol"], 2);
    assert_eq!(value["clientId"], "ui-19420");
    assert_eq!(value["role"], "controller");
    assert_eq!(serde_json::from_value::<Request>(value).unwrap(), hello);

    let ping = Request::Ping { rid: 7 };
    let value: serde_json::Value = serde_json::to_value(&ping).unwrap();
    assert_eq!(value["type"], "req");
    assert_eq!(value["rid"], 7);
    assert_eq!(value["op"], "ping");
    assert_eq!(serde_json::from_value::<Request>(value).unwrap(), ping);

    for (request, op) in [
        (Request::Stats { rid: 8 }, "stats"),
        (Request::ShutdownIfIdle { rid: 9 }, "shutdown_if_idle"),
    ] {
        let value: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["op"], op);
        assert_eq!(serde_json::from_value::<Request>(value).unwrap(), request);
    }

    assert!(serde_json::from_str::<Request>(r#"{"type":"req","rid":1,"op":"bogus"}"#).is_err());
    assert!(serde_json::from_str::<Request>(r#"{"type":"req","rid":1}"#).is_err());

    let ready = Response::ready(1, "1.0.6", 42, 1234, false);
    let value: serde_json::Value = serde_json::to_value(&ready).unwrap();
    assert_eq!(value["type"], "ready");
    assert_eq!(value["appVersion"], "1.0.6");
    assert_eq!(value["hostEpoch"], 1234);
    assert_eq!(serde_json::from_value::<Response>(value).unwrap(), ready);

    let reply = Response::ok(3, serde_json::json!({ "pong": true }));
    let value: serde_json::Value = serde_json::to_value(&reply).unwrap();
    assert_eq!(value["type"], "reply");
    assert_eq!(value["ok"], true);
    assert_eq!(serde_json::from_value::<Response>(value).unwrap(), reply);
}


#[test]
fn protocol_version_is_2_for_bot_launch_context() {
    assert_eq!(PROTOCOL_VERSION, 2);
    assert_eq!(MIN_COMPATIBLE_PROTOCOL, 2);
}
#[test]
fn discovery_file_is_written_atomically_and_identity_guards_removal() {
    let data = TempDir::new("discovery");
    let record = DiscoveryRecord {
        protocol: PROTOCOL_VERSION,
        min_compatible_protocol: MIN_COMPATIBLE_PROTOCOL,
        app_version: "1.0.6".to_string(),
        addr: "127.0.0.1:54321".to_string(),
        token: "ab".repeat(32),
        pid: 1234,
        host_epoch: 1734950000123,
        draining: false,
        started_at: "2026-12-23T18:00:00.000Z".to_string(),
    };
    protocol::write_discovery(data.path(), &record).unwrap();

    let raw = fs::read_to_string(protocol::discovery_path(data.path())).unwrap();
    let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(value["minCompatibleProtocol"], 2);
    assert_eq!(value["appVersion"], "1.0.6");
    assert_eq!(value["hostEpoch"], 1734950000123u64);
    assert_eq!(value["startedAt"], "2026-12-23T18:00:00.000Z");
    assert_eq!(value["draining"], false);
    assert_eq!(protocol::read_discovery(data.path()), Some(record.clone()));
    assert_eq!(names_in(data.path()), vec![DISCOVERY_FILE.to_string()]);

    let mut next = record.clone();
    next.pid = 5678;
    protocol::write_discovery(data.path(), &next).unwrap();
    assert_eq!(protocol::read_discovery(data.path()).unwrap().pid, 5678);
    assert_eq!(names_in(data.path()), vec![DISCOVERY_FILE.to_string()]);

    protocol::remove_discovery_if_owned(data.path(), 1234);
    assert!(protocol::discovery_path(data.path()).exists());
    protocol::remove_discovery_if_owned(data.path(), 5678);
    assert!(!protocol::discovery_path(data.path()).exists());
}

#[test]
fn protocol_1_discovery_is_not_reused_for_live_queries() {
    let data = TempDir::new("protocol-1-live-query");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let record = DiscoveryRecord {
        protocol: 1,
        min_compatible_protocol: 1,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        addr,
        token: "ab".repeat(32),
        pid: std::process::id(),
        host_epoch: 1,
        draining: false,
        started_at: "2026-01-01T00:00:00.000Z".to_string(),
    };
    protocol::write_discovery(data.path(), &record).unwrap();
    let work = super::live_work(data.path());
    assert!(work.worker_ids.is_empty());
    assert!(work.automation_run_ids.is_empty());
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err(), "protocol 1 host must not be contacted");
}

#[test]
fn line_reader_is_bounded_and_trims_line_endings() {
    let mut reader = BufReader::new(&b"hello\r\nworld\n"[..]);
    assert_eq!(
        protocol::read_line_bounded(&mut reader, 64).unwrap(),
        Some("hello".to_string())
    );
    assert_eq!(
        protocol::read_line_bounded(&mut reader, 64).unwrap(),
        Some("world".to_string())
    );
    assert_eq!(protocol::read_line_bounded(&mut reader, 64).unwrap(), None);

    let mut small = BufReader::new(&b"0123456789\n"[..]);
    assert!(protocol::read_line_bounded(&mut small, 4).is_err());
}

#[test]
fn mutex_names_derive_from_data_dir_and_serialize_same_directory() {
    let a = Path::new(r"C:\Users\x\AppData\Roaming\MultiTerminals");
    let b = Path::new("c:/users/x/appdata/roaming/multiterminals/");
    let c = Path::new(r"C:\Users\x\AppData\Local\Temp\fixture");
    let (boot_a, live_a) = protocol::mutex_names(a);
    assert_eq!(
        (boot_a.clone(), live_a.clone()),
        protocol::mutex_names(b)
    );
    assert_ne!(boot_a, protocol::mutex_names(c).0);
    assert_ne!(live_a, protocol::mutex_names(c).1);
    assert!(boot_a.starts_with("Local\\mt-agent-host-boot-"));
    assert!(live_a.starts_with("Local\\mt-agent-host-live-"));
    let boot_hash = boot_a
        .strip_prefix("Local\\mt-agent-host-boot-")
        .unwrap();
    let live_suffix = live_a
        .strip_prefix("Local\\mt-agent-host-live-")
        .unwrap();
    assert_eq!(live_suffix, format!("{boot_hash}-v{PROTOCOL_VERSION}"));
    assert_ne!(live_a, format!("Local\\mt-agent-host-live-{boot_hash}"));
    assert_eq!(boot_hash.len(), 16);
    assert!(boot_hash.bytes().all(|byte| byte.is_ascii_hexdigit()));

    #[cfg(windows)]
    {
        let data = TempDir::new("mutex");
        let first = protocol::acquire_live_mutex(data.path())
            .unwrap()
            .expect("first live claim");
        assert!(protocol::acquire_live_mutex(data.path()).unwrap().is_none());
        let other = TempDir::new("mutex-other");
        assert!(protocol::acquire_live_mutex(other.path())
            .unwrap()
            .is_some());
        let boot = protocol::acquire_boot_mutex(data.path())
            .unwrap()
            .expect("first boot claim");
        assert!(protocol::acquire_boot_mutex(data.path()).unwrap().is_none());
        drop(boot);
        drop(first);
        assert!(protocol::acquire_live_mutex(data.path())
            .unwrap()
            .is_some());
    }
}

#[cfg(windows)]
#[test]
fn protocol_1_host_mutex_does_not_block_v2_host_start() {
    let data = TempDir::new("protocol-1-mutex");
    let (_, live_v2) = protocol::mutex_names(data.path());
    let old_live_name = live_v2
        .strip_suffix(&format!("-v{PROTOCOL_VERSION}"))
        .expect("live mutex name carries the protocol version");
    let old_live = protocol::NamedMutex::try_acquire(old_live_name)
        .unwrap()
        .expect("old protocol live mutex name is available");
    let old_record = DiscoveryRecord {
        protocol: 1,
        min_compatible_protocol: 1,
        app_version: "0.0.0-old".to_string(),
        addr: "127.0.0.1:1".to_string(),
        token: "ab".repeat(32),
        pid: std::process::id(),
        host_epoch: 1,
        draining: false,
        started_at: "2026-01-01T00:00:00.000Z".to_string(),
    };
    protocol::write_discovery(data.path(), &old_record).unwrap();
    let host = AgentHost::start(data.path()).unwrap();
    let record = protocol::read_discovery(data.path()).unwrap();
    assert_eq!(record.protocol, PROTOCOL_VERSION);
    assert_eq!(record.addr, host.addr().to_string());
    assert_ne!(record.addr, old_record.addr);
    drop(old_live);
    host.shutdown();
    host.wait();
}

// ----------------------------------------------------------------- handshake

fn raw_connect(addr: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
}

fn expect_closed_without_reply(addr: SocketAddr, payload: &[u8]) {
    let mut stream = raw_connect(addr);
    stream.write_all(payload).unwrap();
    let mut byte = [0u8; 1];
    match stream.read(&mut byte) {
        Ok(0) => {}
        Ok(count) => panic!(
            "expected connection close without reply, got {count} byte(s): {:?}",
            &byte[..count]
        ),
        Err(error) => panic!("expected clean EOF from rejected connection, got {error}"),
    }
}


#[test]
fn protocol_1_host_ready_is_rejected_by_v2_client() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let read_half = stream.try_clone().unwrap();
        let mut reader = BufReader::new(read_half);
        let hello_line = protocol::read_line_bounded(&mut reader, protocol::MAX_LINE_BYTES)
            .unwrap()
            .unwrap();
        let hello: Request = serde_json::from_str(&hello_line).unwrap();
        match hello {
            Request::Hello(HelloRequest { protocol, .. }) => {
                assert_eq!(protocol, PROTOCOL_VERSION)
            }
            other => panic!("expected hello, got {other:?}"),
        }
        protocol::write_json_line(
            &mut stream,
            &Response::ready(1, env!("CARGO_PKG_VERSION"), 4242, 1, false),
        )
        .unwrap();
    });
    let record = DiscoveryRecord {
        protocol: 1,
        min_compatible_protocol: 1,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        addr: addr.to_string(),
        token: "ab".repeat(32),
        pid: std::process::id(),
        host_epoch: 1,
        draining: false,
        started_at: "2026-01-01T00:00:00.000Z".to_string(),
    };
    let error = match super::AgentHostClient::connect(&record, "ui-v2", ClientRole::Controller) {
        Ok(_) => panic!("protocol 1 host must not be reused"),
        Err(error) => error,
    };
    assert!(error.contains("incompatible protocol 1"), "{error}");
    server.join().unwrap();
}
#[test]
fn loopback_handshake_serves_ping_stats_and_shutdown_if_idle() {
    let data = TempDir::new("handshake");
    let host = AgentHost::start(data.path()).unwrap();
    let record = protocol::read_discovery(data.path()).expect("discovery file written");
    assert_eq!(record.protocol, PROTOCOL_VERSION);
    assert_eq!(record.min_compatible_protocol, MIN_COMPATIBLE_PROTOCOL);
    assert_eq!(record.app_version, env!("CARGO_PKG_VERSION"));
    assert!(record.addr.starts_with("127.0.0.1:"));
    assert_eq!(record.addr, host.addr().to_string());
    assert_eq!(record.token.len(), 64);
    assert!(record.token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(record.token, host.token());
    assert_eq!(record.pid, std::process::id());
    assert!(record.host_epoch > 0);
    assert!(!record.draining);
    assert!(!record.started_at.is_empty());

    let mut client =
        super::AgentHostClient::connect(&record, "ui-test", ClientRole::Controller).unwrap();
    match client.ready() {
        Response::Ready {
            protocol,
            app_version,
            pid,
            host_epoch,
            draining,
        } => {
            assert_eq!(*protocol, PROTOCOL_VERSION);
            assert_eq!(app_version, env!("CARGO_PKG_VERSION"));
            assert_eq!(*pid, std::process::id());
            assert_eq!(*host_epoch, record.host_epoch);
            assert!(!draining);
        }
        other => panic!("expected ready, got {other:?}"),
    }

    match client.ping(1).unwrap() {
        Response::Reply {
            rid,
            ok,
            result,
            error,
        } => {
            assert_eq!(rid, 1);
            assert!(ok);
            assert_eq!(result.unwrap()["pong"], true);
            assert!(error.is_none());
        }
        other => panic!("expected ping reply, got {other:?}"),
    }

    match client.stats(2).unwrap() {
        Response::Reply {
            rid,
            ok,
            result,
            error,
        } => {
            assert_eq!(rid, 2);
            assert!(ok);
            assert!(error.is_none());
            let result = result.unwrap();
            assert_eq!(result["liveSessions"], 0);
            assert_eq!(result["activeTurns"], 0);
            assert_eq!(result["pendingApprovals"], 0);
            assert_eq!(result["draining"], false);
            assert_eq!(result["pid"], std::process::id());
            assert_eq!(result["appVersion"], env!("CARGO_PKG_VERSION"));
        }
        other => panic!("expected stats reply, got {other:?}"),
    }

    let mut observer =
        super::AgentHostClient::connect(&record, "diag-test", ClientRole::Observer).unwrap();
    match observer.shutdown_if_idle(3).unwrap() {
        Response::Reply { ok, error, .. } => {
            assert!(!ok);
            assert!(error.unwrap().contains("forbidden"));
        }
        other => panic!("expected forbidden reply, got {other:?}"),
    }

    match client.shutdown_if_idle(4).unwrap() {
        Response::Reply {
            rid,
            ok,
            result,
            error,
        } => {
            assert_eq!(rid, 4);
            assert!(ok);
            assert!(error.is_none());
            let result = result.unwrap();
            assert_eq!(result["shuttingDown"], true);
            assert_eq!(result["liveSessions"], 0);
            assert_eq!(result["activeTurns"], 0);
        }
        other => panic!("expected shutdown reply, got {other:?}"),
    }

    host.wait();
    assert!(!protocol::discovery_path(data.path()).exists());
}

#[test]
fn shutdown_host_sends_shutdown_all_and_stops_the_host() {
    let data = TempDir::new("shutdown-all");
    let host = AgentHost::start(data.path()).unwrap();
    assert!(protocol::discovery_path(data.path()).exists());
    let outcome = super::shutdown_host(data.path()).expect("live host discovery");
    assert!(outcome.is_ok(), "shutdown_all failed: {outcome:?}");
    host.wait();
    assert!(!protocol::discovery_path(data.path()).exists());
    // With the host gone, the helper reports "no host" instead of spawning one.
    assert!(super::shutdown_host(data.path()).is_none());
}

#[test]
fn wrong_token_and_http_verbs_are_rejected_immediately() {
    let data = TempDir::new("reject");
    let host = AgentHost::start(data.path()).unwrap();
    let record = protocol::read_discovery(data.path()).unwrap();
    let addr: SocketAddr = record.addr.parse().unwrap();

    let wrong = Request::Hello(HelloRequest {
        protocol: PROTOCOL_VERSION,
        token: "0".repeat(64),
        client_id: "intruder".to_string(),
        role: ClientRole::Controller,
    });
    let mut payload = Vec::new();
    protocol::write_json_line(&mut payload, &wrong).unwrap();
    expect_closed_without_reply(addr, &payload);

    expect_closed_without_reply(addr, b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
    expect_closed_without_reply(addr, b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n");
    expect_closed_without_reply(addr, b"not json\n");

    assert!(server::is_http_method_line("GET / HTTP/1.1"));
    assert!(server::is_http_method_line("POST / HTTP/1.1"));
    assert!(server::is_http_method_line("OPTIONS * HTTP/1.1"));
    assert!(!server::is_http_method_line(r#"{"type":"hello"}"#));

    let mut client =
        super::AgentHostClient::connect(&record, "ui-after-rejects", ClientRole::Controller)
            .unwrap();
    assert!(client.ping(1).is_ok());
    let _ = client.shutdown_if_idle(2).unwrap();
    host.wait();
}

#[test]
fn v2_host_rejects_protocol_1_client_hello() {
    let data = TempDir::new("hello-protocol-1");
    let host = AgentHost::start(data.path()).unwrap();
    let record = protocol::read_discovery(data.path()).unwrap();
    let addr: SocketAddr = record.addr.parse().unwrap();
    let hello = Request::Hello(HelloRequest {
        protocol: 1,
        token: record.token.clone(),
        client_id: "old-ui".to_string(),
        role: ClientRole::Controller,
    });
    let mut payload = Vec::new();
    protocol::write_json_line(&mut payload, &hello).unwrap();
    expect_closed_without_reply(addr, &payload);
    let mut client =
        super::AgentHostClient::connect(&record, "new-ui", ClientRole::Controller).unwrap();
    let _ = client.shutdown_if_idle(1).unwrap();
    host.wait();
    assert!(!protocol::discovery_path(data.path()).exists());
}

// ----------------------------------------------------------------- seam/flag

#[test]
fn agent_host_flag_defaults_off_and_in_process_backend_behaviour_is_unchanged() {
    assert!(!agent_host_enabled_from(None));
    assert!(!agent_host_enabled_from(Some("")));
    assert!(!agent_host_enabled_from(Some("0")));
    assert!(!agent_host_enabled_from(Some("false")));
    assert!(agent_host_enabled_from(Some(" 1 ")));

    for enabled in [false, true] {
        let backend = chat_backend_for(enabled);
        let missing = "mt-agent-host-test-missing-tab";
        assert!(!backend.is_running(missing));
        assert!(backend.status(missing).is_none());
        assert_eq!(backend.close(missing, "test"), Ok(()));
        let error = backend
            .send(missing, r#"{"type":"ping"}"#)
            .expect_err("missing tab must report no chat process");
        assert!(error.contains("no chat process"), "{error}");
        assert!(backend
            .list()
            .iter()
            .all(|summary| summary.tab_id != missing));
    }
}

#[test]
fn data_dir_argument_parsing_defaults_to_user_data_dir() {
    let split = vec![
        "--agent-host".to_string(),
        "--data-dir".to_string(),
        r"C:\mt-data".to_string(),
    ];
    assert_eq!(
        parse_data_dir(&split).unwrap(),
        PathBuf::from(r"C:\mt-data")
    );
    let equals = vec![
        "--agent-host".to_string(),
        r"--data-dir=C:\mt-other".to_string(),
    ];
    assert_eq!(
        parse_data_dir(&equals).unwrap(),
        PathBuf::from(r"C:\mt-other")
    );
    assert!(parse_data_dir(&["--agent-host".to_string(), "--data-dir".to_string()]).is_err());
    assert_eq!(
        parse_data_dir(&["--agent-host".to_string()]).unwrap(),
        mt_host::paths::user_data_dir()
    );
}

#[test]
fn requested_flag_env_overrides_settings_and_defaults_off() {
    assert!(!super::agent_host_requested_from(false, None));
    assert!(!super::agent_host_requested_from(false, Some("0")));
    assert!(!super::agent_host_requested_from(true, Some("0")));
    assert!(super::agent_host_requested_from(true, None));
    assert!(super::agent_host_requested_from(false, Some("1")));
    assert!(super::agent_host_requested_from(true, Some(" 1 ")));
}

#[test]
fn smoke_and_headless_only_enable_host_when_forced_by_env() {
    assert!(!super::agent_host_requested_for_launch_from(true, false, true, None));
    assert!(!super::agent_host_requested_for_launch_from(false, true, true, None));
    assert!(!super::agent_host_requested_for_launch_from(false, true, true, Some("0")));
    assert!(super::agent_host_requested_for_launch_from(true, false, false, Some("1")));
    assert!(super::agent_host_requested_for_launch_from(false, true, false, Some(" 1 ")));
    assert!(super::agent_host_requested_for_launch_from(false, false, true, None));
    assert!(!super::agent_host_requested_for_launch_from(false, false, true, Some("0")));
}

#[test]
fn router_falls_back_to_in_process_when_host_discovery_is_unusable() {
    use std::sync::Arc;
    use super::ChatBackend;
    let data = TempDir::new("router-fallback");
    let record = DiscoveryRecord {
        protocol: 999,
        min_compatible_protocol: 999,
        app_version: "0.0.0".to_string(),
        addr: "127.0.0.1:1".to_string(),
        token: "ab".repeat(32),
        pid: std::process::id(),
        host_epoch: 7,
        draining: false,
        started_at: "2026-01-01T00:00:00.000Z".to_string(),
    };
    protocol::write_discovery(data.path(), &record).unwrap();
    let router = super::ChatBackendRouter::with_data_dir(true, data.path().to_path_buf());
    assert!(router.using_remote());
    let error = router
        .host_snapshot()
        .expect_err("an incompatible host must not produce a fabricated empty snapshot");
    assert!(error.contains("incompatible protocol"), "{error}");
    assert!(!router.using_remote());
    assert!(!router.is_remote());
    let spec = crate::chat_process::ChatProcessSpec {
        tab_id: "fallback-tab".to_string(),
        cwd: data.path().display().to_string(),
        agent: Some("definitely-not-an-agent".to_string()),
        permission: None,
        session_file: None,
        session_id: None,
        fork_from: None,
        fresh: Some(true),
        provider: None,
        model: None,
        extra_args: Vec::new(),
        bot_id: None,
    };
    let error = router
        .open(spec, Arc::new(|_| {}))
        .expect_err("invalid agent must be rejected by the in-process fallback");
    assert!(
        error.to_ascii_lowercase().contains("agent") || error.contains("command"),
        "{error}"
    );
}

// ------------------------------------------------- remote launch envelope + host context

static HOOK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct FakeBotHook {
    bot_id: String,
    bot_home: PathBuf,
    claude_path: std::sync::Mutex<Option<PathBuf>>,
}

impl FakeBotHook {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "mt-fake-bot-hook-{}-{label}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self {
            bot_id: "bot_test".into(),
            bot_home: root.join("home"),
            claude_path: std::sync::Mutex::new(None),
        }
    }

    fn last_claude_path(&self) -> Option<PathBuf> {
        self.claude_path.lock().unwrap().clone()
    }
}

impl crate::host_spi::ChatSessionHook for FakeBotHook {
    fn preamble_for_session(&self, owner_id: &str, _: bool) -> Option<String> {
        (owner_id == self.bot_id).then(|| self.bot_preamble())
    }

    fn preamble_for_tab(&self, owner_id: &str, _: &str, _: bool) -> Option<String> {
        (owner_id == self.bot_id).then(|| self.bot_preamble())
    }

    fn env_for_session(&self, owner_id: &str, tab_id: &str) -> Vec<(String, String)> {
        if owner_id != self.bot_id {
            return Vec::new();
        }
        vec![
            ("MT_BOT_ID".into(), self.bot_id.clone()),
            ("MT_BOT_SESSION_ID".into(), tab_id.to_string()),
            ("MT_BOT_SESSION_ROLE".into(), "main".into()),
            ("MT_BOT_HOME".into(), self.bot_home.display().to_string()),
            ("MT_BOT_CMD".into(), "node \"mt-bot.mjs\"".into()),
        ]
    }

    fn cleared_env_keys(&self) -> Vec<String> {
        Vec::new()
    }

    fn resolve_mcp(
        &self,
        owner_id: &str,
        agent: crate::host_spi::ChatAgentKind,
    ) -> Option<crate::host_spi::SessionMcpConfig> {
        if owner_id != self.bot_id {
            return None;
        }
        match agent {
            crate::host_spi::ChatAgentKind::Claude => {
                let path = self.bot_home.join(format!("claude-mcp-{}.json", mt_host::mint_id("cfg")));
                fs::create_dir_all(&self.bot_home).unwrap();
                fs::write(
                    &path,
                    serde_json::to_vec(&serde_json::json!({
                        "mcpServers": {
                            "bot_tool": { "command": "node", "args": ["bot.mjs"] }
                        }
                    }))
                    .unwrap(),
                )
                .unwrap();
                *self.claude_path.lock().unwrap() = Some(path.clone());
                Some(crate::host_spi::SessionMcpConfig {
                    claude_mcp_config_path: Some(path),
                    ..Default::default()
                })
            }
            crate::host_spi::ChatAgentKind::Codex => {
                let mut map = serde_json::Map::new();
                map.insert("mcp_servers.bot_tool.command".into(), serde_json::json!("node"));
                map.insert(
                    "mcp_servers.bot_tool.args".into(),
                    serde_json::json!(["bot.mjs"]),
                );
                Some(crate::host_spi::SessionMcpConfig {
                    codex_mcp_config: map,
                    ..Default::default()
                })
            }
            crate::host_spi::ChatAgentKind::Pi => Some(crate::host_spi::SessionMcpConfig {
                pi_mcp_env: Some((
                    "MT_PI_BOT_TOOLS".into(),
                    r#"[{"name":"bot_tool","command":"node","args":["bot.mjs"]}]"#.into(),
                )),
                ..Default::default()
            }),
        }
    }

    fn resolve_policy_home(&self, owner_id: &str) -> Option<PathBuf> {
        (owner_id == self.bot_id).then(|| self.bot_home.clone())
    }

    fn on_stdout_json(
        &self,
        _: crate::host_spi::ChatAgentKind,
        _: &str,
        _: Option<&str>,
        _: &Value,
    ) -> bool {
        false
    }

    fn on_output_text(
        &self,
        _: crate::host_spi::ChatAgentKind,
        _: &str,
        _: Option<&str>,
        _: &str,
    ) -> bool {
        false
    }

    fn on_turn_success(&self, _: &str) {}
    fn on_turn_end(&self, _: &str) {}
}

impl FakeBotHook {
    fn bot_preamble(&self) -> String {
        format!(
            "## MultiTerminals Bot Identity\nYou are **Test Bot** (id: `{}`).\n\n## SOUL.md\nTest soul\n\n## MEMORY.md\nTest memory\n\n## Main Coordinator Thread Rules\n- Delegate work to Task Threads.\n",
            self.bot_id
        )
    }
}

fn bot_spec(agent: &str, tab_id: &str, cwd: &Path) -> crate::chat_process::ChatProcessSpec {
    let permission = match agent {
        "pi" => None,
        "claude" => Some("acceptEdits".to_string()),
        _ => Some("bypassPermissions".to_string()),
    };
    let session_id = if agent == "claude" {
        "11111111-1111-4111-8111-111111111111".to_string()
    } else {
        format!("{tab_id}-session")
    };
    crate::chat_process::ChatProcessSpec {
        tab_id: tab_id.to_string(),
        cwd: cwd.display().to_string(),
        agent: Some(agent.to_string()),
        permission,
        session_file: None,
        session_id: Some(session_id),
        fork_from: None,
        fresh: Some(true),
        provider: None,
        model: None,
        extra_args: Vec::new(),
        bot_id: Some("bot_test".into()),
    }
}

fn bot_extra_env(bot_id: &str, home: &Path) -> std::collections::BTreeMap<String, String> {
    [
        ("MT_BOT_ID", bot_id.to_string()),
        ("MT_BOT_HOME", home.display().to_string()),
        ("MT_BOT_CMD", "node \"mt-bot.mjs\"".to_string()),
        ("MT_BOT_SESSION_ROLE", "main".to_string()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

fn capture_remote_open_envelope(
    data_dir: &Path,
    spec: crate::chat_process::ChatProcessSpec,
) -> (Value, crate::chat_process::ChatProcessInfo) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let token = "ab".repeat(32);
    let record = DiscoveryRecord {
        protocol: PROTOCOL_VERSION,
        min_compatible_protocol: MIN_COMPATIBLE_PROTOCOL,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        addr,
        token,
        pid: std::process::id(),
        host_epoch: 7,
        draining: false,
        started_at: "2026-01-01T00:00:00.000Z".to_string(),
    };
    protocol::write_discovery(data_dir, &record).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let read_half = stream.try_clone().unwrap();
        let mut reader = BufReader::new(read_half);
        let hello = protocol::read_line_bounded(&mut reader, protocol::MAX_LINE_BYTES)
            .unwrap()
            .unwrap();
        let _: Request = serde_json::from_str(&hello).unwrap();
        protocol::write_json_line(
            &mut stream,
            &Response::ready(
                PROTOCOL_VERSION,
                env!("CARGO_PKG_VERSION"),
                std::process::id(),
                7,
                false,
            ),
        )
        .unwrap();
        let mut captured = None;
        loop {
            let line = match protocol::read_line_bounded(&mut reader, protocol::MAX_LINE_BYTES) {
                Ok(Some(line)) => line,
                _ => break,
            };
            let Ok(request) = serde_json::from_str::<Request>(&line) else {
                break;
            };
            match request {
                Request::OpenSession { rid, envelope } => {
                    captured = Some(serde_json::to_value(&*envelope).unwrap());
                    let tab_id = envelope.spec.tab_id.clone();
                    let result = serde_json::json!({
                        "tabId": tab_id,
                        "instanceId": "inst_fake",
                        "pid": 4321,
                        "reused": false,
                        "latestSeq": 0,
                        "oldestAvailableSeq": 1,
                        "pendingApprovalSeq": null,
                        "pendingApprovalRecord": null,
                        "preSpawnWatermark": null,
                        "status": {
                            "running": true,
                            "pid": 4321,
                            "code": null,
                            "stderr": [],
                            "working": false,
                            "model": null,
                            "permission": null
                        }
                    });
                    protocol::write_json_line(&mut stream, &Response::ok(rid, result)).unwrap();
                }
                Request::AttachSession { rid, tab_id, .. } => {
                    let result = serde_json::json!({
                        "tabId": tab_id,
                        "instanceId": "inst_fake",
                        "mode": "delta",
                        "overflow": false,
                        "replayFromSeq": 1,
                        "latestSeq": 0,
                        "oldestAvailableSeq": 1,
                        "pendingApprovalSeq": null,
                        "pendingApprovalRecord": null,
                        "preSpawnWatermark": null,
                        "status": { "running": true, "pid": 4321 }
                    });
                    protocol::write_json_line(&mut stream, &Response::ok(rid, result)).unwrap();
                }
                _ => {}
            }
        }
        captured
    });
    let backend = super::RemoteChatBackend::new(data_dir.to_path_buf());
    use super::ChatBackend;
    let result = backend.open(spec, Arc::new(|_| {}));
    backend.disconnect();
    let captured = server.join().unwrap().expect("OpenSession envelope captured");
    (captured, result.expect("remote open should succeed"))
}

#[test]
fn launch_envelope_pre_resolves_bot_context_and_mcp_without_asking_prompt() {
    let _guard = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hook = Arc::new(FakeBotHook::new("envelope"));
    crate::host_spi::register_chat_hook(hook.clone());
    let work = std::env::temp_dir().join(format!("mt-envelope-work-{}", std::process::id()));
    fs::create_dir_all(&work).unwrap();

    let claude = crate::chat_process::resolve_launch_envelope(bot_spec(
        "claude",
        "tab-env-claude",
        &work,
    ));
    assert_eq!(claude.spec.bot_id.as_deref(), Some("bot_test"));
    assert_eq!(
        claude.extra_env.get("MT_BOT_ID").map(String::as_str),
        Some("bot_test")
    );
    assert_eq!(
        claude.extra_env.get("MT_BOT_CMD").map(String::as_str),
        Some("node \"mt-bot.mjs\"")
    );
    let prompt = claude
        .system_prompt
        .as_deref()
        .expect("Claude gets text guidance");
    for needle in [
        "## MultiTerminals Bot Identity",
        "## SOUL.md",
        "## MEMORY.md",
        "## Main Coordinator Thread Rules",
        "Inline HTML Visuals",
    ] {
        assert!(prompt.contains(needle), "missing {needle}: {prompt}");
    }
    assert!(!prompt.contains(crate::chat_visuals::asking_prompt()));
    assert!(!prompt.contains("Asking the owner:"));
    let mcp = claude.claude_mcp_json.as_ref().expect("Claude MCP JSON");
    assert_eq!(mcp["mcpServers"]["bot_tool"]["command"], "node");
    assert_eq!(mcp["mcpServers"]["bot_tool"]["args"][0], "bot.mjs");
    let ui_path = hook.last_claude_path().expect("hook wrote Claude MCP file");
    assert!(
        !ui_path.exists(),
        "UI-side temporary Claude MCP file must be removed after serialization"
    );
    let visuals = claude.visuals_dir.as_deref().expect("visuals dir");
    assert!(Path::new(visuals).is_dir(), "visuals dir must exist: {visuals}");

    let codex = crate::chat_process::resolve_launch_envelope(bot_spec(
        "codex",
        "tab-env-codex",
        &work,
    ));
    let codex_mcp = codex.codex_mcp_config.as_ref().expect("Codex MCP overrides");
    assert_eq!(codex_mcp["mcp_servers.bot_tool.command"], "node");
    assert_eq!(codex_mcp["mcp_servers.bot_tool.args"][0], "bot.mjs");
    let codex_prompt = codex.system_prompt.as_deref().expect("Codex guidance");
    assert!(codex_prompt.contains("## Main Coordinator Thread Rules"));
    assert!(!codex_prompt.contains(crate::chat_visuals::asking_prompt()));

    let pi = crate::chat_process::resolve_launch_envelope(bot_spec(
        "pi",
        "tab-env-pi",
        &work,
    ));
    assert_eq!(
        pi.extra_env.get("MT_BOT_SESSION_ROLE").map(String::as_str),
        Some("main")
    );
    assert_eq!(
        pi.extra_env.get("MT_PI_BOT_TOOLS").map(String::as_str),
        Some(r#"[{"name":"bot_tool","command":"node","args":["bot.mjs"]}]"#)
    );
    assert!(pi.visuals_dir.is_some());
    assert!(pi.system_prompt.is_none(), "Pi loads preamble via extension env");

    let mut plain_spec = bot_spec("claude", "tab-env-plain", &work);
    plain_spec.bot_id = None;
    let plain = crate::chat_process::resolve_launch_envelope(plain_spec);
    let plain_prompt = plain.system_prompt.as_deref().expect("plain guidance");
    assert!(plain_prompt.contains(crate::chat_visuals::asking_prompt()));
    assert!(!plain_prompt.contains("## MultiTerminals Bot Identity"));
    assert!(!plain.extra_env.contains_key("MT_BOT_ID"));
}

#[test]
fn remote_chat_backend_open_sends_resolved_bot_launch_envelope() {
    let _guard = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hook = Arc::new(FakeBotHook::new("remote-open"));
    crate::host_spi::register_chat_hook(hook);
    let root = TempDir::new("remote-open-envelope");
    let data = root.path().join("data");
    let work = root.path().join("work");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&work).unwrap();
    let spec = bot_spec("claude", "tab-remote-env", &work);
    let (captured, info) = capture_remote_open_envelope(&data, spec);
    assert_eq!(info.tab_id, "tab-remote-env");
    assert_eq!(captured["spec"]["botId"], "bot_test");
    assert_eq!(captured["extraEnv"]["MT_BOT_ID"], "bot_test");
    assert_eq!(captured["extraEnv"]["MT_BOT_CMD"], "node \"mt-bot.mjs\"");
    let prompt = captured["systemPrompt"].as_str().expect("systemPrompt carried");
    assert!(prompt.contains("## MultiTerminals Bot Identity"));
    assert!(prompt.contains("## Main Coordinator Thread Rules"));
    assert!(!prompt.contains(crate::chat_visuals::asking_prompt()));
    assert_eq!(
        captured["claudeMcpJson"]["mcpServers"]["bot_tool"]["command"],
        "node"
    );
    assert!(captured["visualsDir"].as_str().is_some_and(|s| !s.is_empty()));
}

#[test]
fn session_host_spawn_applies_envelope_env_prompt_and_claude_mcp_with_cleanup() {
    super::chaos_mock_tests::install_mock_agent();
    let root = TempDir::new("session-host-claude");
    let data = root.path().join("data");
    let work = root.path().join("work");
    let argv_log = root.path().join("argv.json");
    let env_log = root.path().join("env.json");
    super::chaos_mock_tests::write_mock_config(
        &work,
        serde_json::json!({
            "argvLog": argv_log,
            "envLog": env_log,
            "envKeys": ["MT_BOT_ID", "MT_BOT_HOME", "MT_BOT_CMD", "MT_CHAT_VISUALS_DIR"]
        }),
    );
    let visuals = root.path().join("visuals");
    fs::create_dir_all(&visuals).unwrap();
    let mcp_json = serde_json::json!({
        "mcpServers": { "bot_tool": { "command": "node", "args": ["bot.mjs"] } }
    });
    let prompt = "BOT PROMPT: ## MultiTerminals Bot Identity ## Main Coordinator Thread Rules";
    let spec = bot_spec(
        "claude",
        &format!("host-claude-{}", std::process::id()),
        &work,
    );
    let envelope = super::LaunchEnvelope {
        spec,
        extra_env: bot_extra_env("bot_host", &root.path().join("bot-home")),
        system_prompt: Some(prompt.to_string()),
        claude_mcp_json: Some(mcp_json.clone()),
        codex_mcp_config: None,
        visuals_dir: Some(visuals.display().to_string()),
        pre_spawn_watermark: None,
    };
    let host = super::session_host::SessionHost::spawn(
        &data,
        &envelope,
        super::SessionLogConfig::default(),
    )
    .unwrap();
    assert!(super::chaos_support_tests::wait_until(
        Duration::from_secs(4),
        || argv_log.exists() && env_log.exists()
    ));
    let argv: Vec<String> = serde_json::from_str(&fs::read_to_string(&argv_log).unwrap()).unwrap();
    let prompt_at = argv
        .iter()
        .position(|arg| arg == "--append-system-prompt")
        .expect("Claude launch has --append-system-prompt");
    assert_eq!(argv[prompt_at + 1], prompt);
    let mcp_at = argv
        .iter()
        .position(|arg| arg == "--mcp-config")
        .expect("Claude launch has --mcp-config");
    let mcp_path = PathBuf::from(&argv[mcp_at + 1]);
    assert!(mcp_path.is_file(), "temporary Claude MCP file missing");
    let on_disk: Value =
        serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(on_disk, mcp_json);
    let env: Value = serde_json::from_str(&fs::read_to_string(&env_log).unwrap()).unwrap();
    assert_eq!(env["MT_BOT_ID"], "bot_host");
    assert_eq!(env["MT_BOT_HOME"], root.path().join("bot-home").display().to_string());
    assert_eq!(env["MT_BOT_CMD"], "node \"mt-bot.mjs\"");
    assert_eq!(env["MT_CHAT_VISUALS_DIR"], visuals.display().to_string());
    host.shutdown("test");
    assert!(
        super::chaos_support_tests::wait_until(Duration::from_secs(3), || !mcp_path.exists()),
        "temporary --mcp-config must be removed when the session exits"
    );
}

#[test]
fn session_host_spawn_applies_envelope_env_and_pi_mcp_payload() {
    super::chaos_mock_tests::install_mock_agent();
    let root = TempDir::new("session-host-pi");
    let data = root.path().join("data");
    let work = root.path().join("work");
    let env_log = root.path().join("env.json");
    super::chaos_mock_tests::write_mock_config(
        &work,
        serde_json::json!({
            "envLog": env_log,
            "envKeys": [
                "MT_BOT_ID",
                "MT_BOT_SESSION_ROLE",
                "MT_BOT_HOME",
                "MT_BOT_CMD",
                "MT_CHAT_VISUALS_DIR",
                "MT_PI_BOT_TOOLS"
            ]
        }),
    );
    let visuals = root.path().join("visuals");
    fs::create_dir_all(&visuals).unwrap();
    let payload = r#"[{"name":"bot_tool","command":"node","args":["bot.mjs"]}]"#.to_string();
    let spec = bot_spec("pi", &format!("host-pi-{}", std::process::id()), &work);
    let mut extra_env = bot_extra_env("bot_host_pi", &root.path().join("bot-home-pi"));
    extra_env.insert("MT_PI_BOT_TOOLS".into(), payload.clone());
    let envelope = super::LaunchEnvelope {
        spec,
        extra_env,
        system_prompt: None,
        claude_mcp_json: None,
        codex_mcp_config: None,
        visuals_dir: Some(visuals.display().to_string()),
        pre_spawn_watermark: None,
    };
    let host = super::session_host::SessionHost::spawn(
        &data,
        &envelope,
        super::SessionLogConfig::default(),
    )
    .unwrap();
    assert!(super::chaos_support_tests::wait_until(
        Duration::from_secs(4),
        || env_log.exists()
    ));
    let env: Value = serde_json::from_str(&fs::read_to_string(&env_log).unwrap()).unwrap();
    assert_eq!(env["MT_BOT_ID"], "bot_host_pi");
    assert_eq!(env["MT_BOT_SESSION_ROLE"], "main");
    assert_eq!(
        env["MT_BOT_HOME"],
        root.path().join("bot-home-pi").display().to_string()
    );
    assert_eq!(env["MT_BOT_CMD"], "node \"mt-bot.mjs\"");
    assert_eq!(env["MT_CHAT_VISUALS_DIR"], visuals.display().to_string());
    assert_eq!(env["MT_PI_BOT_TOOLS"], payload);
    host.shutdown("test");
}

#[test]
fn session_host_spawn_applies_envelope_codex_prompt_and_mcp_overrides() {
    super::chaos_mock_tests::install_mock_agent();
    let root = TempDir::new("session-host-codex");
    let data = root.path().join("data");
    let work = root.path().join("work");
    let stdin_log = root.path().join("stdin.jsonl");
    super::chaos_mock_tests::write_mock_config(&work, serde_json::json!({"stdinLog": stdin_log}));
    let prompt = "CODEX PROMPT: ## MultiTerminals Bot Identity ## Main Coordinator Thread Rules";
    let spec = bot_spec(
        "codex",
        &format!("host-codex-{}", std::process::id()),
        &work,
    );
    let envelope = super::LaunchEnvelope {
        spec,
        extra_env: bot_extra_env("bot_host_codex", &root.path().join("bot-home-codex")),
        system_prompt: Some(prompt.to_string()),
        claude_mcp_json: None,
        codex_mcp_config: Some(serde_json::json!({
            "mcp_servers.bot_tool.command": "node",
            "mcp_servers.bot_tool.args": ["bot.mjs"]
        })),
        visuals_dir: Some(root.path().join("visuals").display().to_string()),
        pre_spawn_watermark: None,
    };
    let host = super::session_host::SessionHost::spawn(
        &data,
        &envelope,
        super::SessionLogConfig::default(),
    )
    .unwrap();
    assert_eq!(host.open_result(false)["developerInstructions"], prompt);
    let line = serde_json::json!({
        "id": 1,
        "method": "thread/start",
        "params": {}
    })
    .to_string();
    host.send_line(&line, None).unwrap();
    assert!(super::chaos_support_tests::wait_until(
        Duration::from_secs(4),
        || fs::metadata(&stdin_log).is_ok_and(|meta| meta.len() > 0)
    ));
    let raw = fs::read_to_string(&stdin_log).unwrap();
    let first = raw.lines().next().expect("mock Codex logged thread/start");
    let sent: Value = serde_json::from_str(first).unwrap();
    assert_eq!(
        sent["params"]["config"]["mcp_servers.bot_tool.command"],
        "node"
    );
    assert_eq!(
        sent["params"]["config"]["mcp_servers.bot_tool.args"][0],
        "bot.mjs"
    );
    host.shutdown("test");
}
