//! A coding agent's chat process: Pi RPC, Claude Code stream-json or Codex app-server.
//! One long-lived child per tab owns line framing and per-tab bookkeeping; why the
//! main process rather than the terminal daemon is documented in `docs/chat-mode.md`.
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::ChildStdin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::lock::LockOrRecover;
/// One batch at most every 16 ms (≈60/s), the same order as a frame. Pi can emit a delta per token; forwarding each as its own IPC message would spend more time crossing the boundary than parsing.
pub(super) const BATCH_WINDOW: Duration = Duration::from_millis(16);

/// …and a ceiling, so a fast tool cannot grow one batch without bound.
pub(super) const BATCH_MAX: usize = 512;

/// How long the waiter sleeps between `try_wait` calls. It blocks on a channel as well, so a close is honored immediately; this only bounds exit detection.
pub(super) const WAIT_POLL: Duration = Duration::from_millis(50);

/// Stderr is for diagnosis, not for the transcript. The last lines are kept for the "process ended" notice; the whole stream would be unbounded.
pub(super) const STDERR_KEEP: usize = 40;

/// What the renderer asks for when it opens a chat surface. `extra_args` exists because Pi's own launch surface has flags this app has no opinion about (thinking level, for one), but every reserved flag is refused in `validate` — the app composes the command line it understands, and an unknown `--print` would turn the chat into a one-shot print and exit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatProcessSpec {
    pub tab_id: String,
    pub cwd: String,
    /// `pi`, `claude` or `codex`; omitted means `pi`, so an older caller keeps working.
    #[serde(default)]
    pub agent: Option<String>,
    /// Claude Code's permission mode, which Codex translates (`codex_policy`). Pi ignores it.
    #[serde(default)]
    pub permission: Option<String>,
    #[serde(default)]
    pub session_file: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    /// Pi only: `--fork <id>` copies that session into a new file before starting. Paired with `session_id` it names the copy, which is how "fork into another tab" gets a fresh conversation without the source tab's process noticing.
    #[serde(default)]
    pub fork_from: Option<String>,
    /// False when `session_id` names a session that does not exist yet. Claude needs `--session-id` for that; `--resume` only opens existing ones.
    pub fresh: Option<bool>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Optional Bot id: binds `MT_BOT_*` env, bot preamble and `pi-bot.ts`.
    #[serde(default)]
    pub bot_id: Option<String>,
}

/// Events a chat surface receives. `Batch` is the common case; `Bad` and `Exit` are rare enough to be their own variants.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ChatRpcEvent {
    Batch { records: Vec<Value> },
    Stderr { line: String },
    Bad { line: String, error: String },
    Exit { code: Option<i32> },
    /// Remote agent-host event annotated with its monotonic session `seq`.
    Sequenced { seq: u64, event: Box<ChatRpcEvent> },
}

/// Framework-neutral sink replacing the Tauri `Channel<ChatRpcEvent>`. The Tauri shell adapts an `ipc::Channel` onto this callback; the GPUI shell forwards onto its own event loop. `None` means the surface has gone away.
pub type ChatEventSink = Arc<dyn Fn(ChatRpcEvent) + Send + Sync>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatProcessInfo {
    pub tab_id: String,
    /// True when this call attached to an already-running process rather than spawning one. A reused process already received its startup handshake.
    #[serde(skip)]
    pub reused: bool,
    pub pid: u32,
    /// Codex only: the app's own guidance (orchestration, inline visuals) for the threads this process opens. Pi and Claude take that text as a launch flag; the app-server takes it per thread (`thread/start`, `thread/resume`), and those are the renderer's to send, so the text goes back to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub developer_instructions: Option<String>,
    /// Codex only, and only once known: the thread a running process is on. A surface that attaches to a process it did not start — a worker opened from the roster — has no other way to name it: a worker's session id is this app's, and the thread id is one Codex makes up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatProcessStatus {
    pub running: bool,
    pub pid: u32,
    pub code: Option<i32>,
    pub stderr: Vec<String>,
    /// The model flag this process was launched with, so callers can verify a picker restart actually reached the CLI rather than only the UI.
    pub model: Option<String>,
    pub permission: Option<String>,
}

/// One entry in the chat process registry table, pairing its tab id with its status.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatProcessSummary {
    pub tab_id: String,
    #[serde(flatten)]
    pub status: ChatProcessStatus,
}

