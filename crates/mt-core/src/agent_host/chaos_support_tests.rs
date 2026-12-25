//! Test-only helpers for `agent_host::chaos_tests`: temp dirs, mock agent shims,
//! and a raw NDJSON test client.

use std::collections::VecDeque;
use std::fs;
use std::io::BufReader;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::chat_process::{ChatProcessSpec, ChatRpcEvent};

use super::protocol::{
    self, ClientRole, DiscoveryRecord, HelloRequest, Request, Response, PROTOCOL_VERSION,
};

use super::session_buf::SessionItem;
use super::{AgentHostConfig, SessionLogConfig};

static SEQ: AtomicU64 = AtomicU64::new(0);

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "mt-agent-chaos-{}-{label}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn pi_spec(tab_id: &str, cwd: &Path) -> ChatProcessSpec {
    ChatProcessSpec {
        tab_id: tab_id.to_string(),
        cwd: cwd.display().to_string(),
        agent: Some("pi".into()),
        permission: None,
        session_file: None,
        session_id: Some(format!("mock-{tab_id}")),
        fork_from: None,
        fresh: None,
        provider: None,
        model: None,
        extra_args: Vec::new(),
        bot_id: None,
    }
}

pub fn claude_spec(tab_id: &str, cwd: &Path) -> ChatProcessSpec {
    ChatProcessSpec {
        agent: Some("claude".into()),
        session_id: Some("8e74119c-3a07-4b1c-9caf-c55e8b24c309".into()),
        ..pi_spec(tab_id, cwd)
    }
}

pub struct TestClient {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    queued_events: VecDeque<Response>,
    pub turn_events: Vec<crate::host_spi::SingleTurnEvent>,
    next_rid: u64,
}

impl TestClient {
    pub fn connect(record: &DiscoveryRecord, role: ClientRole) -> Self {
        let addr: SocketAddr = record.addr.parse().unwrap();
        Self::connect_addr(addr, &record.token, role)
    }

    pub fn connect_addr(addr: SocketAddr, token: &str, role: ClientRole) -> Self {
        const TEST_CLIENT_TIMEOUT: Duration = Duration::from_secs(20);
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10)).unwrap();
        stream.set_nodelay(true).unwrap();
        stream
            .set_read_timeout(Some(TEST_CLIENT_TIMEOUT))
            .unwrap();
        stream
            .set_write_timeout(Some(TEST_CLIENT_TIMEOUT))
            .unwrap();
        let read_half = stream.try_clone().unwrap();
        let mut client = Self {
            stream,
            reader: BufReader::new(read_half),
            queued_events: VecDeque::new(),
            turn_events: Vec::new(),
            next_rid: 1,
        };
        let hello = Request::Hello(HelloRequest {
            protocol: PROTOCOL_VERSION,
            token: token.to_string(),
            client_id: format!("test-{}", std::process::id()),
            role,
        });
        protocol::write_json_line(&mut client.stream, &hello).unwrap();
        let line = protocol::read_line_bounded(&mut client.reader, protocol::MAX_LINE_BYTES)
            .unwrap()
            .unwrap();
        let ready: Response = serde_json::from_str(&line).unwrap();
        assert!(matches!(ready, Response::Ready { .. }), "{ready:?}");
        client
    }

    pub fn request(&mut self, build: impl FnOnce(u64) -> Request) -> Result<Value, String> {
        let rid = self.next_rid;
        self.next_rid += 1;
        let frame = build(rid);
        protocol::write_json_line(&mut self.stream, &frame).map_err(|e| e.to_string())?;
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
                Response::Event { .. } => self.queued_events.push_back(response),
                Response::TurnEvent { event, .. } => self.turn_events.push(event),
                _ => {}
            }
        }
    }

    pub fn open(&mut self, spec: ChatProcessSpec) -> Value {
        let envelope = super::LaunchEnvelope::from_spec(spec);
        self.request(move |rid| Request::OpenSession {
            rid,
            envelope: Box::new(envelope),
        })
        .unwrap()
    }

    pub fn attach(&mut self, tab_id: &str, after_seq: u64) -> Value {
        self.request(|rid| Request::AttachSession {
            rid,
            tab_id: tab_id.to_string(),
            after_seq,
        })
        .unwrap()
    }

    pub fn send_line(&mut self, tab_id: &str, line: Value, op_id: Option<&str>) -> Value {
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

    pub fn send_prompt(&mut self, tab_id: &str, agent: &str, text: &str) {
        let agent = agent.to_string();
        let text = text.to_string();
        self.request(move |rid| Request::SendPrompt {
            rid,
            tab_id: tab_id.to_string(),
            agent,
            text,
            client_op_id: None,
        })
        .unwrap();
    }

    pub fn close(&mut self, tab_id: &str) {
        let _ = self.request(|rid| Request::CloseSession {
            rid,
            tab_id: tab_id.to_string(),
            reason: "test".into(),
        });
    }

    pub fn soft_drain(&mut self) -> Value {
        self.request(|rid| Request::SoftDrain {
            rid,
            reason: Some("test".into()),
        })
        .unwrap()
    }

    pub fn stats(&mut self) -> Value {
        self.request(|rid| Request::Stats { rid }).unwrap()
    }

    pub fn read_event(&mut self, timeout: Duration) -> Option<Response> {
        const DEFAULT_TEST_TIMEOUT: Duration = Duration::from_secs(20);
        if let Some(event) = self.queued_events.pop_front() {
            return Some(event);
        }
        self.stream.set_read_timeout(Some(timeout)).ok()?;
        let line = protocol::read_line_bounded(&mut self.reader, protocol::MAX_LINE_BYTES);
        let _ = self.stream.set_read_timeout(Some(DEFAULT_TEST_TIMEOUT));
        let line = line.ok()??;
        serde_json::from_str::<Response>(&line).ok()
    }

    pub fn shrink_receive_buffer(&self) {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawSocket;
            #[link(name = "ws2_32")]
            extern "system" {
                fn setsockopt(
                    socket: usize,
                    level: i32,
                    optname: i32,
                    optval: *const std::ffi::c_char,
                    optlen: i32,
                ) -> i32;
            }
            let size: i32 = 4096;
            let _ = unsafe {
                setsockopt(
                    self.stream.as_raw_socket() as usize,
                    0xffff,
                    0x1002,
                    (&size as *const i32).cast(),
                    std::mem::size_of::<i32>() as i32,
                )
            };
        }
    }

    pub fn into_stream(self) -> TcpStream {
        self.stream
    }
}

