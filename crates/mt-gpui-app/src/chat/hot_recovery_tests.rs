//! Headless end-to-end regression tests for PR3 hot recovery:
//! real `AgentHost` + `RemoteChatBackend` + mock CLI subprocesses + engine state +
//! `HotCheckpointV1` + Level 1-4 recovery planning + close semantics.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use mt_core::agent_host::{
    AgentHost, AgentHostConfig, ChatBackend, HostSnapshot, LiveSessionSummary, RemoteChatBackend,
    SessionLogConfig,
};
use mt_core::chat_process::{ChatEventSink, ChatProcessInfo, ChatRpcEvent};

use super::engine::{
    AgentKind, ChatSessionState, Effect,
};
use super::hot_checkpoint::{
    self, HotCheckpointV1, HotRecoveryLevel,
};
use super::session_rules::{fresh_spec, new_session_id};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn new(label: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "mt-hot-e2e-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct HostHarness {
    root: TempRoot,
    data: PathBuf,
    host: Option<AgentHost>,
}

impl HostHarness {
    fn new(label: &str, config: Option<AgentHostConfig>) -> Self {
        let root = TempRoot::new(label);
        let data = root.path.join("data");
        let host = match config {
            Some(config) => AgentHost::start_with_config(&data, config).unwrap(),
            None => AgentHost::start(&data).unwrap(),
        };
        Self {
            root,
            data,
            host: Some(host),
        }
    }

    fn data(&self) -> &Path {
        &self.data
    }

    fn work(&self, name: &str) -> PathBuf {
        self.root.path.join(name)
    }
}

impl Drop for HostHarness {
    fn drop(&mut self) {
        if let Some(host) = self.host.take() {
            host.shutdown();
            host.wait();
        }
    }
}

fn mock_dir() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("mt-gpui-hot-mock-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let script = dir.join("mock-agent.mjs");
        std::fs::write(&script, MOCK_AGENT_JS).unwrap();
        for name in ["pi", "claude", "codex"] {
            let shim = dir.join(format!("{name}.cmd"));
            let body = format!("@node \"{}\" %*\r\n", script.display());
            std::fs::write(shim, body).unwrap();
        }
        let current = std::env::var_os("PATH").unwrap_or_default();
        let paths = std::iter::once(dir.clone()).chain(std::env::split_paths(&current));
        std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
        dir
    })
}

fn write_mock_config(work: &Path, config: Value) {
    let _ = mock_dir();
    std::fs::create_dir_all(work).unwrap();
    std::fs::write(work.join("mock-agent.json"), config.to_string()).unwrap();
}

const MOCK_AGENT_JS: &str = r##"
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';

const cfg = JSON.parse(fs.readFileSync(path.join(process.cwd(), 'mock-agent.json'), 'utf8'));
const out = (obj) => process.stdout.write(JSON.stringify(obj) + '\n');
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const pending = [];
let waiter = null;
readline.createInterface({ input: process.stdin }).on('line', (line) => {
  if (waiter) {
    const resolve = waiter;
    waiter = null;
    resolve(line);
  } else {
    pending.push(line);
  }
});
const nextLine = () => pending.length > 0
  ? Promise.resolve(pending.shift())
  : new Promise((resolve) => { waiter = resolve; });
const parse = (line) => { try { return JSON.parse(line); } catch { return {}; } };
async function waitFor(pred) {
  for (;;) {
    const value = parse(await nextLine());
    if (pred(value)) return value;
  }
}

const scenario = cfg.scenario;
if (scenario === 'ui_stream') {
  await waitFor((v) => v.type === 'prompt' || v.type === 'user');
  out({ type: 'message_start', message: { role: 'assistant', content: [] } });
  const chunks = cfg.chunks ?? ['Hello ', 'from ', 'host'];
  for (const chunk of chunks) {
    await sleep(cfg.delayMs ?? 80);
    out({ type: 'message_update', assistantMessageEvent: { type: 'text_delta', delta: chunk } });
  }
  out({ type: 'message_end', message: { role: 'assistant', stopReason: 'stop', content: [{ type: 'text', text: chunks.join('') }] } });
  out({ type: 'agent_end', willRetry: false, messages: [] });
  out({ type: 'agent_settled' });
  for (;;) await nextLine();
} else if (scenario === 'ui_approval_claude') {
  await waitFor((v) => v.type === 'user');
  if (cfg.delayMs) await sleep(cfg.delayMs);
  out({ type: 'control_request', request_id: 'req-1', request: { subtype: 'can_use_tool', tool_name: 'Bash', input: { command: 'echo ok' } } });
  if (cfg.approvalLog) fs.appendFileSync(cfg.approvalLog, 'approval\n');
  for (let i = 0; i < (cfg.filler ?? 0); i += 1) {
    out({ type: 'message_update', assistantMessageEvent: { type: 'text_delta', delta: 'filler-' + i } });
  }
  await waitFor((v) => v.type === 'control_response' && v.response?.request_id === 'req-1');
  out({ type: 'result', subtype: 'success', is_error: false, result: 'approved' });
  for (;;) await nextLine();
} else if (scenario === 'ui_tool_claude') {
  await waitFor((v) => v.type === 'user');
  out({ type: 'assistant', message: { id: 'm1', role: 'assistant', content: [{ type: 'text', text: 'running tool' }, { type: 'tool_use', id: 'tc_1', name: 'Bash', input: { command: 'echo ok' } }] } });
  await sleep(cfg.delayMs ?? 200);
  out({ type: 'user', message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'tc_1', content: [{ type: 'text', text: 'tool output ok' }] }] } });
  out({ type: 'assistant', message: { id: 'm2', role: 'assistant', content: [{ type: 'text', text: 'all done' }] } });
  out({ type: 'result', subtype: 'success', is_error: false, result: 'done' });
  for (;;) await nextLine();
} else if (scenario === 'ui_compact_pi') {
  await waitFor((v) => v.type === 'compact');
  out({ type: 'compaction_start' });
  await sleep(cfg.delayMs ?? 200);
  out({ type: 'compaction_end', reason: 'manual', result: { tokensBefore: 1000, estimatedTokensAfter: 400, summary: 'short summary' } });
  for (;;) await nextLine();
} else if (scenario === 'ui_steer_pi') {
  await waitFor((v) => v.type === 'prompt');
  out({ type: 'message_start', message: { role: 'assistant', content: [] } });
  out({ type: 'message_update', assistantMessageEvent: { type: 'text_delta', delta: 'A' } });
  const steer = await waitFor((v) => v.type === 'prompt' && v.streamingBehavior === 'steer');
  await sleep(cfg.delayMs ?? 150);
  out({ type: 'response', command: 'prompt', id: steer.id, success: true, data: { disposition: 'started' } });
  out({ type: 'message_update', assistantMessageEvent: { type: 'text_delta', delta: 'B' } });
  out({ type: 'message_end', message: { role: 'assistant', stopReason: 'stop', content: [{ type: 'text', text: 'AB' }] } });
  out({ type: 'agent_end', willRetry: false, messages: [] });
  out({ type: 'agent_settled' });
  for (;;) await nextLine();
} else if (scenario === 'hold') {
  for (;;) await nextLine();
}
"##;