#[derive(Debug, Default)]
pub(super) struct Status {
    pub(super) running: bool,
    pub(super) code: Option<i32>,
    pub(super) stderr: Vec<String>,
    pub(super) model: Option<String>,
    pub(super) permission: Option<String>,
    pub(super) working: bool,
    pub(super) last_assistant_text: String,
    pub(super) pending_control_request: Option<Value>,
    /// Codex only: the thread this process is on, the one `send_prompt` starts a turn in. Codex makes the id up (`thread/start`), so it is learned from the stream.
    pub(super) codex_thread_id: Option<String>,
    /// Codex only: why it could not open a thread, when it could not.
    pub(super) codex_thread_error: Option<String>,
    /// Codex only: the requests whose answer moves this state, still waiting for one. Only those answers move `codex_thread_id`: a `thread/fork` answer carries a thread too, and the tab that asked for it stays where it is.
    pub(self) codex_requests: Vec<(Value, CodexRequest)>,
    /// Set when a provider rate/usage limit event was observed in the current turn, preventing the trailing `TurnEnded` (which for Pi/Claude may not carry `is_error`) from immediately clearing the newly recorded `UsageLimitStop`.
    pub(super) usage_limit_hit_in_turn: bool,
    /// Error recorded for the active turn (e.g. Pi `message_end`/`turn_end` with `stopReason == "error"`, `auto_retry_end(success=false)`, or top-level `error`). Cleared on a subsequent successful turn start, recovery, or assistant text so transient errors followed by auto-retry do not fail the turn, while a turn or process ending after an unrecovered error is never marked `completed`.
    pub(super) last_turn_error: Option<String>,
    pub(super) turn_active: bool,
}

/// Everything the reader/writer/waiter threads share for one process.
pub(super) struct Shared {
    pub(super) status: Mutex<Status>,
    pub(super) stdin: Mutex<ChildStdin>,
    /// The channel belongs to whichever surface is currently showing this tab. A second `chat_open` for the same running process replaces it (the old surface is gone); it does not spawn a second process.
    pub(super) events: Mutex<Option<ChatEventSink>>,
    pub(super) tab_id: String,
    pub(super) orch_session_id: String,
    pub(super) agent: Agent,
    pub(super) is_worker: bool,
    pub(super) is_workflow_step: bool,
    pub(super) bot_id: Option<String>,
    pub(super) worker_id: Option<String>,
    /// What `ChatProcessInfo::developer_instructions` reports, kept so a surface that re-attaches gets the same text the first one did.
    pub(super) developer_instructions: Option<String>,
    /// Bot-scoped Codex MCP overrides injected into `thread/start` `params.config` without mutating `~/.codex/config.toml`.
    pub(super) codex_mcp_config: serde_json::Map<String, Value>,
    /// Temp Claude `--mcp-config` JSON file owned by this process and removed on exit.
    pub(super) claude_mcp_config_path: Mutex<Option<PathBuf>>,
}

impl Shared {
    pub(super) fn usage_limit_target_id(&self) -> &str {
        if self.is_worker {
            self.worker_id.as_deref().unwrap_or(&self.tab_id)
        } else {
            &self.orch_session_id
        }
    }
    pub(super) fn notify_approval_changed(&self, waiting: bool, tool: Option<String>) {
        if self.is_worker {
            crate::orchestration::on_worker_approval_changed(&self.tab_id, waiting, tool);
        } else if self.is_workflow_step {
            crate::host_spi::on_step_approval_changed(&self.tab_id, waiting, tool);
        }
    }
}

pub(super) fn agent_kind(agent: Agent) -> crate::host_spi::ChatAgentKind {
    match agent {
        Agent::Pi => crate::host_spi::ChatAgentKind::Pi,
        Agent::Claude => crate::host_spi::ChatAgentKind::Claude,
        Agent::Codex => crate::host_spi::ChatAgentKind::Codex,
    }
}

pub(super) struct Entry {
    pub(super) pid: u32,
    pub(super) spec: ChatProcessSpec,
    pub(super) shared: Arc<Shared>,
    /// Set by `close_and_wait`: this process is on its way out. A later `open` must spawn a fresh one rather than attach to a dying pipe.
    pub(super) closing: AtomicBool,
    /// `()` means "terminate": the waiter thread owns the `Child`, so it is the only place `kill` can be called without racing `wait`.
    pub(super) kill: Sender<()>,
}

pub(super) fn registry() -> &'static Mutex<HashMap<String, Entry>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}


/// Serialize process launches without holding the global registry lock across spawn_agent (which can take hundreds of ms on Windows). Status/close calls stay responsive while a launch is in progress.
pub(super) fn spawn_lock() -> &'static Mutex<()> {
    static SPAWN: OnceLock<Mutex<()>> = OnceLock::new();
    SPAWN.get_or_init(|| Mutex::new(()))
}

pub(super) fn emit(shared: &Shared, event: ChatRpcEvent) {
    let guard = shared.events.lock_or_recover();
    if let Some(sink) = guard.as_ref() {
        // A closed sink means the window is going away; the waiter will see the child's exit and there is nothing left to tell.
        sink(event);
    }
}


mod catalog;
mod observer;
mod path_budget;
mod single_turn;
mod spawn;
mod spec;
mod threads;
mod wire;
mod backend;

#[cfg(test)]
mod chat_process_tests;

pub use backend::InProcessChatBackend;

