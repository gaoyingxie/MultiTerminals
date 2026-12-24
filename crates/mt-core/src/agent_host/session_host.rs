//! One hosted chat session: process lifetime, per-session stdin writer, event fan-out,
//! idempotent line delivery, and buffered replay.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{atomic::{AtomicBool, Ordering}, mpsc::{self, Sender}, Arc, Mutex};
use std::{thread, time::Duration};

use serde_json::{json, Value};

use crate::chat_process::{
    self, ChatEventSink, ChatProcessSpec, ChatRpcEvent, PromptImage, SessionLaunchContext,
};
use crate::lock::LockOrRecover;

use super::protocol::{encode_line, LaunchEnvelope, Response};
use super::server::ConnHandle;
use super::session_buf::{
    capture_pre_spawn_watermark, ReplayResult, SessionEventLog,
    SessionItem, SessionLogConfig,
};

const OP_ID_LRU: usize = 64;
const STDIN_TIMEOUT: Duration = Duration::from_secs(15);

enum StdinJob {
    Line(String),
    Prompt { agent: String, text: String, images: Vec<PromptImage> },
}

struct StdinRequest {
    job: StdinJob,
    reply: Sender<Result<(), String>>,
}

struct SessionState {
    log: SessionEventLog,
    subscribers: HashMap<u64, Arc<ConnHandle>>,
    op_ids: VecDeque<String>,
    running: bool,
    working: bool,
    pid: u32,
    code: Option<i32>,
    stderr: Vec<String>,
    model: Option<String>,
    permission: Option<String>,
    developer_instructions: Option<String>,
    thread_id: Option<String>,
}

impl SessionState {
    fn accept_op(&mut self, client_op_id: Option<&str>) -> bool {
        let Some(op) = client_op_id.map(str::trim).filter(|op| !op.is_empty()) else {
            return true;
        };
        if let Some(pos) = self.op_ids.iter().position(|seen| seen == op) {
            if let Some(found) = self.op_ids.remove(pos) {
                self.op_ids.push_back(found);
            }
            return false;
        }
        self.op_ids.push_back(op.to_string());
        while self.op_ids.len() > OP_ID_LRU {
            self.op_ids.pop_front();
        }
        true
    }

    fn status_value(&self) -> Value {
        let pending = self.log.pending_approval().0;
        super::session_buf::status_json(
            self.running,
            self.pid,
            self.code,
            self.working,
            &self.stderr,
            self.model.as_deref(),
            self.permission.as_deref(),
            pending,
        )
    }
}

pub struct SessionHost {
    tab_id: String,
    instance_id: String,
    spec: ChatProcessSpec,
    state: Mutex<SessionState>,
    stdin_tx: Mutex<Option<Sender<StdinRequest>>>,
    closed: AtomicBool,
}