fn channel_sink() -> (ChatEventSink, Receiver<ChatRpcEvent>) {
    let (tx, rx) = mpsc::channel();
    let sink: ChatEventSink = Arc::new(move |event| {
        let _ = tx.send(event);
    });
    (sink, rx)
}

fn apply_event(state: &mut ChatSessionState, event: ChatRpcEvent, last_seq: &mut u64) -> Vec<Effect> {
    let (seq, event) = match event {
        ChatRpcEvent::Sequenced { seq, event } => (Some(seq), *event),
        other => (None, other),
    };
    let effects = match event {
        ChatRpcEvent::Batch { records } => state.apply_batch(&records),
        ChatRpcEvent::Stderr { line } => {
            state.on_stderr(&line);
            Vec::new()
        }
        ChatRpcEvent::Bad { line, error } => {
            state.on_bad(&line, &error);
            Vec::new()
        }
        ChatRpcEvent::Exit { code } => {
            state.on_exit(code);
            Vec::new()
        }
        ChatRpcEvent::Sequenced { .. } => Vec::new(),
    };
    if let Some(seq) = seq {
        *last_seq = (*last_seq).max(seq);
    }
    effects
}

fn drain_until(
    rx: &Receiver<ChatRpcEvent>,
    state: &mut ChatSessionState,
    last_seq: &mut u64,
    timeout: Duration,
    mut ready: impl FnMut(&ChatSessionState) -> bool,
) -> Vec<Effect> {
    let deadline = Instant::now() + timeout;
    let mut effects = Vec::new();
    while !ready(state) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok(event) => effects.extend(apply_event(state, event, last_seq)),
            Err(_) => break,
        }
    }
    effects
}

fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    check()
}

fn execute_send_effects(backend: &RemoteChatBackend, tab: &str, agent: &str, effects: Vec<Effect>) {
    for effect in effects {
        match effect {
            Effect::SendPrompt { text, .. } => backend.send_prompt(tab, agent, &text).unwrap(),
            Effect::SendLine(line) => backend.send(tab, &line).unwrap(),
            Effect::SendPromptImages { text, images, .. } => {
                let line = super::build_send_payload_with_images(
                    AgentKind::from_command(agent).unwrap(),
                    &text,
                    &images,
                );
                backend.send(tab, &line).unwrap();
            }
            Effect::Abort { .. } | Effect::Close { .. } => {}
        }
    }
}

fn snapshot_for(backend: &RemoteChatBackend, tab_id: &str) -> (HostSnapshot, LiveSessionSummary) {
    let snapshot = backend.host_snapshot().unwrap();
    let summary = snapshot
        .sessions
        .get(tab_id)
        .cloned()
        .expect("live session summary");
    (snapshot, summary)
}

fn save_checkpoint(
    data: &Path,
    backend: &RemoteChatBackend,
    tab_id: &str,
    last_seq: u64,
    state: &ChatSessionState,
) -> HotCheckpointV1 {
    let instance_id = backend
        .session_instance_id(tab_id)
        .expect("session instance id");
    let checkpoint = HotCheckpointV1::capture(
        backend.host_epoch(),
        instance_id,
        last_seq,
        state,
    );
    hot_checkpoint::save(data, &checkpoint).unwrap();
    checkpoint
}

fn pi_text(state: &ChatSessionState) -> String {
    state
        .messages
        .iter()
        .filter(|m| m.role == mt_gpui_chat::view::state::Role::Assistant)
        .map(|m| m.text.clone())
        .collect::<String>()
}

#[test]
fn hot_recovery_level2_streaming_text_has_zero_loss_and_zero_duplicate_bubbles() {
    let harness = HostHarness::new("stream", None);
    let work = harness.work("work");
    write_mock_config(
        &work,
        json!({"scenario": "ui_stream", "chunks": ["Hello ", "from ", "host"], "delayMs": 100}),
    );
    let tab = "tab-stream";
    let spec = fresh_spec(tab, AgentKind::Pi, &work.display().to_string(), &new_session_id());
    let backend = RemoteChatBackend::new(harness.data().to_path_buf());
    let (sink, rx) = channel_sink();
    backend.open(spec, sink).unwrap();
    let mut state = ChatSessionState::new(tab, AgentKind::Pi, work.display().to_string());
    state.set_started();
    let mut last_seq = 0u64;
    let effects = state.send("go");
    execute_send_effects(&backend, tab, "pi", effects);
    drain_until(&rx, &mut state, &mut last_seq, Duration::from_secs(4), |state| {
        state.messages.iter().any(|m| m.role == mt_gpui_chat::view::state::Role::Assistant && m.text.contains("Hello "))
    });
    assert!(pi_text(&state).starts_with("Hello "), "partial stream: {:?}", state.messages);
    let checkpoint = save_checkpoint(harness.data(), &backend, tab, last_seq, &state);
    assert_eq!(checkpoint.version, 1);
    assert_eq!(checkpoint.tab_id, tab);
    assert!(checkpoint.busy);
    backend.disconnect();
    drop(backend);
    assert!(
        wait_until(Duration::from_secs(4), || {
            let probe = RemoteChatBackend::new(harness.data().to_path_buf());
            probe
                .host_snapshot()
                .ok()
                .and_then(|s| s.sessions.get(tab).cloned())
                .is_some_and(|s| s.latest_seq > last_seq)
        }),
        "host should finish the stream after UI disconnect"
    );

    let backend2 = RemoteChatBackend::new(harness.data().to_path_buf());
    let (snapshot, summary) = snapshot_for(&backend2, tab);
    let plan = hot_checkpoint::plan_recovery(harness.data(), snapshot.host_epoch, &summary);
    assert_eq!(plan.level, HotRecoveryLevel::Level2Checkpoint, "{plan:?}");
    let restored_cp = plan.checkpoint.as_ref().expect("checkpoint loaded");
    assert_eq!(restored_cp.last_applied_seq, last_seq);

    let mut state2 = ChatSessionState::new(tab, AgentKind::Pi, work.display().to_string());
    hot_checkpoint::apply_base_state(&mut state2, AgentKind::Pi, &plan, None);
    assert!(state2.started);
    assert!(pi_text(&state2).starts_with("Hello "));

    let (sink2, rx2) = channel_sink();
    let info = backend2.attach_hot(tab, plan.attach_after_seq, sink2).unwrap();
    assert!(!info.overflow);
    let mut last_seq2 = plan.attach_after_seq;
    drain_until(&rx2, &mut state2, &mut last_seq2, Duration::from_secs(4), |state| {
        !state.busy && pi_text(state).contains("host")
    });
    assert_eq!(pi_text(&state2), "Hello from host");
    let assistant_rows = state2
        .messages
        .iter()
        .filter(|m| m.role == mt_gpui_chat::view::state::Role::Assistant)
        .count();
    assert_eq!(assistant_rows, 1, "no duplicate assistant bubbles: {:?}", state2.messages);
    assert_eq!(
        state2
            .messages
            .iter()
            .filter(|m| m.role == mt_gpui_chat::view::state::Role::User && m.text == "go")
            .count(),
        1,
        "user bubble not duplicated"
    );
    assert!(last_seq2 >= info.latest_seq, "{last_seq2} < {}", info.latest_seq);
    backend2.disconnect();
}