pub use crate::agent_policy::{
    effort_levels, normalize_effort, normalize_permission, normalize_permission_for_policy,
    validate_effort, validate_permission, CHAT_PERMISSIONS, CLAUDE_EFFORT_LEVELS,
    CODEX_EFFORT_LEVELS, DEFAULT_PERMISSION, PI_EFFORT_LEVELS,
};
pub use crate::launch_spec::{
    normalize_extra_args, normalize_launch_spec, LaunchSpecInput, LaunchSurface,
    ValidatedLaunchSpec,
};
pub use catalog::{list_codex_models, parse_pi_models, pi_models, ChatModel};
pub use single_turn::{init_host_spi, run_single_turn_resolved, ChatSingleTurnRunner};
pub use spec::{build_args, validate};
pub use wire::PromptImage;

pub(crate) use catalog::ask_once_in;
pub(crate) use path_budget::apply_path_budget_to_command;
pub(crate) use spawn::agent_program;
pub(crate) use spec::Agent;
use spec::parse_agent;

use spawn::{
    agent_guidance, merge_codex_thread_start_mcp_config, prepare_session_mcp_runtime,
    spawn_agent_with_env, visuals_dir_for, write_claude_mcp_json_temp, TempFileGuard,
};
use threads::{
    note_codex_request, read_records, read_stderr, wait_for_exit, CodexRequest,
};
use wire::{
    codex_initialize, codex_thread_request, codex_turn_request_with_images, CLAUDE_INITIALIZE,
    CODEX_INITIALIZED,
};

/// Launch inputs resolved outside `chat_process` (by the UI's plugin hooks and
/// sent over `LaunchEnvelope` to `--agent-host`). Empty MCP/env fields mean the
/// host must not consult its own plugin hooks; only guidance/visuals fall back
/// to local resolution when absent.
#[derive(Debug, Clone, Default)]
pub struct SessionLaunchContext {
    pub extra_env: Vec<(String, String)>,
    pub system_prompt: Option<String>,
    pub claude_mcp_json: Option<Value>,
    pub codex_mcp_config: serde_json::Map<String, Value>,
    pub visuals_dir: Option<PathBuf>,
}

fn coordinator_session_id(spec: &ChatProcessSpec) -> String {
    spec.session_id
        .clone()
        .filter(|session_id| !session_id.trim().is_empty())
        .unwrap_or_else(|| spec.tab_id.clone())
}

/// Resolve everything the background host needs from the UI process's plugin
/// hooks into a `LaunchEnvelope`: Bot env, preamble/guidance, per-session MCP
/// artifacts and the inline visuals directory.
pub fn resolve_launch_envelope(spec: ChatProcessSpec) -> crate::agent_host::LaunchEnvelope {
    let mut envelope = crate::agent_host::LaunchEnvelope::from_spec(spec);
    let Ok(agent) = parse_agent(&envelope.spec) else {
        return envelope;
    };
    let bot_id = envelope
        .spec
        .bot_id
        .clone()
        .filter(|id| !id.trim().is_empty());
    let session_id = coordinator_session_id(&envelope.spec);
    match bot_id.as_deref() {
        Some(id) => {
            crate::host_spi::record_bot_session_identity(&session_id, Some(id));
            crate::host_spi::record_bot_session_identity(&envelope.spec.tab_id, Some(id));
        }
        None if crate::host_spi::is_bot_or_inherited_session(&session_id) => {
            let inherited = crate::host_spi::resolve_session_bot_id(&session_id);
            crate::host_spi::record_bot_session_identity(&session_id, inherited.as_deref());
        }
        None => {
            crate::host_spi::record_non_bot_session_identity(&session_id);
            crate::host_spi::record_non_bot_session_identity(&envelope.spec.tab_id);
        }
    }
    let orch = crate::orchestration::LaunchContext::coordinator(session_id);
    let visuals_dir = visuals_dir_for(&envelope.spec, true);
    envelope.extra_env = crate::orchestration::env_for_launch(&orch)
        .into_iter()
        .filter(|(key, _)| bot_id.is_none() || (key != "MT_BROWSER_CMD" && key != "MT_BROWSER_SCRIPT"))
        .collect();
    if let Some(bot_id) = bot_id.as_deref() {
        envelope.extra_env.extend(crate::host_spi::env_for_session(
            bot_id,
            &envelope.spec.tab_id,
        ));
    }
    envelope.visuals_dir = visuals_dir
        .as_ref()
        .map(|dir| dir.display().to_string());
    envelope.system_prompt = agent_guidance(
        agent,
        Some(&orch),
        visuals_dir.as_deref(),
        bot_id.as_deref(),
        Some(envelope.spec.tab_id.as_str()),
    );
    let mcp = prepare_session_mcp_runtime(agent, bot_id.as_deref());
    if !mcp.codex_mcp_config.is_empty() {
        envelope.codex_mcp_config = Some(Value::Object(mcp.codex_mcp_config));
    }
    if let Some((key, payload)) = mcp.pi_mcp_env {
        envelope.extra_env.insert(key, payload);
    }
    if let Some(path) = mcp.claude_mcp_config_path {
        let contents = std::fs::read_to_string(&path);
        let _ = std::fs::remove_file(&path);
        match contents
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        {
            Some(value) => envelope.claude_mcp_json = Some(value),
            None => crate::log::log(
                "chat",
                "failed to read temporary Claude MCP config for launch envelope",
                Some(&path.display().to_string()),
            ),
        }
    }
    envelope
}

