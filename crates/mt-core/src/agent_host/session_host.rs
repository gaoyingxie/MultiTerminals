//! One hosted chat session: process lifetime, per-session stdin writer, event fan-out,
//! idempotent line delivery, and buffered replay.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{atomic::{AtomicBool, Ordering}, mpsc::{self, Sender}, Arc, Condvar, Mutex};
use std::{thread, time::{Duration, Instant}};

use serde_json::{json, Value};

use crate::chat_process::{
    self, ChatEventSink, ChatProcessSpec, ChatRpcEvent, PromptImage, SessionLaunchContext,
};
use crate::lock::LockOrRecover;

use super::protocol::{encode_line, LaunchEnvelope, Response, MAX_LINE_BYTES};
use super::server::ConnHandle;
use super::session_buf::{
    capture_pre_spawn_watermark, ReplayResult, SessionEventLog,
    SessionItem, SessionLogConfig,
};

const OP_ID_LRU: usize = 64;
pub(super) const STDIN_TIMEOUT: Duration = Duration::from_secs(15);
const OP_INFLIGHT_WAIT: Duration = Duration::from_secs(20);
const REPLAY_CHUNK_BYTES: usize = 2 * 1024 * 1024;
const ITEM_WIRE_MARGIN: usize = 64 * 1024;

struct InflightOp {
    outcome: Mutex<Option<Result<(), String>>>,
    done: Condvar,
}

impl InflightOp {
    fn complete(&self, outcome: Result<(), String>) {
        let mut slot = self.outcome.lock_or_recover();
        *slot = Some(outcome);
        self.done.notify_all();
    }