#[test]
fn hot_recovery_level2_pending_approval_is_restored_once_and_level3b_overflow_recovers_it() {
    let harness = HostHarness::new("approval", None);
    let work = harness.work("work");
    write_mock_config(&work, json!({"scenario": "ui_approval_claude", "delayMs": 20}));
    let tab = "tab-approval";
    let spec = fresh_spec(tab, AgentKind::Claude, &work.display().to_string(), &new_session_id());
    let backend = RemoteChatBackend::new(harness.data().to_path_buf());
    let (sink, rx) = channel_sink();
    backend.open(spec, sink).unwrap();
    let mut state = ChatSessionState::new(tab, AgentKind::Claude, work.display().to_string());
    state.set_started();
    let mut last_seq = 0u64;
    let effects = state.send("run the command");
    execute_send_effects(&backend, tab, "claude", effects);
    drain_until(&rx, &mut state, &mut last_seq, Duration::from_secs(5), |state| {
        state.approval.is_some()
    });
    let approval = state.approval.clone().expect("Claude approval arrived");
    assert!(matches!(approval.kind, super::engine::ApprovalKind::ClaudePermission { .. }));
    let checkpoint = save_checkpoint(harness.data(), &backend, tab, last_seq, &state);
    assert!(checkpoint.approval.is_some());
    backend.disconnect();
    drop(backend);

    let backend2 = RemoteChatBackend::new(harness.data().to_path_buf());
    let (snapshot, summary) = snapshot_for(&backend2, tab);
    let plan = hot_checkpoint::plan_recovery(harness.data(), snapshot.host_epoch, &summary);
    assert!(matches!(
        plan.level,
        HotRecoveryLevel::Level1Delta | HotRecoveryLevel::Level2Checkpoint
    ));
    let mut state2 = ChatSessionState::new(tab, AgentKind::Claude, work.display().to_string());
    hot_checkpoint::apply_base_state(&mut state2, AgentKind::Claude, &plan, None);
    assert_eq!(state2.approval.as_ref().map(|a| a.title.clone()), Some(approval.title.clone()));
    let (sink2, rx2) = channel_sink();
    let info = backend2.attach_hot(tab, plan.attach_after_seq, sink2).unwrap();
    assert!(!info.overflow);
    let mut last_seq2 = plan.attach_after_seq;
    drain_until(&rx2, &mut state2, &mut last_seq2, Duration::from_millis(500), |_| false);
    assert_eq!(state2.approval.as_ref().map(|a| a.title.clone()), Some(approval.title));
    assert_eq!(
        state2
            .messages
            .iter()
            .filter(|m| m.text.contains("requires approval") || m.text.to_ascii_lowercase().contains("permission"))
            .count(),
        0
    );
    backend2.disconnect();

    // Level 3b: tiny ring + no spill, no checkpoint -> overflow attach must carry
    // the pending approval record and applying it must be idempotent.
    let overflow_harness = HostHarness::new(
        "approval-overflow",
        Some(AgentHostConfig {
            idle_exit: Duration::from_secs(60),
            watchdog_interval: Duration::from_millis(20),
            log_config: SessionLogConfig {
                ring_max_entries: 2,
                ring_max_bytes: 64,
                spill_max_bytes: 0,
            },
            enable_orchestration: false,
            install_orchestration_global: false,
        }),
    );
    let overflow_work = overflow_harness.work("work");
    write_mock_config(
        &overflow_work,
        json!({"scenario": "ui_approval_claude", "delayMs": 10, "filler": 8}),
    );
    let overflow_tab = "tab-overflow";
    let overflow_spec = fresh_spec(
        overflow_tab,
        AgentKind::Claude,
        &overflow_work.display().to_string(),
        &new_session_id(),
    );
    let overflow_backend = RemoteChatBackend::new(overflow_harness.data().to_path_buf());
    let (overflow_sink, _overflow_rx) = channel_sink();
    overflow_backend.open(overflow_spec, overflow_sink).unwrap();
    overflow_backend
        .send_prompt(overflow_tab, "claude", "run the command")
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || {
            let snapshot = overflow_backend.host_snapshot().ok();
            snapshot
                .and_then(|s| s.sessions.get(overflow_tab).cloned())
                .is_some_and(|s| {
                    s.pending_approval_record.is_some() && s.oldest_available_seq > 1
                })
        }),
        "tiny ring must overflow with pending approval retained"
    );
    let snapshot = overflow_backend.host_snapshot().unwrap();
    let summary = snapshot.sessions.get(overflow_tab).cloned().unwrap();
    assert!(summary.latest_seq > 1);
    let plan = hot_checkpoint::plan_recovery(overflow_harness.data(), snapshot.host_epoch, &summary);
    assert_eq!(plan.level, HotRecoveryLevel::Level3bOverflow, "{plan:?}");
    assert!(plan.checkpoint.is_none());
    let mut overflow_state = ChatSessionState::new(
        overflow_tab,
        AgentKind::Claude,
        overflow_work.display().to_string(),
    );
    hot_checkpoint::apply_base_state(
        &mut overflow_state,
        AgentKind::Claude,
        &plan,
        None,
    );
    assert!(overflow_state
        .messages
        .iter()
        .any(|m| m.text.contains("Reconnected after crash")));
    let (overflow_sink2, _overflow_rx2) = channel_sink();
    let info = overflow_backend
        .attach_hot(overflow_tab, 0, overflow_sink2)
        .unwrap();
    assert!(info.overflow);
    let record = info
        .pending_approval_record
        .clone()
        .expect("overflow attach carries pendingApprovalRecord");
    assert_eq!(record["type"], "control_request");
    let first_effects = overflow_state.apply_pending_approval_record(&record);
    assert!(overflow_state.approval.is_some());
    let second_effects = overflow_state.apply_pending_approval_record(&record);
    assert!(second_effects.is_empty(), "{first_effects:?}");
    assert!(matches!(
        overflow_state.approval.as_ref().map(|a| &a.kind),
        Some(super::engine::ApprovalKind::ClaudePermission { .. })
    ));
    overflow_backend.disconnect();
}