/// Open (or re-attach to) one tab's RPC process. Inline visuals are part of a chat surface, not a preference: every surface opened here is handed `MT_CHAT_VISUALS_DIR` and the guidance that names it.
pub fn open(
    spec: ChatProcessSpec,
    on_event: ChatEventSink,
) -> Result<ChatProcessInfo, String> {
    open_validated(ValidatedLaunchSpec::try_from_spec(spec)?, on_event)
}

/// Open (or re-attach to) one tab's RPC process using an already-validated spec.
pub fn open_validated(
    spec: ValidatedLaunchSpec,
    on_event: ChatEventSink,
) -> Result<ChatProcessInfo, String> {
    open_interactive(spec, on_event, None)
}

/// Open (or re-attach to) one tab's RPC process with launch context resolved by
/// the UI (used by `--agent-host` sessions).
pub fn open_with_launch_context(
    spec: ChatProcessSpec,
    context: SessionLaunchContext,
    on_event: ChatEventSink,
) -> Result<ChatProcessInfo, String> {
    open_interactive(
        ValidatedLaunchSpec::try_from_spec(spec)?,
        on_event,
        Some(context),
    )
}

fn open_interactive(
    spec: ValidatedLaunchSpec,
    on_event: ChatEventSink,
    launch: Option<SessionLaunchContext>,
) -> Result<ChatProcessInfo, String> {
    let agent = parse_agent(spec.spec())?;
    let session_id = coordinator_session_id(spec.spec());
    let info = open_with_channel(
        spec,
        Some(on_event),
        Some(crate::orchestration::LaunchContext::coordinator(session_id)),
        true,
        false,
        launch,
    )?;
    // The old renderer sent this immediately after chatOpen; without it Claude silently denies every permission-gated tool call in an interactive tab.
    if !info.reused && agent == Agent::Claude {
        if let Err(error) = send(&info.tab_id, CLAUDE_INITIALIZE) {
            let _ = close_and_wait(&info.tab_id, "initialize-failed");
            return Err(format!("failed to initialize claude: {error}"));
        }
    }
    Ok(info)
}

/// Open a background worker RPC process without attaching a UI event channel. Later, if the user opens the worker tab in the UI, `open` reuses the same running process by attaching its event sink to `entry.shared.events`.
pub fn open_headless(
    spec: ChatProcessSpec,
    orch: crate::orchestration::LaunchContext,
) -> Result<ChatProcessInfo, String> {
    open_headless_validated(ValidatedLaunchSpec::try_from_spec(spec)?, orch)
}

/// Open a background worker RPC process using an already-validated spec.
pub fn open_headless_validated(
    spec: ValidatedLaunchSpec,
    orch: crate::orchestration::LaunchContext,
) -> Result<ChatProcessInfo, String> {
    open_headless_inner(spec, Some(orch), false)
}

/// Open a background workflow step RPC process without attaching a UI event channel and without injecting orchestration coordinator/worker prompts.
pub fn open_workflow_step(spec: ChatProcessSpec) -> Result<ChatProcessInfo, String> {
    open_workflow_step_validated(ValidatedLaunchSpec::try_from_spec(spec)?)
}

/// Open a background workflow step RPC process using an already-validated spec.
pub fn open_workflow_step_validated(spec: ValidatedLaunchSpec) -> Result<ChatProcessInfo, String> {
    open_headless_inner(spec, None, true)
}

fn open_headless_inner(
    validated: ValidatedLaunchSpec,
    orch: Option<crate::orchestration::LaunchContext>,
    is_workflow_step: bool,
) -> Result<ChatProcessInfo, String> {
    let agent = parse_agent(validated.spec())?;
    let spec_snapshot = validated.spec().clone();
    let info = open_with_channel(validated, None, orch, false, is_workflow_step, None)?;
    if !info.reused {
        match agent {
            Agent::Claude => {
                // Real Claude Code with `--permission-prompt-tool=stdio` silently denies tools until the host sends the control-channel `initialize` handshake.
                if let Err(error) = send(&info.tab_id, CLAUDE_INITIALIZE) {
                    let _ = close_and_wait(&info.tab_id, "initialize-failed");
                    return Err(format!("failed to initialize claude: {error}"));
                }
            }
            Agent::Codex => {
                // No surface speaks for a worker, so this does what `chat-codex.ts` does on start: the handshake, then the thread. Fixed ids are safe — nothing else talks to this process until a surface attaches — and the answer to the thread request is where `send_prompt` learns the thread.
                let thread =
                    codex_thread_request(2, &spec_snapshot, info.developer_instructions.as_deref());
                let lines = [
                    codex_initialize(1).to_string(),
                    CODEX_INITIALIZED.to_string(),
                    thread.to_string(),
                ];
                for line in &lines {
                    if let Err(e) = send(&info.tab_id, line) {
                        let _ = close_and_wait(&info.tab_id, "handshake-failed");
                        return Err(e);
                    }
                }
            }
            Agent::Pi => {}
        }
    }
    Ok(info)
}