pub fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    check()
}

pub fn pid_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        crate::agent_process::read_process_table()
            .iter()
            .any(|row| row.pid == pid)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        true
    }
}

pub fn read_pid(path: &Path) -> u32 {
    let raw = fs::read_to_string(path).unwrap_or_default();
    raw.lines()
        .next()
        .and_then(|line| line.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

pub fn fast_host_config(ring_max_entries: usize, spill_max_bytes: u64) -> AgentHostConfig {
    AgentHostConfig {
        idle_exit: Duration::from_secs(5),
        watchdog_interval: Duration::from_millis(20),
        log_config: SessionLogConfig {
            ring_max_entries,
            ring_max_bytes: if ring_max_entries < 16 {
                1
            } else {
                SessionLogConfig::default().ring_max_bytes
            },
            spill_max_bytes,
        },
        enable_orchestration: false,
        install_orchestration_global: false,
    }
}

pub fn event_items(response: Response) -> (Vec<SessionItem>, bool) {
    match response {
        Response::Event { replay, items, .. } => (items, replay),
        _ => (Vec::new(), false),
    }
}

pub fn record_n(record: &Value) -> Option<u64> {
    record.get("n").and_then(Value::as_u64)
}

pub fn assert_contiguous(seqs: &[u64]) {
    assert!(!seqs.is_empty(), "no events received");
    assert_eq!(
        seqs[0],
        1,
        "sequence must start at 1: {:?}",
        &seqs[..seqs.len().min(8)]
    );
    for pair in seqs.windows(2) {
        assert_eq!(pair[1], pair[0] + 1, "gap or duplicate in {:?}", pair);
    }
}

fn unwrap_sequenced(event: &ChatRpcEvent) -> &ChatRpcEvent {
    match event {
        ChatRpcEvent::Sequenced { event, .. } => unwrap_sequenced(event),
        other => other,
    }
}

pub fn seen_ns(events: &Arc<Mutex<Vec<ChatRpcEvent>>>) -> Vec<u64> {
    let guard = events.lock().unwrap();
    let mut out = Vec::new();
    for event in guard.iter() {
        if let ChatRpcEvent::Batch { records } = unwrap_sequenced(event) {
            for record in records {
                if let Some(n) = record_n(record) {
                    out.push(n);
                }
            }
        }
    }
    out
}

pub fn seen_records(events: &Arc<Mutex<Vec<ChatRpcEvent>>>) -> Vec<Value> {
    let guard = events.lock().unwrap();
    let mut out = Vec::new();
    for event in guard.iter() {
        if let ChatRpcEvent::Batch { records } = unwrap_sequenced(event) {
            out.extend(records.clone());
        }
    }
    out
}

pub fn seen_exits(events: &Arc<Mutex<Vec<ChatRpcEvent>>>) -> usize {
    events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| matches!(unwrap_sequenced(event), ChatRpcEvent::Exit { .. }))
        .count()
}