#[test]
fn hot_recovery_level2_compact_in_progress_finishes_once() {
    let harness = HostHarness::new("compact", None);
    let work = harness.work("work");
    write_mock_config(&work, json!({"scenario": "ui_compact_pi", "delayMs": 250}));
    let tab = "tab-compact";
    let spec = fresh_spec(tab, AgentKind::Pi, &work.display().to_string(), &new_session_id());
    let backend = RemoteChatBackend::new(harness.data().to_path_buf());
    let (sink, _rx) = channel_sink();
    backend.open(spec, sink).unwrap();
    let mut state = ChatSessionState::new(tab, AgentKind::Pi, work.display().to_string());
    state.set_started();
    let last_seq = 0u64;
    let effects = state
        .run_own_command("/compact", false)
        .expect("compact command");
    execute_send_effects(&backend, tab, "pi", effects);
    assert!(state.compacting);
    assert_eq!(
        state.messages.iter().filter(|m| m.text == "Compacting conversation…").count(),
        1
    );
    let checkpoint = save_checkpoint(harness.data(), &backend, tab, last_seq, &state);
    assert!(checkpoint.compacting);
    backend.disconnect();
    drop(backend);
    assert!(
        wait_until(Duration::from_secs(4), || {
            let probe = RemoteChatBackend::new(harness.data().to_path_buf());
            probe
                .host_snapshot()
                .ok()
                .and_then(|s| s.sessions.get(tab).cloned())
                .is_some_and(|s| s.latest_seq > 0)
        }),
        "host should finish compaction after UI disconnect"
    );
    let backend2 = RemoteChatBackend::new(harness.data().to_path_buf());
    let (snapshot, summary) = snapshot_for(&backend2, tab);
    let plan = hot_checkpoint::plan_recovery(harness.data(), snapshot.host_epoch, &summary);
    assert_eq!(plan.level, HotRecoveryLevel::Level2Checkpoint);
    let mut state2 = ChatSessionState::new(tab, AgentKind::Pi, work.display().to_string());
    hot_checkpoint::apply_base_state(&mut state2, AgentKind::Pi, &plan, None);
    assert!(state2.compacting);
    assert_eq!(
        state2.messages.iter().filter(|m| m.text == "Compacting conversation…").count(),
        1
    );
    let (sink2, rx2) = channel_sink();
    let info = backend2.attach_hot(tab, plan.attach_after_seq, sink2).unwrap();
    assert!(!info.overflow);
    let mut last_seq2 = plan.attach_after_seq;
    drain_until(&rx2, &mut state2, &mut last_seq2, Duration::from_secs(4), |state| {
        !state.compacting
    });
    assert!(!state2.compacting);
    let compacted = state2
        .messages
        .iter()
        .filter(|m| m.text.starts_with("Context compacted"))
        .count();
    assert_eq!(compacted, 1, "compaction result must appear once: {:?}", state2.messages);
    assert_eq!(
        state2.messages.iter().filter(|m| m.text == "Compacting conversation…").count(),
        1,
        "compaction notice must not duplicate"
    );
    backend2.disconnect();
}