fn open_with_channel(
    validated: ValidatedLaunchSpec,
    on_event: Option<ChatEventSink>,
    orch: Option<crate::orchestration::LaunchContext>,
    visuals_enabled: bool,
    is_workflow_step: bool,
    launch: Option<SessionLaunchContext>,
) -> Result<ChatProcessInfo, String> {
    let spec = validated.into_spec();
    let _spawn_guard = spawn_lock().lock_or_recover();
    let map = loop {
        let mut map = registry().lock_or_recover();
        let Some(entry) = map.get(&spec.tab_id) else {
            break map;
        };
        let running = entry.shared.status.lock_or_recover().running;
        if !running || entry.closing.load(Ordering::Relaxed) {
            // A dead (or dying) process is not this tab's process any more.
            map.remove(&spec.tab_id);
            break map;
        }
        if entry.spec == spec || entry.shared.is_worker || entry.shared.is_workflow_step {
            if let Some(sink) = on_event {
                let pending_control = entry
                    .shared
                    .status
                    .lock_or_recover()
                    .pending_control_request
                    .clone();
                *entry.shared.events.lock_or_recover() = Some(sink);
                if let Some(record) = pending_control {
                    emit(&entry.shared, ChatRpcEvent::Batch { records: vec![record] });
                }
            }
            crate::log::log(
                "chat",
                "re-attached to a running process",
                Some(&format!("tab={} pid={}", spec.tab_id, entry.pid)),
            );
            let thread_id = entry.shared.status.lock_or_recover().codex_thread_id.clone();
            return Ok(ChatProcessInfo {
                tab_id: spec.tab_id,
                reused: true,
                pid: entry.pid,
                developer_instructions: entry.shared.developer_instructions.clone(),
                thread_id,
            });
        }
        // Launch parameters changed for the same tab: close the old process outside the registry lock, then spawn the new one cleanly.
        drop(map);
        close_and_wait(&spec.tab_id, "replaced")?;
    };
    drop(map);

    let agent = parse_agent(&spec)?;
    let (visuals_dir, guidance, mcp_runtime, extra_env) = match launch {
        Some(context) => {
            let visuals_dir = context
                .visuals_dir
                .or_else(|| visuals_dir_for(&spec, visuals_enabled));
            let guidance = context.system_prompt.or_else(|| {
                agent_guidance(
                    agent,
                    orch.as_ref(),
                    visuals_dir.as_deref(),
                    spec.bot_id.as_deref(),
                    Some(spec.tab_id.as_str()),
                )
            });
            let claude_path = match context.claude_mcp_json {
                Some(json) => Some(write_claude_mcp_json_temp(&json)?),
                None => None,
            };
            let mcp_runtime = crate::host_spi::SessionMcpConfig {
                claude_mcp_config_path: claude_path,
                codex_mcp_config: context.codex_mcp_config,
                pi_mcp_env: None,
            };
            (
                visuals_dir,
                guidance,
                mcp_runtime,
                Some(context.extra_env),
            )
        }
        None => {
            let visuals_dir = visuals_dir_for(&spec, visuals_enabled);
            let guidance = agent_guidance(
                agent,
                orch.as_ref(),
                visuals_dir.as_deref(),
                spec.bot_id.as_deref(),
                Some(spec.tab_id.as_str()),
            );
            let mcp_runtime = prepare_session_mcp_runtime(agent, spec.bot_id.as_deref());
            (visuals_dir, guidance, mcp_runtime, None)
        }
    };
    let mut claude_mcp_guard = TempFileGuard(mcp_runtime.claude_mcp_config_path.clone());
    let mut child = spawn_agent_with_env(
        &spec,
        orch.as_ref(),
        visuals_dir.as_deref(),
        guidance.as_deref(),
        crate::execution_policy::SessionExecutionPolicy::Full,
        &mcp_runtime,
        extra_env.as_deref(),
        None,
    )?;
    let pid = child.id();
    // `child` is the shim that `agent_command` starts, not the agent: `cmd /S /C` makes the agent a grandchild, so `child.kill()` reaches the shim and leaves the agent running. The job makes the tree die with the tab (see job.rs); failing to create one is logged and survived, because that is what every close did before.
    let job = match crate::job::join(pid) {
        Ok(job) => Some(job),
        Err(e) => {
            crate::log::log(
                "chat",
                "chat process has no job object, its agent may outlive the tab",
                Some(&format!("tab={} pid={} {e}", spec.tab_id, pid)),
            );
            None
        }
    };
    // Why the launch line goes to the log: a chat tab that says "Process exited (1)" shows a code and nothing else, and the argv's shape (agent, resume vs fresh, session, cwd) is what tells a wrong resume apart from a refusal. Values stay out of it — extra args can carry an MCP config with tokens.
    crate::log::log(
        "chat",
        "spawned the chat process",
        Some(&format!(
            "tab={} agent={} pid={} {} session={} cwd={} extra={}",
            spec.tab_id,
            spec.agent.as_deref().unwrap_or("pi"),
            pid,
            if spec.fresh == Some(true) { "fresh" } else { "resume" },
            spec.session_id
                .as_deref()
                .or(spec.session_file.as_deref())
                .unwrap_or("-"),
            spec.cwd,
            spec.extra_args.len(),
        )),
    );
    let missing = |pipe: &str| format!("the {} process has no {pipe}", agent.command());
    let stdin = child.stdin.take().ok_or_else(|| missing("stdin"))?;
    let stdout = child.stdout.take().ok_or_else(|| missing("stdout"))?;
    let stderr = child.stderr.take().ok_or_else(|| missing("stderr"))?;

    // Codex alone takes the guidance per thread rather than as a flag; see `ChatProcessInfo::developer_instructions`.
    let developer_instructions = guidance.filter(|_| agent == Agent::Codex);
    let orch_session_id = orch
        .as_ref()
        .map(|c| c.session_id.clone())
        .unwrap_or_else(|| {
            spec.session_id
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| spec.tab_id.clone())
        });
    let is_worker = orch
        .as_ref()
        .is_some_and(|c| c.role == crate::orchestration::OrchRole::Worker);
    let shared = Arc::new(Shared {
        status: Mutex::new(Status {
            running: true,
            code: None,
            stderr: Vec::new(),
            model: spec.model.clone(),
            permission: spec.permission.clone(),
            working: false,
            last_assistant_text: String::new(),
            pending_control_request: None,
            codex_thread_id: None,
            codex_thread_error: None,
            codex_requests: Vec::new(),
            usage_limit_hit_in_turn: false,
            last_turn_error: None,
            turn_active: false,
        }),
        stdin: Mutex::new(stdin),
        events: Mutex::new(on_event),
        tab_id: spec.tab_id.clone(),
        orch_session_id,
        agent,
        is_worker,
        is_workflow_step,
        bot_id: spec.bot_id.clone(),
        worker_id: orch.as_ref().and_then(|c| c.worker_id.clone()),
        developer_instructions: developer_instructions.clone(),
        codex_mcp_config: mcp_runtime.codex_mcp_config,
        claude_mcp_config_path: Mutex::new(claude_mcp_guard.take()),
    });
    let (kill, kill_rx) = mpsc::channel();

    let mut map = registry().lock_or_recover();
    map.insert(
        spec.tab_id.clone(),
        Entry {
            pid,
            spec: spec.clone(),
            shared: Arc::clone(&shared),
            closing: AtomicBool::new(false),
            kill,
        },
    );
    drop(map);

    // Reader and waiter run independently: stdout EOF is how a polite exit shows up, while `try_wait` also catches a crash that leaves a half-open pipe.
    let stdout_handle = thread::spawn({
        let shared = Arc::clone(&shared);
        move || read_records(stdout, shared)
    });
    let stderr_handle = thread::spawn({
        let shared = Arc::clone(&shared);
        move || read_stderr(stderr, shared)
    });
    // The waiter names the tab in its exit line, so it needs the id as well.
    let tab = spec.tab_id.clone();
    // The job goes to the waiter: closing is the waiter's job, and it is the only place that both kills the child and can confirm the tree is empty.
    thread::spawn(move || {
        wait_for_exit(
            child,
            kill_rx,
            shared,
            tab,
            job,
            stdout_handle,
            stderr_handle,
        )
    });
    Ok(ChatProcessInfo {
        tab_id: spec.tab_id,
        reused: false,
        pid,
        developer_instructions,
        thread_id: None,
    })
}

