//! Buffer/spill/watermark unit tests for the agent host session log.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;

use crate::chat_process::ChatProcessSpec;

use super::session_buf::{
    capture_pre_spawn_watermark, SessionEventLog, SessionLogConfig,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "mt-session-buf-{}-{label}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn small_config(entries: usize, bytes: usize, spill: u64) -> SessionLogConfig {
    SessionLogConfig {
        ring_max_entries: entries,
        ring_max_bytes: bytes,
        spill_max_bytes: spill,
    }
}

#[test]
fn seq_is_monotonic_and_spill_recovers_ring_evictions_without_loss() {
    let dir = temp_dir("spill");
    let mut log = SessionEventLog::new(
        &dir,
        "tab-spill",
        Default::default(),
        small_config(3, 1024 * 1024, 1024 * 1024),
    );
    for n in 1..=10 {
        log.append_wire(json!({"type": "message_update", "n": n}));
    }
    assert_eq!(log.latest_seq(), 10);
    assert_eq!(log.oldest_available_seq(), 1, "spill keeps every evicted seq");
    let full = log.replay_after(0);
    assert!(!full.overflow);
    assert_eq!(full.items.len(), 10);
    let seqs: Vec<u64> = full.items.iter().map(|item| item.seq).collect();
    assert_eq!(seqs, (1..=10).collect::<Vec<u64>>());
    let tail = log.replay_after(4);
    assert_eq!(tail.items.first().map(|item| item.seq), Some(5));
    assert_eq!(tail.items.len(), 6);
    assert!(log.replay_after(10).items.is_empty());
    assert!(log.spill_path().exists());
    let path = log.spill_path().to_path_buf();
    drop(log);
    assert!(!path.exists(), "closing the session removes its spill file");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn overflow_reports_pending_approval_and_outbound_response_clears_it() {
    let dir = temp_dir("overflow");
    // No spill is retained and only the last ring item survives, so replaying
    // from seq 0 must report overflow together with the pending approval.
    let mut log = SessionEventLog::new(
        &dir,
        "tab-overflow",
        Default::default(),
        small_config(2, 1, 1),
    );
    log.append_wire(json!({
        "type": "control_request",
        "request_id": "req-1",
        "request": {"subtype": "can_use_tool", "tool_name": "Bash"}
    }));
    for index in 0..5 {
        log.append_wire(json!({"type": "message_update", "delta": index}));
    }
    assert!(log.oldest_available_seq() > 1);
    let replay = log.replay_after(0);
    assert!(replay.overflow);
    assert!(replay.items.is_empty());
    assert_eq!(replay.pending_approval_seq, Some(1));
    assert_eq!(
        replay.pending_approval_record.as_ref().map(|r| &r["request_id"]),
        Some(&json!("req-1"))
    );
    log.observe_outbound(&json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": "req-1", "response": {"behavior": "allow"}}
    }));
    let (seq, record) = log.pending_approval();
    assert_eq!((seq, record), (None, None));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pending_approval_tracks_pi_extension_and_codex_jsonrpc() {
    let dir = temp_dir("approvals");
    let mut log = SessionEventLog::new(
        &dir,
        "tab-approvals",
        Default::default(),
        SessionLogConfig::default(),
    );
    let pi = json!({
        "type": "extension_ui_request",
        "id": "ui-1",
        "method": "confirm",
        "title": "Allow?"
    });
    let item = log.append_wire(pi.clone());
    assert_eq!(log.pending_approval(), (Some(item.seq), Some(pi)));
    log.observe_outbound(&json!({"type": "extension_ui_response", "id": "ui-1", "confirmed": true}));
    assert_eq!(log.pending_approval(), (None, None));

    let codex = json!({"jsonrpc": "2.0", "id": 7, "method": "item/commandExecution/requestApproval"});
    let item = log.append_wire(codex);
    assert_eq!(log.pending_approval().0, Some(item.seq));
    log.observe_outbound(&json!({"jsonrpc": "2.0", "id": 7, "result": {"decision": "accept"}}));
    assert_eq!(log.pending_approval(), (None, None));

    log.append_wire(json!({"id": 9, "method": "item/tool/requestUserInput"}));
    assert!(log.pending_approval().0.is_some());
    log.append_wire(json!({"method": "serverRequest/resolved", "params": {"requestId": 9}}));
    assert_eq!(log.pending_approval(), (None, None));

    log.append_wire(json!({
        "type": "extension_ui_request",
        "id": "status-1",
        "method": "setStatus",
        "statusKey": "pi-sync",
        "statusText": "需要同步"
    }));
    assert_eq!(log.pending_approval(), (None, None));
    log.append_wire(json!({"type": "extension_ui_request", "id": "notify-1", "method": "notify", "message": "hi"}));
    assert_eq!(log.pending_approval(), (None, None));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pre_spawn_watermark_captures_resume_file_bytes_and_pi_entries() {
    let dir = temp_dir("watermark");
    let transcript = dir.join("session.jsonl");
    fs::write(&transcript, "line1\nline2\n").unwrap();
    let spec = ChatProcessSpec {
        tab_id: "tab-wm".into(),
        cwd: dir.display().to_string(),
        agent: Some("pi".into()),
        permission: None,
        session_file: Some(transcript.display().to_string()),
        session_id: None,
        fork_from: None,
        fresh: Some(false),
        provider: None,
        model: None,
        extra_args: Vec::new(),
        bot_id: None,
    };
    let watermark = capture_pre_spawn_watermark(&spec);
    assert_eq!(watermark.path.as_deref(), Some(transcript.display().to_string().as_str()));
    assert_eq!(watermark.bytes, 12);
    assert_eq!(watermark.entries, Some(2));
    let mut fresh = spec;
    fresh.fresh = Some(true);
    assert_eq!(capture_pre_spawn_watermark(&fresh).bytes, 0);
    assert!(capture_pre_spawn_watermark(&fresh).path.is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn remote_backend_open_fails_cleanly_on_incompatible_discovery() {
    use super::{protocol, RemoteChatBackend};
    let dir = temp_dir("incompatible");
    let record = protocol::DiscoveryRecord {
        protocol: 999,
        min_compatible_protocol: 999,
        app_version: "0.0.0".into(),
        addr: "127.0.0.1:1".into(),
        token: "ab".repeat(32),
        pid: 12345,
        host_epoch: 1,
        draining: false,
        started_at: "2026-01-01T00:00:00.000Z".into(),
    };
    protocol::write_discovery(&dir, &record).unwrap();
    let backend = RemoteChatBackend::new(dir.clone());
    let spec = ChatProcessSpec {
        tab_id: "tab-incompat".into(),
        cwd: dir.display().to_string(),
        agent: Some("pi".into()),
        permission: None,
        session_file: Some("unused".into()),
        session_id: None,
        fork_from: None,
        fresh: None,
        provider: None,
        model: None,
        extra_args: Vec::new(),
        bot_id: None,
    };
    let error = crate::agent_host::ChatBackend::open(&backend, spec, std::sync::Arc::new(|_| {}))
        .expect_err("incompatible host must return an error");
    assert!(error.contains("incompatible protocol"), "{error}");
    let _ = fs::remove_dir_all(&dir);
}