#[test]
fn hot_recovery_level2_steer_in_flight_and_local_queue_survive() {
    let harness = HostHarness::new("steer", None);
    let work = harness.work("work");
    write_mock_config(&work, json!({"scenario": "ui_steer_pi", "delayMs": 200}));
    let tab = "tab-steer";
    let spec = fresh_spec(tab, AgentKind::Pi, &work.display().to_string(), &new_session_id());
    let backend = RemoteChatBackend::new(harness.data().to_path_buf());
    let (sink, rx) = channel_sink();
    backend.open(spec, sink).unwrap();
    let mut state = ChatSessionState::new(tab, AgentKind::Pi, work.display().to_string());
    state.set_started();
    let mut last_seq = 0u64;
    let effects = state.send("first");
    execute_send_effects(&backend, tab, "pi", effects);
    drain_until(&rx, &mut state, &mut last_seq, Duration::from_secs(4), |state| {
        pi_text(state).contains('A')
    });
    assert!(pi_text(&state).contains('A'), "{:?}", state.messages);
    let queued = state.send("local queue item");
    assert!(queued.is_empty(), "busy session queues locally");
    assert_eq!(state.queue.len(), 1);
    let steer_effects = state.steer("mid turn steer");
    assert!(matches!(steer_effects.as_slice(), [Effect::SendLine(_)]));
    execute_send_effects(&backend, tab, "pi", steer_effects);
    let steer_ids: Vec<String> = state.pi_steer_request_ids.iter().cloned().collect();
    assert_eq!(steer_ids.len(), 1);
    let checkpoint = save_checkpoint(harness.data(), &backend, tab, last_seq, &state);
    assert_eq!(checkpoint.pi_steer_request_ids.len(), 1);
    assert_eq!(checkpoint.queue.len(), 1);
    backend.disconnect();
    drop(backend);
    assert!(
        wait_until(Duration::from_secs(4), || {
            let probe = RemoteChatBackend::new(harness.data().to_path_buf());
            probe
                .host_snapshot()
                .ok()
                .and_then(|s| s.sessions.get(tab).cloned())
                .is_some_and(|s| s.latest_seq > last_seq)
        }),
        "host should process the steer request after UI disconnect"
    );
    let backend2 = RemoteChatBackend::new(harness.data().to_path_buf());
    let (snapshot, summary) = snapshot_for(&backend2, tab);
    let plan = hot_checkpoint::plan_recovery(harness.data(), snapshot.host_epoch, &summary);
    assert_eq!(plan.level, HotRecoveryLevel::Level2Checkpoint);
    let mut state2 = ChatSessionState::new(tab, AgentKind::Pi, work.display().to_string());
    hot_checkpoint::apply_base_state(&mut state2, AgentKind::Pi, &plan, None);
    assert_eq!(state2.pi_steer_request_ids.len(), 1);
    assert!(state2.pi_steer_request_ids.contains(&steer_ids[0]));
    assert_eq!(state2.queue.len(), 1);
    assert_eq!(state2.queue[0].text, "local queue item");
    let (sink2, rx2) = channel_sink();
    let info = backend2.attach_hot(tab, plan.attach_after_seq, sink2).unwrap();
    assert!(!info.overflow);
    let mut last_seq2 = plan.attach_after_seq;
    let replay_effects = drain_until(&rx2, &mut state2, &mut last_seq2, Duration::from_secs(4), |state| {
        state.pi_steer_request_ids.is_empty() && !state.busy
    });
    assert!(state2.pi_steer_request_ids.is_empty(), "steer ack matched after reconnect");
    assert!(pi_text(&state2).contains("AB"), "{:?}", state2.messages);
    let assistant_rows = state2
        .messages
        .iter()
        .filter(|m| m.role == mt_gpui_chat::view::state::Role::Assistant)
        .count();
    assert_eq!(assistant_rows, 1);
    // The queued item is drained by the engine after the replayed settle; the
    // checkpoint preserved it until that point.
    assert!(
        replay_effects.iter().any(|e| matches!(e, Effect::SendPrompt { text, .. } if text == "local queue item")),
        "{replay_effects:?}"
    );
    backend2.disconnect();
}

#[test]
fn hot_checkpoint_corruption_version_mismatch_and_level4_cleanup_degrade_silently() {
    let root = TempRoot::new("checkpoint-io");
    let data = root.path.join("data");
    let tab = "tab-corrupt";
    let mut state = ChatSessionState::new(tab, AgentKind::Pi, data.display().to_string());
    state.set_started();
    state.push_assistant_delta("partial");
    let image = mt_gpui_chat::model::types::ChatImage::new("QUJDRA==", "image/png");
    state.messages.push(
        mt_gpui_chat::view::state::ChatMessage::new(
            mt_gpui_chat::view::state::Role::User,
            "pic",
        )
        .with_images(vec![image]),
    );
    let checkpoint = HotCheckpointV1::capture(42, "inst-1".into(), 7, &state);
    hot_checkpoint::save(&data, &checkpoint).unwrap();
    let loaded = hot_checkpoint::load(&data, tab).expect("valid checkpoint loads");
    assert_eq!(loaded.last_applied_seq, 7);
    let path = hot_checkpoint::checkpoint_path_in(&data, tab).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("QUJDRA=="), "base64 image payload is stripped");
    let loaded_messages = &loaded.messages;
    assert!(
        loaded_messages
            .iter()
            .all(|m| m.images.is_empty()),
        "restored checkpoint strips large image entities"
    );

    // Corrupt JSON -> silent None, Level 3a plan.
    std::fs::write(&path, "{ not json").unwrap();
    assert!(hot_checkpoint::load(&data, tab).is_none());
    let summary = LiveSessionSummary {
        tab_id: tab.into(),
        instance_id: "inst-1".into(),
        live: true,
        working: false,
        latest_seq: 10,
        oldest_available_seq: 1,
        ..Default::default()
    };
    let plan = hot_checkpoint::plan_recovery(&data, 42, &summary);
    assert_eq!(plan.level, HotRecoveryLevel::Level3aFullReplay);
    assert!(plan.checkpoint.is_none());

    // Version mismatch -> silent None even if JSON is otherwise valid.
    let mut future = loaded;
    future.version = 99;
    std::fs::write(&path, serde_json::to_string(&future).unwrap()).unwrap();
    assert!(hot_checkpoint::load(&data, tab).is_none());
    assert_eq!(
        hot_checkpoint::plan_recovery(&data, 42, &summary).level,
        HotRecoveryLevel::Level3aFullReplay
    );

    // Host epoch mismatch -> Level 3a.
    let mut stale_epoch = HotCheckpointV1::capture(1, "inst-1".into(), 7, &state);
    stale_epoch.version = 1;
    hot_checkpoint::save(&data, &stale_epoch).unwrap();
    assert_eq!(
        hot_checkpoint::plan_recovery(&data, 42, &summary).level,
        HotRecoveryLevel::Level3aFullReplay
    );

    // Level 4 cold: not live -> cold plan, cleanup removes the file.
    let cold_summary = LiveSessionSummary {
        live: false,
        ..summary.clone()
    };
    let cold = hot_checkpoint::plan_recovery(&data, 42, &cold_summary);
    assert_eq!(cold.level, HotRecoveryLevel::Level4Cold);
    hot_checkpoint::remove(&data, tab);
    assert!(!path.exists());
}

#[test]
fn hot_recovery_defers_claude_and_pi_handshakes_while_busy_or_compacting() {
    for agent in [AgentKind::Claude, AgentKind::Pi] {
        let mut state = ChatSessionState::new("tab", agent, "C:/work");
        state.set_started();
        state.busy = true;
        let info = ChatProcessInfo {
            tab_id: "tab".into(),
            reused: true,
            pid: 1,
            developer_instructions: None,
            thread_id: None,
        };
        assert!(state.startup_handshake_requests(&info).is_empty());
        assert!(state.handshake_deferred);
        state.note_busy(false);
        let deferred = state.take_deferred_handshake_requests();
        assert!(!deferred.is_empty(), "{agent:?} probes should resume after turn");
        assert!(state.startup_handshake_requests(&info).len() >= 1);
    }
}