/// Send one JSON line to the process.
pub fn send(tab_id: &str, line: &str) -> Result<(), String> {
    let mut value: Value =
        serde_json::from_str(line).map_err(|e| format!("Command is not valid JSON: {e}"))?;
    if !value.is_object() {
        return Err("Command must be a JSON object".into());
    }
    let shared = {
        let map = registry().lock_or_recover();
        let entry = map
            .get(tab_id)
            .ok_or_else(|| "This tab has no chat process".to_string())?;
        Arc::clone(&entry.shared)
    };
    let running = shared.status.lock_or_recover().running;
    if !running {
        return Err(format!("The {} process exited", shared.agent.command()));
    }
    // Remembered before the write: the answer can be read back before this returns.
    if shared.agent == Agent::Codex {
        merge_codex_thread_start_mcp_config(&mut value, &shared.codex_mcp_config);
        note_codex_request(&mut shared.status.lock_or_recover(), &value);
    }
    let mut payload = serde_json::to_string(&value).map_err(|e| e.to_string())?;
    payload.push('\n');
    let mut stdin = shared.stdin.lock_or_recover();
    stdin
        .write_all(payload.as_bytes())
        .and_then(|()| stdin.flush())
        .map_err(|e| format!("Failed to write to {}: {e}", shared.agent.command()))?;
    drop(stdin);

    // Pi and Claude tag a record with `type`, Codex's JSON-RPC with `method`.
    let kind = value
        .get("type")
        .or_else(|| value.get("method"))
        .and_then(Value::as_str);
    match kind {
        Some("prompt") | Some("user") | Some("turn/start") => {
            let mut status = shared.status.lock_or_recover();
            status.working = true;
            status.last_assistant_text.clear();
            if !shared.is_worker && !shared.is_workflow_step {
                crate::orchestration::reset_circuit_breaker_if_open(&shared.orch_session_id);
            }
        }
        Some("control_response") => {
            shared.status.lock_or_recover().pending_control_request = None;
            shared.notify_approval_changed(false, None);
        }
        Some("extension_ui_response") => {
            let mut status = shared.status.lock_or_recover();
            let answered = status
                .pending_control_request
                .as_ref()
                .and_then(|pending| pending.get("id"))
                .is_some_and(|asked| Some(asked) == value.get("id"));
            if answered {
                status.pending_control_request = None;
                drop(status);
                shared.notify_approval_changed(false, None);
            }
        }
        // A JSON-RPC answer: Codex's control_response. Claude's clears the approval as it is written; `serverRequest/resolved` would only say so a round trip later.
        None if shared.agent == Agent::Codex => {
            let mut status = shared.status.lock_or_recover();
            let answered = status
                .pending_control_request
                .as_ref()
                .and_then(|pending| pending.get("id"))
                .is_some_and(|asked| Some(asked) == value.get("id"));
            if answered {
                status.pending_control_request = None;
                drop(status);
                shared.notify_approval_changed(false, None);
            }
        }
        _ => {}
    }
    Ok(())
}

