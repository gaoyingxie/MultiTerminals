//! Simulated NSIS upgrade acceptance: the host runs from a renamed copy while
//! the installer's source `MultiTerminals.exe` is overwritten mid-turn.

use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;

use super::chaos_mock_tests::{install_mock_agent, write_mock_config};
use super::chaos_support_tests::{
    assert_contiguous, event_items, pi_spec, pid_alive, read_pid, record_n, wait_until, TempDir,
    TestClient,
};
use super::protocol::{self, ClientRole};
use super::runtime;

const TOTAL: u64 = 100;
const TAB: &str = "tab-nsis-overwrite";

#[test]
fn agent_host_child_entry() {
    if std::env::var("MT_AGENT_HOST_TEST_CHILD").ok().as_deref() != Some("1") {
        return;
    }
    let data_dir = std::env::var("MT_AGENT_HOST_TEST_CHILD_DATA").unwrap_or_default();
    let args = vec![
        "--agent-host".to_string(),
        "--data-dir".to_string(),
        data_dir,
    ];
    let code = super::run_from_args(&args);
    std::process::exit(code);
}

struct HostChild {
    child: Option<Child>,
}

impl HostChild {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn wait_status(&mut self, timeout: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    self.child = None;
                    return Some(status);
                }
            } else {
                return None;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        None
    }
}

impl Drop for HostChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn copied_host_survives_nsis_source_overwrite_during_active_turn() {
    install_mock_agent();
    let root = TempDir::new("nsis-overwrite");
    let install_dir = root.path().join("install");
    let data = root.path().join("data");
    let work = root.path().join("work");
    fs::create_dir_all(&install_dir).unwrap();
    fs::create_dir_all(&work).unwrap();

    let source_exe = install_dir.join("MultiTerminals.exe");
    fs::copy(std::env::current_exe().unwrap(), &source_exe).unwrap();
    let runtime_copy = runtime::copy_host_binary(
        &source_exe,
        &data.join("agent-host-bin"),
        env!("CARGO_PKG_VERSION"),
    )
    .unwrap();
    assert!(runtime_copy.exe.exists());
    assert_eq!(
        runtime_copy.exe.file_name().and_then(|name| name.to_str()),
        Some("mt-agent-host.exe")
    );

    let pid_log: PathBuf = work.join("agent.pid");
    write_mock_config(
        &work,
        json!({
            "scenario": "paced_stream",
            "total": TOTAL,
            "chunk": 5,
            "pauseMs": 40,
            "pidLog": pid_log.display().to_string(),
        }),
    );

    let child = Command::new(&runtime_copy.exe)
        .args([
            "--exact",
            "agent_host::nsis_overwrite_tests::agent_host_child_entry",
            "--test-threads=1",
            "--nocapture",
        ])
        .env("MT_AGENT_HOST_TEST_CHILD", "1")
        .env("MT_AGENT_HOST_TEST_CHILD_DATA", &data)
        .env(runtime::FORCE_COPY_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut host_child = HostChild::new(child);

    assert!(
        wait_until(Duration::from_secs(10), || protocol::discovery_path(&data).exists()),
        "copied host did not publish its discovery file"
    );
    let record = protocol::read_discovery(&data).expect("discovery file");
    let host_pid = record.pid;
    assert!(pid_alive(host_pid), "copied host process should be alive");

    let mut client1 = TestClient::connect(&record, ClientRole::Controller);
    let opened = client1.open(pi_spec(TAB, &work));
    let session_pid = opened["pid"].as_u64().unwrap_or(0) as u32;
    assert!(session_pid > 0, "session pid missing: {opened}");
    let attached = client1.attach(TAB, 0);
    assert_eq!(attached["overflow"], false);
    client1.send_prompt(TAB, "pi", "run the active turn");

    let mut all_seqs = Vec::new();
    let mut wire_ns = Vec::new();
    let mut last_seq = 0u64;
    let deadline = Instant::now() + Duration::from_secs(8);
    while wire_ns.len() < 12 && Instant::now() < deadline {
        let Some(event) = client1.read_event(Duration::from_millis(500)) else {
            continue;
        };
        let (items, _) = event_items(event);
        for item in items {
            if item.seq <= last_seq {
                continue;
            }
            last_seq = item.seq;
            all_seqs.push(item.seq);
            if item.kind == "wire" {
                if let Some(n) = item.record.as_ref().and_then(record_n) {
                    wire_ns.push(n);
                }
            }
        }
    }
    assert!(
        wire_ns.len() >= 12,
        "expected an active streamed turn before overwrite, got {}",
        wire_ns.len()
    );

    // NSIS overwrites `$INSTDIR\MultiTerminals.exe` while the host is running.
    let staged = install_dir.join("MultiTerminals.exe.new");
    fs::write(&staged, b"next-version-installer-payload").unwrap();
    let overwrite = fs::write(&source_exe, b"overwritten-in-place").and_then(|()| {
        assert_eq!(fs::read(&source_exe).unwrap(), b"overwritten-in-place");
        fs::rename(&staged, &source_exe)
    });
    assert!(
        overwrite.is_ok(),
        "source executable must not be locked while the renamed copy runs: {overwrite:?}"
    );
    assert_eq!(
        fs::read(&source_exe).unwrap(),
        b"next-version-installer-payload"
    );
    assert!(protocol::discovery_path(&data).exists());

    // Disconnect client 1 mid-turn and reconnect client 2 from the same seq.
    drop(client1);
    std::thread::sleep(Duration::from_millis(80));
    let mut client2 = TestClient::connect(&record, ClientRole::Controller);
    let resumed = client2.attach(TAB, last_seq);
    assert_eq!(resumed["overflow"], false);

    let deadline = Instant::now() + Duration::from_secs(15);
    while all_seqs.last().copied().unwrap_or(0) < TOTAL + 1 && Instant::now() < deadline {
        let Some(event) = client2.read_event(Duration::from_millis(500)) else {
            continue;
        };
        let (items, _) = event_items(event);
        for item in items {
            if item.seq <= last_seq {
                continue;
            }
            last_seq = item.seq;
            all_seqs.push(item.seq);
            if item.kind == "wire" {
                if let Some(n) = item.record.as_ref().and_then(record_n) {
                    wire_ns.push(n);
                }
            }
        }
    }
    assert_contiguous(&all_seqs);
    assert_eq!(
        all_seqs.last().copied(),
        Some(TOTAL + 1),
        "turn must finish with the exit record"
    );
    let expected_wire: Vec<u64> = (1..=TOTAL).collect();
    assert_eq!(
        wire_ns, expected_wire,
        "reconnect lost or duplicated wire records"
    );

    let drained = client2.soft_drain();
    assert_eq!(drained["draining"], true);
    assert_eq!(drained["exiting"], true);
    drop(client2);

    let status = host_child
        .wait_status(Duration::from_secs(8))
        .expect("copied host must exit gracefully after SoftDrain");
    assert!(status.success(), "host exit status: {status:?}");
    assert!(!protocol::discovery_path(&data).exists());
    assert!(
        wait_until(Duration::from_secs(4), || !pid_alive(host_pid)),
        "host process {host_pid} must exit"
    );
    assert!(
        wait_until(Duration::from_secs(4), || !pid_alive(session_pid)),
        "session child {session_pid} must exit"
    );
    let node_pid = read_pid(&pid_log);
    if node_pid > 0 {
        assert!(
            wait_until(Duration::from_secs(4), || !pid_alive(node_pid)),
            "mock agent process {node_pid} must exit (zero zombies)"
        );
    }
}