#[test]
fn keep_and_close_disconnects_only_while_kill_and_close_ends_host_sessions() {
    let harness = HostHarness::new("close", None);
    let work = harness.work("work");
    write_mock_config(&work, json!({"scenario": "hold"}));
    let tab = "tab-close";
    let spec = fresh_spec(tab, AgentKind::Pi, &work.display().to_string(), &new_session_id());
    let backend = RemoteChatBackend::new(harness.data().to_path_buf());
    let (sink, _rx) = channel_sink();
    let info = backend.open(spec, sink).unwrap();
    let pid = info.pid;
    assert!(pid > 0);
    let snapshot = backend.host_snapshot().unwrap();
    assert_eq!(snapshot.sessions.get(tab).map(|s| s.live), Some(true));

    // KeepAndClose: UI disconnects and writes a checkpoint, host + child survive.
    let cp = save_checkpoint(
        harness.data(),
        &backend,
        tab,
        0,
        &ChatSessionState::new(tab, AgentKind::Pi, work.display().to_string()),
    );
    assert!(hot_checkpoint::load(harness.data(), tab).is_some());
    assert_eq!(cp.tab_id, tab);
    backend.disconnect();
    drop(backend);
    std::thread::sleep(Duration::from_millis(80));
    let keep_alive = RemoteChatBackend::new(harness.data().to_path_buf());
    let after_keep = keep_alive.host_snapshot().unwrap();
    assert_eq!(
        after_keep.sessions.get(tab).map(|s| s.live),
        Some(true),
        "KeepAndClose must not kill the host session"
    );
    assert_eq!(after_keep.sessions.get(tab).map(|s| s.pid), Some(pid));
    let (sink2, _rx2) = channel_sink();
    assert!(keep_alive.attach_hot(tab, 0, sink2).is_ok());
    keep_alive.disconnect();

    // KillAndClose: shutdown_all ends every host session and its child tree.
    let killer = RemoteChatBackend::new(harness.data().to_path_buf());
    killer.shutdown_all();
    let ended = wait_until(Duration::from_secs(5), || {
        let probe = RemoteChatBackend::new(harness.data().to_path_buf());
        probe
            .host_snapshot()
            .ok()
            .is_some_and(|snapshot| snapshot.sessions.get(tab).map(|s| s.live) != Some(true))
    });
    assert!(ended, "KillAndClose must close host sessions");
    #[cfg(windows)]
    {
        let still_alive = wait_until(Duration::from_secs(3), || {
            !mt_core::agent_process::read_process_table()
                .iter()
                .any(|row| row.pid == pid)
        });
        assert!(still_alive, "KillAndClose must terminate the child process {pid}");
    }
}

#[test]
fn hot_recovery_level2_tool_call_running_completes_the_same_card() {
    let harness = HostHarness::new("tool", None);
    let work = harness.work("work");
    write_mock_config(&work, json!({"scenario": "ui_tool_claude", "delayMs": 280}));
    let tab = "tab-tool";
    let spec = fresh_spec(tab, AgentKind::Claude, &work.display().to_string(), &new_session_id());
    let backend = RemoteChatBackend::new(harness.data().to_path_buf());
    let (sink, rx) = channel_sink();
    backend.open(spec, sink).unwrap();
    let mut state = ChatSessionState::new(tab, AgentKind::Claude, work.display().to_string());
    state.set_started();
    let mut last_seq = 0u64;
    let effects = state.send("run tool");
    execute_send_effects(&backend, tab, "claude", effects);
    let is_running_tool = |state: &ChatSessionState| {
        state.messages.iter().any(|m| {
            m.role == mt_gpui_chat::view::state::Role::Tool
                && m.tool.as_ref().is_some_and(|t| t.id == "tc_1" && t.running)
        })
    };
    drain_until(&rx, &mut state, &mut last_seq, Duration::from_secs(4), is_running_tool);
    assert!(is_running_tool(&state), "tool card should be running: {:?}", state.messages);
    assert_eq!(state.tool_names.get("tc_1").map(String::as_str), Some("Bash"));
    let checkpoint = save_checkpoint(harness.data(), &backend, tab, last_seq, &state);
    assert!(checkpoint.tool_names.contains_key("tc_1"));
    backend.disconnect();
    drop(backend);
    assert!(
        wait_until(Duration::from_secs(4), || {
            let probe = RemoteChatBackend::new(harness.data().to_path_buf());
            probe
                .host_snapshot()
                .ok()
                .and_then(|s| s.sessions.get(tab).cloned())
                .is_some_and(|s| s.latest_seq > last_seq)
        }),
        "host should finish the tool call after UI disconnect"
    );

    let backend2 = RemoteChatBackend::new(harness.data().to_path_buf());
    let (snapshot, summary) = snapshot_for(&backend2, tab);
    let plan = hot_checkpoint::plan_recovery(harness.data(), snapshot.host_epoch, &summary);
    assert_eq!(plan.level, HotRecoveryLevel::Level2Checkpoint, "{plan:?}");
    let mut state2 = ChatSessionState::new(tab, AgentKind::Claude, work.display().to_string());
    hot_checkpoint::apply_base_state(&mut state2, AgentKind::Claude, &plan, None);
    assert!(is_running_tool(&state2), "checkpoint restores running tool state");
    let (sink2, rx2) = channel_sink();
    let info = backend2.attach_hot(tab, plan.attach_after_seq, sink2).unwrap();
    assert!(!info.overflow);
    let mut last_seq2 = plan.attach_after_seq;
    drain_until(&rx2, &mut state2, &mut last_seq2, Duration::from_secs(4), |state| {
        state
            .messages
            .iter()
            .any(|m| m.role == mt_gpui_chat::view::state::Role::Assistant && m.text.contains("all done"))
    });
    let tool_rows: Vec<_> = state2
        .messages
        .iter()
        .filter(|m| m.role == mt_gpui_chat::view::state::Role::Tool)
        .collect();
    assert_eq!(tool_rows.len(), 1, "no orphan/duplicate tool bubble: {:?}", state2.messages);
    let tool = tool_rows[0].tool.as_ref().expect("tool state");
    assert_eq!(tool.id, "tc_1");
    assert_eq!(tool.name, "Bash");
    assert!(!tool.running, "replayed tool_execution_end completes the restored card");
    assert!(tool.output.contains("tool output ok"), "{:?}", tool.output);
    backend2.disconnect();
}