/// Send a plain-text user prompt to a running agent process using its wire protocol. Codex first has to have opened a thread; see `wait_for_codex_thread`.
pub fn send_prompt(tab_id: &str, agent: &str, text: &str) -> Result<(), String> {
    send_prompt_with_images(tab_id, agent, text, &[])
}

/// Send a user prompt with optional base64 images using the agent's wire protocol.
pub fn send_prompt_with_images(
    tab_id: &str,
    agent: &str,
    text: &str,
    images: &[PromptImage],
) -> Result<(), String> {
    let payload = match agent {
        "claude" => wire::prompt_payload(Agent::Claude, "orch", text, images),
        "codex" => {
            let thread_id = wait_for_codex_thread(tab_id)?;
            codex_turn_request_with_images(&crate::state::mint_id("orch"), &thread_id, text, images)
        }
        _ => wire::prompt_payload(Agent::Pi, "orch", text, images),
    };
    send(tab_id, &payload.to_string())
}

/// How long a prompt waits for Codex to open its thread. `thread/start` answers about 0.3 s after the process is up (measured, 0.154.0); a cold profile first starts its MCP servers.
const CODEX_THREAD_WAIT: Duration = Duration::from_secs(10);

/// The thread a Codex process is on, waiting for it to open one. A worker's first prompt comes right after `thread/start`, before Codex has answered it, and a turn cannot be started without naming the thread.
fn wait_for_codex_thread(tab_id: &str) -> Result<String, String> {
    let shared = {
        let map = registry().lock_or_recover();
        let entry = map
            .get(tab_id)
            .ok_or_else(|| "This tab has no chat process".to_string())?;
        Arc::clone(&entry.shared)
    };
    let deadline = Instant::now() + CODEX_THREAD_WAIT;
    loop {
        {
            let status = shared.status.lock_or_recover();
            if let Some(thread_id) = &status.codex_thread_id {
                return Ok(thread_id.clone());
            }
            if let Some(error) = &status.codex_thread_error {
                return Err(format!("Codex could not open its thread: {error}"));
            }
            if !status.running {
                return Err("The codex process exited before it opened a thread".into());
            }
        }
        if Instant::now() >= deadline {
            return Err("Codex did not open a thread in time".into());
        }
        thread::sleep(WAIT_POLL);
    }
}

fn matches_session(entry: &Entry, session_id: &str) -> bool {
    entry.shared.orch_session_id == session_id
        || entry.spec.session_id.as_deref() == Some(session_id)
        || entry.spec.tab_id == session_id
}

/// Look up the working directory of a running chat process by its `session_id` or `tab_id`.
pub fn cwd_for_session(session_id: &str) -> Option<String> {
    let map = registry().lock_or_recover();
    map.values()
        .find(|entry| matches_session(entry, session_id))
        .map(|entry| entry.spec.cwd.clone())
}