    fn wait(&self, timeout: Duration) -> Option<Result<(), String>> {
        let deadline = Instant::now() + timeout;
        let mut slot = self.outcome.lock_or_recover();
        loop {
            if let Some(result) = slot.as_ref() {
                return Some(result.clone());
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            slot = match self.done.wait_timeout(slot, deadline - now) {
                Ok((next, _)) => next,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }
}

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
    op_done: HashSet<String>,
    op_order: VecDeque<String>,
    op_inflight: HashMap<String, Arc<InflightOp>>,
    running: bool,
    working: bool,
    exit_emitted: bool,
    pid: u32,
    code: Option<i32>,
    stderr: Vec<String>,
    model: Option<String>,
    permission: Option<String>,
    developer_instructions: Option<String>,
    thread_id: Option<String>,
}

impl SessionState {
    fn remember_completed_op(&mut self, op: &str) {
        if self.op_done.insert(op.to_string()) {
            self.op_order.push_back(op.to_string());
        }
        while self.op_order.len() > OP_ID_LRU {
            if let Some(evicted) = self.op_order.pop_front() {
                self.op_done.remove(&evicted);
            }
        }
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
            op_done: HashSet::new(),
            op_order: VecDeque::new(),
            op_inflight: HashMap::new(),
            running: false,
            working: false,
            exit_emitted: false,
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
        let (overflow, replay_lines, oldest_available) = if replay.overflow {
            (true, Vec::new(), replay.oldest_available_seq)
        } else if replay.items.is_empty() {
            (false, Vec::new(), replay.oldest_available_seq)
        } else {
            match encode_replay_chunks(
                &self.tab_id,
                &self.instance_id,
                replay.items,
                REPLAY_CHUNK_BYTES,
            ) {
                Ok(lines) => (false, lines, replay.oldest_available_seq),
                Err(_) => (true, Vec::new(), state.log.ring_oldest_seq()),
            }
        };
        let mode = if overflow { "overflow" } else { "delta" };
        let replay_from_seq = if overflow {
            oldest_available
        } else {
            after_seq.saturating_add(1)
        };
        let result = json!({
            "tabId": self.tab_id,
            "instanceId": self.instance_id,
            "mode": mode,
            "overflow": overflow,
            "replayFromSeq": replay_from_seq,
            "latestSeq": replay.latest_seq,
            "oldestAvailableSeq": oldest_available,
            "pendingApprovalSeq": replay.pending_approval_seq,
            "pendingApprovalRecord": replay.pending_approval_record,
            "preSpawnWatermark": replay.pre_spawn_watermark,
            "status": state.status_value(),
        });
        let reply_line = encode_line(&Response::ok(rid, result)).or_else(|error| {
            crate::log::log(
                "agent-host",
                "attach reply exceeded wire limit; retrying without approval payload",
                Some(&error),
            );
            encode_line(&Response::ok(rid, json!({
                "tabId": self.tab_id,
                "instanceId": self.instance_id,
                "mode": "overflow",
                "overflow": true,
                "replayFromSeq": oldest_available,
                "latestSeq": replay.latest_seq,
                "oldestAvailableSeq": oldest_available,
                "pendingApprovalSeq": null,
                "pendingApprovalRecord": null,
                "preSpawnWatermark": replay.pre_spawn_watermark,
                "status": state.status_value(),
            })))
        })?;
        if !conn.try_send_line(&reply_line) {
            conn.kick();
            return Err("client queue is full".into());
        }
        for event_line in replay_lines {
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
        let duplicate = execute_idempotent(&self.state, client_op_id, || {
            self.run_stdin_job(StdinJob::Line(line.to_string()))?;
            if let Ok(value) = serde_json::from_str::<Value>(line) {
                let mut state = self.state.lock_or_recover();
                state.log.observe_outbound(&value);
                if starts_turn(&value) {
                    state.working = true;
                }
            }
            Ok(())
        })?;
        Ok(json!({ "duplicate": duplicate }))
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
        let duplicate = execute_idempotent(&self.state, client_op_id, || {
            self.run_stdin_job(StdinJob::Prompt {
                agent: agent.to_string(),
                text: text.to_string(),
                images: images.to_vec(),
            })?;
            self.state.lock_or_recover().working = true;
            Ok(())
        })?;
        Ok(json!({ "duplicate": duplicate }))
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
        {
            let mut state = self.state.lock_or_recover();
            if !state.exit_emitted {
                state.exit_emitted = true;
                state.running = false;
                state.working = false;
                let code = state.code;
                let item = state.log.append_exit(code, reason.to_string());
                self.broadcast(&mut state, item);
            }
        }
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
        if state.exit_emitted {
            return;
        }
        state.exit_emitted = true;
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
            items: vec![bounded_item_for_wire(item)],
        };
        let frame = match encode_line(&event) {
            Ok(frame) => frame,
            Err(error) => {
                crate::log::log(
                    "agent-host",
                    "failed to encode bounded session event",
                    Some(&error),
                );
                return;
            }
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

/// Three-state `client_op_id` idempotency: unseen / in-flight / completed-success.
///
/// - Unseen: claims the operation, runs `run` without holding the session lock,
///   and records the op id in the bounded dedup table ONLY if `run` succeeded.
///   On failure the in-flight slot is removed without caching, so a later retry
///   executes a real write.
/// - In-flight: waits (without holding the session lock) on the first caller's
///   completion signal for up to `OP_INFLIGHT_WAIT` and reports its real outcome
///   (`duplicate: true` on success, the first error on failure).
/// - Completed: returns `Ok(true)` (duplicate) without touching stdin.
fn execute_idempotent(
    state: &Mutex<SessionState>,
    client_op_id: Option<&str>,
    run: impl FnOnce() -> Result<(), String>,
) -> Result<bool, String> {
    let Some(op) = client_op_id.map(str::trim).filter(|op| !op.is_empty()) else {
        run()?;
        return Ok(false);
    };
    let inflight = {
        let mut guard = state.lock_or_recover();
        if guard.op_done.contains(op) {
            return Ok(true);
        }
        if let Some(existing) = guard.op_inflight.get(op) {
            Arc::clone(existing)
        } else {
            let inflight = Arc::new(InflightOp {
                outcome: Mutex::new(None),
                done: Condvar::new(),
            });
            guard.op_inflight.insert(op.to_string(), Arc::clone(&inflight));
            drop(guard);
            return finish_idempotent_owner(state, op, &inflight, run);
        }
    };
    match inflight.wait(OP_INFLIGHT_WAIT) {
        Some(Ok(())) => Ok(true),
        Some(Err(error)) => Err(error),
        None => Err("Timed out waiting for an in-flight session write".to_string()),
    }
}

fn finish_idempotent_owner(
    state: &Mutex<SessionState>,
    op: &str,
    inflight: &Arc<InflightOp>,
    run: impl FnOnce() -> Result<(), String>,
) -> Result<bool, String> {
    let outcome = run();
    {
        let mut guard = state.lock_or_recover();
        guard.op_inflight.remove(op);
        if outcome.is_ok() {
            guard.remember_completed_op(op);
        }
    }
    inflight.complete(outcome.clone());
    outcome.map(|()| false)
}

/// Replace a single item whose encoded size cannot fit on the wire with a compact
/// notice carrying the SAME `seq` and `kind`, so neither live broadcast nor replay
/// ever leaves a sequence-number hole or silently skips a span.
fn bounded_item_for_wire(item: SessionItem) -> SessionItem {
    let limit = MAX_LINE_BYTES.saturating_sub(ITEM_WIRE_MARGIN);
    let fits = serde_json::to_vec(&item)
        .map(|bytes| bytes.len() <= limit)
        .unwrap_or(false);
    if fits {
        return item;
    }
    let notice = format!(
        "[agent-host] event seq={} (kind={}) exceeded the {} MiB wire frame limit and was replaced by this notice",
        item.seq,
        item.kind,
        MAX_LINE_BYTES / (1024 * 1024),
    );
    let mut bounded = SessionItem {
        seq: item.seq,
        kind: item.kind.clone(),
        record: None,
        line: None,
        error: None,
        code: item.code,
        reason: item.reason,
    };
    match item.kind.as_str() {
        "wire" => {
            bounded.record = Some(json!({
                "type": "mt_event_truncated",
                "seq": item.seq,
                "message": notice,
            }));
        }
        "stderr" => bounded.line = Some(notice),
        "bad" => {
            bounded.line = Some(notice);
            bounded.error = Some("original record exceeded the wire frame limit".to_string());
        }
        _ => bounded.line = Some(notice),
    }
    bounded
}

fn encode_replay_chunks(tab_id: &str, instance_id: &str, items: Vec<SessionItem>, max_bytes: usize) -> Result<Vec<String>, String> {
    let (mut frames, mut chunk, mut bytes) = (Vec::new(), Vec::new(), 0usize);
    let mut flush = |chunk: &mut Vec<SessionItem>| -> Result<(), String> {
        if !chunk.is_empty() {
            frames.push(encode_line(&Response::Event {
                tab_id: tab_id.to_string(),
                instance_id: instance_id.to_string(),
                replay: true,
                items: std::mem::take(chunk),
            })?);
        }
        Ok(())
    };
    for item in items.into_iter().map(bounded_item_for_wire) {
        let size = serde_json::to_vec(&item).map(|v| v.len()).unwrap_or(0).saturating_add(1);
        if !chunk.is_empty() && bytes.saturating_add(size) > max_bytes {
            flush(&mut chunk)?;
            bytes = 0;
        }
        bytes = bytes.saturating_add(size);
        chunk.push(item);
    }
    flush(&mut chunk)?;
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    #[test]
    fn encode_replay_chunks_splits_large_batches_without_losing_order() {
        let items: Vec<SessionItem> = (1..=6)
            .map(|seq| SessionItem::stderr(seq, "x".repeat(400)))
            .collect();
        let frames = encode_replay_chunks("tab-1", "inst-1", items, 1000).unwrap();
        assert!(frames.len() >= 3, "expected multiple chunks, got {}", frames.len());
        let mut seqs = Vec::new();
        for frame in frames {
            assert!(frame.len() < MAX_LINE_BYTES);
            let parsed: Response = serde_json::from_str(&frame).unwrap();
            match parsed {
                Response::Event { replay, items, .. } => {
                    assert!(replay);
                    seqs.extend(items.into_iter().map(|item| item.seq));
                }
                other => panic!("expected replay event, got {other:?}"),
            }
        }
        assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn encode_replay_chunks_replaces_oversized_item_with_same_seq_placeholder() {
        let items = vec![
            SessionItem::wire(1, json!({"type": "note", "n": 1})),
            SessionItem::wire(2, json!({"type": "note", "pad": "x".repeat(MAX_LINE_BYTES)})),
            SessionItem::wire(3, json!({"type": "note", "n": 3})),
        ];
        let frames = encode_replay_chunks("tab-1", "inst-1", items, REPLAY_CHUNK_BYTES)
            .expect("oversized item becomes a bounded placeholder instead of failing");
        let mut seqs = Vec::new();
        let mut saw_placeholder = false;
        for frame in frames {
            assert!(frame.len() < MAX_LINE_BYTES, "frame still fits the wire limit");
            let parsed: Response = serde_json::from_str(&frame).unwrap();
            if let Response::Event { items, .. } = parsed {
                for item in items {
                    seqs.push(item.seq);
                    if item.record.as_ref().and_then(|r| r.get("type")).and_then(Value::as_str)
                        == Some("mt_event_truncated")
                    {
                        saw_placeholder = true;
                    }
                }
            }
        }
        assert_eq!(seqs, vec![1, 2, 3], "seqs stay contiguous with no gap at oversized item");
        assert!(saw_placeholder, "seq 2 must carry the explicit truncation placeholder");
    }

    #[test]
    fn idempotent_op_failure_is_not_cached_and_concurrent_waiter_sees_real_error() {
        let dir = std::env::temp_dir().join(format!(
            "mt-op-state-test-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let state = Arc::new(Mutex::new(test_session_state(&dir)));
        let calls = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let first_calls = Arc::clone(&calls);
        let first_state = Arc::clone(&state);
        let first_release = Arc::clone(&release);
        let first = thread::spawn(move || {
            execute_idempotent(&first_state, Some("op-fail"), move || {
                first_calls.fetch_add(1, AtomicOrdering::SeqCst);
                while !first_release.load(AtomicOrdering::SeqCst) {
                    thread::sleep(Duration::from_millis(5));
                }
                Err("first write failed".to_string())
            })
        });
        // Second caller arrives while first is in flight: it must wait for the
        // real first outcome, not return duplicate success.
        thread::sleep(Duration::from_millis(40));
        let second_state = Arc::clone(&state);
        let second_calls = Arc::clone(&calls);
        let second = thread::spawn(move || {
            execute_idempotent(&second_state, Some("op-fail"), || {
                second_calls.fetch_add(1, AtomicOrdering::SeqCst);
                Ok(())
            })
        });
        thread::sleep(Duration::from_millis(40));
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 1, "only one in-flight execution");
        release.store(true, AtomicOrdering::SeqCst);
        assert_eq!(first.join().unwrap(), Err("first write failed".to_string()));
        assert_eq!(
            second.join().unwrap(),
            Err("first write failed".to_string()),
            "concurrent waiter receives the first execution's real failure"
        );
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);

        // After failure the op id is not in the completed set: a later retry runs again.
        let third = execute_idempotent(&state, Some("op-fail"), || {
            calls.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(())
        });
        assert_eq!(third, Ok(false), "post-failure retry re-executes for real");
        let fourth = execute_idempotent(&state, Some("op-fail"), || {
            calls.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(())
        });
        assert_eq!(fourth, Ok(true), "successful op is deduplicated afterwards");
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 2, "only two real executions total");
    }

    fn test_session_state(dir: &std::path::Path) -> SessionState {
        SessionState {
            log: SessionEventLog::new(
                dir,
                "op-state-unit",
                super::super::session_buf::PreSpawnWatermark::default(),
                SessionLogConfig::default(),
            ),
            subscribers: HashMap::new(),
            op_done: HashSet::new(),
            op_order: VecDeque::new(),
            op_inflight: HashMap::new(),
            running: true,
            working: false,
            exit_emitted: false,
            pid: 1,
            code: None,
            stderr: Vec::new(),
            model: None,
            permission: None,
            developer_instructions: None,
            thread_id: None,
        }
    }
}