#[test]
fn live_delivery_restore_keeps_pending_sends_without_restart_false_positive() {
    let mut state = ChatSessionState::new("tab-delivery", AgentKind::Pi, "C:/work");
    state.set_started();
    let effects = state.send("still in flight");
    assert!(matches!(effects.as_slice(), [Effect::SendPrompt { .. }]));
    let raw = state.delivery_ledger_json().expect("ledger payload");
    let mut restored = ChatSessionState::new("tab-delivery", AgentKind::Pi, "C:/work");
    restored.restore_delivery_live(Some(&raw));
    let open = restored.delivery_status().open;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].text, "still in flight");
    assert_eq!(
        open[0].state,
        mt_gpui_chat::model::delivery::AttemptState::Pending
    );
    assert!(
        restored
            .messages
            .iter()
            .all(|m| !m.text.contains("Not confirmed after the restart")),
        "hot reattach must not emit cold restart delivery warnings"
    );
}

#[test]
fn hot_recovery_level3a_full_replay_without_checkpoint_has_zero_duplicate() {
    let harness = HostHarness::new("level3a", None);
    let work = harness.work("work");
    write_mock_config(
        &work,
        json!({"scenario": "ui_stream", "chunks": ["One ", "Two"], "delayMs": 80}),
    );
    let tab = "tab-level3a";
    let spec = fresh_spec(tab, AgentKind::Pi, &work.display().to_string(), &new_session_id());
    let backend = RemoteChatBackend::new(harness.data().to_path_buf());
    let (sink, rx) = channel_sink();
    backend.open(spec, sink).unwrap();
    let mut state = ChatSessionState::new(tab, AgentKind::Pi, work.display().to_string());
    state.set_started();
    let mut last_seq = 0u64;
    let effects = state.send("go");
    execute_send_effects(&backend, tab, "pi", effects);
    drain_until(&rx, &mut state, &mut last_seq, Duration::from_secs(4), |state| {
        pi_text(state).contains("One ")
    });
    assert!(pi_text(&state).starts_with("One "));
    // Simulate a UI crash before any HotCheckpointV1 write.
    assert!(hot_checkpoint::load(harness.data(), tab).is_none());
    backend.disconnect();
    drop(backend);
    assert!(
        wait_until(Duration::from_secs(4), || {
            let probe = RemoteChatBackend::new(harness.data().to_path_buf());
            probe
                .host_snapshot()
                .ok()
                .and_then(|s| s.sessions.get(tab).cloned())
                .is_some_and(|s| s.latest_seq > last_seq)
        }),
        "host should finish the stream"
    );
    let backend2 = RemoteChatBackend::new(harness.data().to_path_buf());
    let (snapshot, summary) = snapshot_for(&backend2, tab);
    assert_eq!(summary.oldest_available_seq, 1);
    let plan = hot_checkpoint::plan_recovery(harness.data(), snapshot.host_epoch, &summary);
    assert_eq!(plan.level, HotRecoveryLevel::Level3aFullReplay, "{plan:?}");
    let mut state2 = ChatSessionState::new(tab, AgentKind::Pi, work.display().to_string());
    hot_checkpoint::apply_base_state(&mut state2, AgentKind::Pi, &plan, None);
    let (sink2, rx2) = channel_sink();
    let info = backend2.attach_hot(tab, 0, sink2).unwrap();
    assert!(!info.overflow);
    let mut last_seq2 = 0u64;
    drain_until(&rx2, &mut state2, &mut last_seq2, Duration::from_secs(4), |state| {
        !state.busy && pi_text(state).contains("Two")
    });
    assert_eq!(pi_text(&state2), "One Two");
    assert_eq!(
        state2
            .messages
            .iter()
            .filter(|m| m.role == mt_gpui_chat::view::state::Role::Assistant)
            .count(),
        1,
        "full replay must not duplicate assistant bubbles: {:?}",
        state2.messages
    );
    assert!(last_seq2 >= info.latest_seq);
    backend2.disconnect();
}

#[test]
fn level3a_watermark_truncates_native_history_before_replay() {
    let root = TempRoot::new("watermark");
    let path = root.path.join("transcript.jsonl");
    let first = json!({
        "type": "user",
        "message": { "role": "user", "content": "first turn" }
    })
    .to_string();
    let second = json!({
        "type": "assistant",
        "message": {
            "id": "m2",
            "role": "assistant",
            "content": [{ "type": "text", "text": "second turn" }]
        }
    })
    .to_string();
    let body = format!("{first}\n{second}\n");
    std::fs::write(&path, &body).unwrap();
    let watermark = mt_core::agent_host::PreSpawnWatermark {
        path: Some(path.display().to_string()),
        bytes: (first.len() + 1) as u64,
        entries: None,
    };
    let loaded = super::engine::load_history_before_watermark(
        AgentKind::Claude,
        "conv",
        Some(&watermark),
    );
    let texts: Vec<String> = loaded.messages.iter().map(|m| m.text.clone()).collect();
    assert!(texts.iter().any(|text| text.contains("first turn")), "{texts:?}");
    assert!(
        texts.iter().all(|text| !text.contains("second turn")),
        "post-watermark history must stay in the seq replay: {texts:?}"
    );
}

#[test]
fn hot_checkpoint_messages_diff_from_fresh_view_snapshot_with_usage() {
    use mt_gpui_chat::view::state::{ChatMessage, Role};

    let root = TempRoot::new("restore-diff");
    let data = root.path.join("data");
    let tab = "tab-restore-diff";
    let mut live = ChatSessionState::new(tab, AgentKind::Claude, "C:/work");
    live.set_started();
    live.messages = vec![
        ChatMessage::new(Role::User, "question"),
        ChatMessage::new(Role::Assistant, "answer"),
    ];
    live.observe_usage(&json!({
        "input": 2856,
        "output": 1654,
        "cacheRead": 498176,
        "totalTokens": 501032,
        "contextWindow": 1000000
    }));
    let checkpoint = HotCheckpointV1::capture(42, "inst-1".into(), 2, &live);
    hot_checkpoint::save(&data, &checkpoint).unwrap();
    let summary = LiveSessionSummary {
        tab_id: tab.into(),
        instance_id: "inst-1".into(),
        live: true,
        working: false,
        latest_seq: 2,
        oldest_available_seq: 1,
        ..Default::default()
    };
    let plan = hot_checkpoint::plan_recovery(&data, 42, &summary);
    assert_eq!(plan.level, HotRecoveryLevel::Level1Delta, "{plan:?}");

    let mut restored = ChatSessionState::new(tab, AgentKind::Claude, "C:/work");
    let fresh_view_snapshot = restored.snapshot();
    hot_checkpoint::apply_base_state(&mut restored, AgentKind::Claude, &plan, None);
    assert_eq!(restored.messages.len(), 2);
    let (meter, measured) = restored.context_meter();
    assert!(measured);
    assert_eq!((meter.tokens, meter.window), (501_032, 1_000_000));
    let diff = super::engine::plan_view_diff_for_state(&fresh_view_snapshot, &restored);
    assert_eq!(diff.messages, super::engine::MessageDiff::Replace);
    assert_eq!(
        super::engine::common_message_prefix(
            &fresh_view_snapshot.messages,
            &restored.messages
        ),
        0
    );
}