/// Look up the agent kind (`pi` | `claude` | `codex`) of a running chat process by `session_id` or `tab_id`.
pub fn agent_for_session(session_id: &str) -> Option<String> {
    let map = registry().lock_or_recover();
    map.values()
        .find(|entry| matches_session(entry, session_id))
        .map(|entry| entry.spec.agent.clone().unwrap_or_else(|| "pi".into()))
}

/// Report whether a parent session has an active idle/busy RPC process or is Terminal/offline.
pub fn parent_session_state(session_id: &str) -> crate::orchestration::ParentSessionState {
    let found = {
        let map = registry().lock_or_recover();
        map.values()
            .find(|entry| {
                !entry.shared.is_worker
                    && !entry.shared.is_workflow_step
                    && matches_session(entry, session_id)
            })
            .map(|entry| {
                (
                    entry.spec.tab_id.clone(),
                    entry.spec.agent.clone().unwrap_or_else(|| "pi".into()),
                    Arc::clone(&entry.shared),
                )
            })
    };
    let Some((tab_id, agent, shared)) = found else {
        return crate::orchestration::ParentSessionState::TerminalOrOffline;
    };
    let status = shared.status.lock_or_recover();
    if !status.running {
        return crate::orchestration::ParentSessionState::TerminalOrOffline;
    }
    if status.working {
        crate::orchestration::ParentSessionState::RpcBusy { tab_id, agent }
    } else {
        crate::orchestration::ParentSessionState::RpcIdle { tab_id, agent }
    }
}

fn close_entry_and_wait(tab_id: &str, entry: Entry, reason: &str) {
    let started = Instant::now();
    let running = entry.shared.status.lock_or_recover().running;
    if running {
        let _ = entry.kill.send(());
    }
    let mut timed_out = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while entry.shared.status.lock_or_recover().running {
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let code = entry.shared.status.lock_or_recover().code;
    crate::log::log(
        "chat",
        "closed a chat process",
        Some(&format!(
            "tab={tab_id} reason={} running={running} code={code:?} waited={}ms{}",
            if reason.is_empty() { "-" } else { reason },
            started.elapsed().as_millis(),
            if timed_out { " timed-out" } else { "" },
        )),
    );
}

/// Ask the process to terminate and wait (briefly) until it is really gone.
pub fn close_and_wait(tab_id: &str, reason: &str) -> Result<(), String> {
    let entry = {
        let mut map = registry().lock_or_recover();
        let Some(entry) = map.remove(tab_id) else {
            return Ok(());
        };
        entry.closing.store(true, Ordering::Relaxed);
        entry
    };
    close_entry_and_wait(tab_id, entry, reason);
    Ok(())
}

/// Close only if `tab_id` still belongs to `expected_pid`. A delayed close (for example after closing a tab and immediately reopening the same bot thread) must never kill the replacement process that reused the id.
pub fn close_and_wait_if_pid(
    tab_id: &str,
    expected_pid: u32,
    reason: &str,
) -> Result<(), String> {
    let entry = {
        let mut map = registry().lock_or_recover();
        if !map.get(tab_id).is_some_and(|entry| entry.pid == expected_pid) {
            return Ok(());
        }
        let Some(entry) = map.remove(tab_id) else {
            return Ok(());
        };
        entry.closing.store(true, Ordering::Relaxed);
        entry
    };
    close_entry_and_wait(tab_id, entry, reason);
    Ok(())
}

/// Whether `tab_id` currently owns a live, non-closing chat process.
pub fn is_running(tab_id: &str) -> bool {
    let map = registry().lock_or_recover();
    let Some(entry) = map.get(tab_id) else {
        return false;
    };
    entry.shared.status.lock_or_recover().running && !entry.closing.load(Ordering::Relaxed)
}

fn process_status(entry: &Entry) -> ChatProcessStatus {
    let status = entry.shared.status.lock_or_recover();
    ChatProcessStatus {
        running: status.running,
        pid: entry.pid,
        code: status.code,
        stderr: status.stderr.clone(),
        model: status.model.clone(),
        permission: status.permission.clone(),
    }
}

pub fn status(tab_id: &str) -> Option<ChatProcessStatus> {
    let map = registry().lock_or_recover();
    map.get(tab_id).map(process_status)
}

/// Snapshot every registry entry's status, used by the `ChatBackend` seam.
pub fn list() -> Vec<ChatProcessSummary> {
    let map = registry().lock_or_recover();
    map.iter()
        .map(|(tab_id, entry)| ChatProcessSummary {
            tab_id: tab_id.clone(),
            status: process_status(entry),
        })
        .collect()
}

/// Kill everything; called when the app is on its way out. A chat process has no meaning without the window that showed it, and leaving it behind would be an agent running with no way to see or stop it.
pub fn shutdown_all() {
    let map = registry().lock_or_recover();
    let mut count = 0usize;
    for entry in map.values() {
        let _ = entry.kill.send(());
        count += 1;
    }
    if count > 0 {
        crate::log::log(
            "chat",
            "ending every chat process",
            Some(&format!("count={count}")),
        );
    }
}