impl SessionHost {
    pub fn spawn(
        data_dir: &Path,
        envelope: &LaunchEnvelope,
        config: SessionLogConfig,
    ) -> Result<Arc<Self>, String> {
        let watermark = envelope
            .pre_spawn_watermark
            .clone()
            .unwrap_or_else(|| capture_pre_spawn_watermark(&envelope.spec));
        let log = SessionEventLog::new(data_dir, &envelope.spec.tab_id, watermark, config);
        let state = SessionState {
            log,
            subscribers: HashMap::new(),
            op_ids: VecDeque::new(),
            running: false,
            working: false,
            pid: 0,
            code: None,
            stderr: Vec::new(),
            model: envelope.spec.model.clone(),
            permission: envelope.spec.permission.clone(),
            developer_instructions: None,
            thread_id: None,
        };
        let (stdin_tx, stdin_rx) = mpsc::channel::<StdinRequest>();
        let tab_for_worker = envelope.spec.tab_id.clone();
        let worker = thread::Builder::new()
            .name("mt-agent-stdin".into())
            .spawn(move || stdin_worker(tab_for_worker, stdin_rx))
            .map_err(|e| format!("could not start session stdin worker: {e}"))?;
        let host = Arc::new(Self {
            tab_id: envelope.spec.tab_id.clone(),
            instance_id: mt_host::mint_id("inst"),
            spec: envelope.spec.clone(),
            state: Mutex::new(state),
            stdin_tx: Mutex::new(Some(stdin_tx)),
            closed: AtomicBool::new(false),
        });
        let sink_host = Arc::clone(&host);
        let sink: ChatEventSink = Arc::new(move |event| sink_host.on_rpc_event(event));
        let launch = SessionLaunchContext {
            extra_env: envelope
                .extra_env
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            system_prompt: envelope.system_prompt.clone(),
            claude_mcp_json: envelope.claude_mcp_json.clone(),
            codex_mcp_config: envelope
                .codex_mcp_config
                .as_ref()
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
            visuals_dir: envelope
                .visuals_dir
                .as_deref()
                .map(str::trim)
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from),
        };
        let info = match chat_process::open_with_launch_context(envelope.spec.clone(), launch, sink) {
            Ok(info) => info,
            Err(error) => {
                host.closed.store(true, Ordering::SeqCst);
                host.stdin_tx.lock_or_recover().take();
                let _ = worker.join();
                return Err(error);
            }
        };
        {
            let mut state = host.state.lock_or_recover();
            state.pid = info.pid;
            state.running = true;
            state.developer_instructions = info.developer_instructions.clone();
            state.thread_id = info.thread_id.clone();
        }
        let _ = worker;
        Ok(host)
    }

    pub fn tab_id(&self) -> &str {
        &self.tab_id
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub fn matches_spec(&self, spec: &ChatProcessSpec) -> bool {
        self.spec == *spec
    }

    pub fn is_running(&self) -> bool {
        let state = self.state.lock_or_recover();
        state.running && !self.closed.load(Ordering::SeqCst)
    }

    pub fn is_live(&self) -> bool {
        self.state.lock_or_recover().running
    }

    pub fn has_active_work(&self) -> bool {
        let state = self.state.lock_or_recover();
        state.running
            && (state.working || state.log.pending_approval().1.is_some())
    }

    pub fn pending_approval_count(&self) -> u64 {
        let state = self.state.lock_or_recover();
        u64::from(state.log.pending_approval().1.is_some())
    }

    pub fn open_result(&self, reused: bool) -> Value {
        let state = self.state.lock_or_recover();
        let (pending_seq, pending_record) = state.log.pending_approval();
        json!({
            "tabId": self.tab_id,
            "instanceId": self.instance_id,
            "pid": state.pid,
            "reused": reused,
            "latestSeq": state.log.latest_seq(),
            "oldestAvailableSeq": state.log.oldest_available_seq(),
            "pendingApprovalSeq": pending_seq,
            "pendingApprovalRecord": pending_record,
            "preSpawnWatermark": state.log.pre_spawn_watermark(),
            "status": state.status_value(),
            "developerInstructions": state.developer_instructions,
            "threadId": state.thread_id,
        })
    }

    pub fn summary(&self) -> Value {
        let state = self.state.lock_or_recover();
        let (pending_seq, pending_record) = state.log.pending_approval();
        json!({
            "tabId": self.tab_id,
            "instanceId": self.instance_id,
            "pid": state.pid,
            "live": state.running,
            "working": state.working,
            "latestSeq": state.log.latest_seq(),
            "oldestAvailableSeq": state.log.oldest_available_seq(),
            "pendingApprovalSeq": pending_seq,
            "pendingApprovalRecord": pending_record,
            "preSpawnWatermark": state.log.pre_spawn_watermark(),
            "status": state.status_value(),
        })
    }

    pub(super) fn attach(
        &self,
        conn: &Arc<ConnHandle>,
        rid: u64,
        after_seq: u64,
    ) -> Result<(), String> {
        let mut state = self.state.lock_or_recover();
        let replay: ReplayResult = state.log.replay_after(after_seq);
        let mode = if replay.overflow { "overflow" } else { "delta" };
        let result = json!({
            "tabId": self.tab_id,
            "instanceId": self.instance_id,
            "mode": mode,
            "overflow": replay.overflow,
            "replayFromSeq": after_seq.saturating_add(1),
            "latestSeq": replay.latest_seq,
            "oldestAvailableSeq": replay.oldest_available_seq,
            "pendingApprovalSeq": replay.pending_approval_seq,
            "pendingApprovalRecord": replay.pending_approval_record,
            "preSpawnWatermark": replay.pre_spawn_watermark,
            "status": state.status_value(),
        });
        let reply_line = encode_line(&Response::ok(rid, result))?;
        if !conn.try_send_line(&reply_line) {
            conn.kick();
            return Err("client queue is full".into());
        }
        if !replay.overflow && !replay.items.is_empty() {
            let event = Response::Event {
                tab_id: self.tab_id.clone(),
                instance_id: self.instance_id.clone(),
                replay: true,
                items: replay.items,
            };
            let event_line = encode_line(&event)?;
            if !conn.try_send_line(&event_line) {
                conn.kick();
                return Err("client queue is full".into());
            }
        }
        state.subscribers.insert(conn.id(), Arc::clone(conn));
        Ok(())
    }

    pub fn detach(&self, conn_id: u64) {
        self.state.lock_or_recover().subscribers.remove(&conn_id);
    }

    pub fn send_line(
        &self,
        line: &str,
        client_op_id: Option<&str>,
    ) -> Result<Value, String> {
        let duplicate = {
            let mut state = self.state.lock_or_recover();
            if !state.accept_op(client_op_id) {
                true
            } else {
                false
            }
        };
        if duplicate {
            return Ok(json!({ "duplicate": true }));
        }
        let result = self.run_stdin_job(StdinJob::Line(line.to_string()));
        if result.is_ok() {
            if let Ok(value) = serde_json::from_str::<Value>(line) {
                let mut state = self.state.lock_or_recover();
                state.log.observe_outbound(&value);
                if starts_turn(&value) {
                    state.working = true;
                }
            }
        }
        result.map(|()| json!({ "duplicate": false }))
    }

    pub fn send_prompt(
        &self,
        agent: &str,
        text: &str,
        client_op_id: Option<&str>,
    ) -> Result<Value, String> {
        self.send_prompt_images(agent, text, &[], client_op_id)
    }

    pub fn send_prompt_images(
        &self,
        agent: &str,
        text: &str,
        images: &[PromptImage],
        client_op_id: Option<&str>,
    ) -> Result<Value, String> {
        let duplicate = {
            let mut state = self.state.lock_or_recover();
            !state.accept_op(client_op_id)
        };
        if duplicate {
            return Ok(json!({ "duplicate": true }));
        }
        let result = self.run_stdin_job(StdinJob::Prompt {
            agent: agent.to_string(),
            text: text.to_string(),
            images: images.to_vec(),
        });
        if result.is_ok() {
            self.state.lock_or_recover().working = true;
        }
        result.map(|()| json!({ "duplicate": false }))
    }
    fn run_stdin_job(&self, job: StdinJob) -> Result<(), String> {
        let tx = self
            .stdin_tx
            .lock_or_recover()
            .clone()
            .ok_or_else(|| "The session is closed".to_string())?;
        let (reply_tx, reply_rx) = mpsc::channel();
        tx.send(StdinRequest {
            job,
            reply: reply_tx,
        })
        .map_err(|_| "The session stdin worker stopped".to_string())?;
        reply_rx
            .recv_timeout(STDIN_TIMEOUT)
            .map_err(|_| "Timed out writing to the session stdin".to_string())?
    }

    pub fn shutdown(&self, reason: &str) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.stdin_tx.lock_or_recover().take();
        let _ = chat_process::close_and_wait(&self.tab_id, reason);
        self.state.lock_or_recover().log.delete_spill();
    }

    fn on_rpc_event(&self, event: ChatRpcEvent) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        match event {
            ChatRpcEvent::Batch { records } => {
                for record in records {
                    self.push_wire(record);
                }
            }
            ChatRpcEvent::Stderr { line } => self.push_stderr(line),
            ChatRpcEvent::Bad { line, error } => self.push_bad(line, error),
            ChatRpcEvent::Exit { code } => self.push_exit(code),
            ChatRpcEvent::Sequenced { event, .. } => self.on_rpc_event(*event),
        }
    }

    fn push_wire(&self, record: Value) {
        let mut state = self.state.lock_or_recover();
        let item = state.log.append_wire(record.clone());
        update_working_inbound(&mut state, &record);
        self.broadcast(&mut state, item);
    }

    fn push_stderr(&self, line: String) {
        let mut state = self.state.lock_or_recover();
        if state.stderr.len() >= 40 {
            state.stderr.remove(0);
        }
        state.stderr.push(line.clone());
        let item = state.log.append_stderr(line);
        self.broadcast(&mut state, item);
    }

    fn push_bad(&self, line: String, error: String) {
        let mut state = self.state.lock_or_recover();
        let item = state.log.append_bad(line, error);
        self.broadcast(&mut state, item);
    }

    fn push_exit(&self, code: Option<i32>) {
        let mut state = self.state.lock_or_recover();
        state.running = false;
        state.working = false;
        state.code = code;
        let item = state.log.append_exit(code, "self".into());
        self.broadcast(&mut state, item);
    }

    fn broadcast(&self, state: &mut SessionState, item: SessionItem) {
        let event = Response::Event {
            tab_id: self.tab_id.clone(),
            instance_id: self.instance_id.clone(),
            replay: false,
            items: vec![item],
        };
        let Ok(frame) = encode_line(&event) else {
            return;
        };
        let mut dead = Vec::new();
        for (conn_id, conn) in &state.subscribers {
            if !conn.try_send_line(&frame) {
                dead.push(*conn_id);
            }
        }
        for conn_id in dead {
            state.subscribers.remove(&conn_id);
        }
    }
}

fn stdin_worker(tab_id: String, rx: mpsc::Receiver<StdinRequest>) {
    while let Ok(request) = rx.recv() {
        let result = match request.job {
            StdinJob::Line(line) => chat_process::send(&tab_id, &line),
            StdinJob::Prompt { agent, text, images } => {
                chat_process::send_prompt_with_images(&tab_id, &agent, &text, &images)
            }
        };
        let _ = request.reply.send(result);
    }
}

fn starts_turn(value: &Value) -> bool {
    let kind = value
        .get("type")
        .or_else(|| value.get("method"))
        .and_then(Value::as_str);
    matches!(kind, Some("prompt" | "user" | "turn/start"))
}

fn update_working_inbound(state: &mut SessionState, record: &Value) {
    let kind = record.get("type").and_then(Value::as_str);
    let method = record.get("method").and_then(Value::as_str);
    if matches!(kind, Some("agent_start" | "stream_event" | "assistant"))
        || matches!(method, Some("turn/started"))
    {
        state.working = true;
    }
    if matches!(kind, Some("result" | "agent_end" | "agent_settled"))
        || matches!(method, Some("turn/completed" | "turn/failed"))
    {
        state.working = false;
    }
}