#[test]
fn level3a_pi_watermark_base_history_combines_with_post_spawn_events_without_duplicates() {
    use mt_core::agent_host::PreSpawnWatermark;
    use mt_gpui_chat::view::state::{MessageStatus, Role};

    let root = TempRoot::new("pi-level3a-base");
    let conv = "550e8400-e29b-41d4-a716-446655440099";
    let pi_path = root.path.join(format!("1700000000000_{conv}.jsonl"));
    let header = json!({"type": "session", "version": 3, "id": conv, "cwd": "C:/work"}).to_string();
    let u1 = json!({
        "type": "message", "id": "e1", "parentId": null, "timestamp": "2026-11-25T01:00:00.000Z",
        "message": {"role": "user", "content": "base user question"}
    })
    .to_string();
    let a1 = json!({
        "type": "message", "id": "e2", "parentId": "e1", "timestamp": "2026-11-25T01:00:05.000Z",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "base assistant answer"}]}
    })
    .to_string();
    // Written after spawn; not covered by `bytes`.
    let post_line = json!({
        "type": "message", "id": "e3", "parentId": "e2",
        "message": {"role": "user", "content": "post spawn user prompt"}
    })
    .to_string();
    let prefix = format!("{header}\n{u1}\n{a1}\n");
    std::fs::write(&pi_path, format!("{prefix}{post_line}\n")).unwrap();

    let wm = PreSpawnWatermark {
        path: Some(pi_path.to_string_lossy().into_owned()),
        bytes: prefix.len() as u64,
        entries: Some(3),
    };

    // Case 1: session idle at recovery -> base history loaded, settled, then live replay appends once.
    let summary = LiveSessionSummary {
        tab_id: "tab-pi-base".into(),
        instance_id: "inst-pi".into(),
        live: true,
        working: false,
        latest_seq: 5,
        oldest_available_seq: 1,
        pre_spawn_watermark: Some(wm.clone()),
        ..Default::default()
    };
    let plan = hot_checkpoint::HotRecoveryPlan {
        level: HotRecoveryLevel::Level3aFullReplay,
        host_epoch: 7,
        summary,
        checkpoint: None,
        attach_after_seq: 0,
    };
    let mut state = ChatSessionState::new("tab-pi-base", AgentKind::Pi, "C:/work");
    hot_checkpoint::apply_base_state(&mut state, AgentKind::Pi, &plan, Some(conv));
    assert!(state.started);
    assert!(!state.busy);
    assert_eq!(state.messages.iter().filter(|m| m.text == "base user question").count(), 1);
    assert_eq!(state.messages.iter().filter(|m| m.text == "base assistant answer").count(), 1);
    assert!(state.messages.iter().all(|m| m.status != MessageStatus::Streaming && m.tool.as_ref().is_none_or(|t| !t.running)));

    // Post-watermark host events (a new user prompt and its reply) apply after base history.
    state.apply_record(&json!({
        "type": "message_start", "message": {"role": "user", "content": [{"type": "text", "text": "post spawn user prompt"}]}
    }));
    state.apply_record(&json!({"type": "message_start", "message": {"role": "assistant"}}));
    state.apply_record(&json!({
        "type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "post spawn reply"}
    }));
    state.apply_record(&json!({"type": "message_end", "message": {"role": "assistant", "content": [{"type": "text", "text": "post spawn reply"}]}}));
    state.apply_record(&json!({"type": "agent_settled", "aborted": false}));

    assert!(!state.busy);
    assert_eq!(state.messages.iter().filter(|m| m.text == "base user question").count(), 1, "{:?}", state.messages);
    assert_eq!(state.messages.iter().filter(|m| m.text == "base assistant answer").count(), 1, "{:?}", state.messages);
    assert_eq!(state.messages.iter().filter(|m| m.role == Role::User && m.text == "post spawn user prompt").count(), 1, "{:?}", state.messages);
    assert_eq!(state.messages.iter().filter(|m| m.role == Role::Assistant && m.text.contains("post spawn reply")).count(), 1, "{:?}", state.messages);
    assert!(state.messages.iter().all(|m| m.status != MessageStatus::Streaming));

    // Case 2: host reports the session still working -> busy is preserved, base rows stay settled.
    let working_plan = hot_checkpoint::HotRecoveryPlan {
        level: HotRecoveryLevel::Level3aFullReplay,
        host_epoch: 7,
        summary: LiveSessionSummary { working: true, ..plan.summary.clone() },
        checkpoint: None,
        attach_after_seq: 0,
    };
    let mut busy_state = ChatSessionState::new("tab-pi-base-busy", AgentKind::Pi, "C:/work");
    hot_checkpoint::apply_base_state(&mut busy_state, AgentKind::Pi, &working_plan, Some(conv));
    assert!(busy_state.started && busy_state.busy);
    assert_eq!(busy_state.messages.iter().filter(|m| m.text == "base user question").count(), 1);
    // Base history itself must not carry leftover Streaming rows even when the live session is busy.
    assert!(busy_state.messages.iter().all(|m| m.status != MessageStatus::Streaming));
    busy_state.apply_record(&json!({
        "type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "live tail"}
    }));
    assert_eq!(busy_state.messages.last().map(|m| m.text.as_str()), Some("live tail"));
    busy_state.apply_record(&json!({"type": "agent_settled", "aborted": false}));
    assert!(!busy_state.busy);
    assert!(busy_state.messages.iter().all(|m| m.status != MessageStatus::Streaming));
}
