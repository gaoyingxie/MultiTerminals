//! Core Host Service Provider Interface (SPI) for inverting plugin dependencies.
//!
//! Core runtime modules (`chat_process`, `orchestration`, …) call into `host_spi`
//! without importing feature plugins (e.g., the Bots subsystem). Feature plugins
//! implement the traits defined here and register them during plugin initialization,
//! while `chat_process` registers its headless [`SingleTurnRunner`] before
//! plugins initialize.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::execution_policy::SessionExecutionPolicy;
use crate::lock::LockOrRecover;

/// Agent runtime kind understood across the host/plugin boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatAgentKind {
    Pi,
    Claude,
    Codex,
}

/// Per-session MCP runtime configuration resolved by a [`ChatSessionHook`].
///
/// Built by feature hooks without touching user-global agent configs
/// (`~/.claude*`, `~/.codex/config.toml`, `~/.pi/`).
#[derive(Debug, Default, Clone)]
pub struct SessionMcpConfig {
    pub claude_mcp_config_path: Option<PathBuf>,
    pub codex_mcp_config: serde_json::Map<String, Value>,
    /// Optional `(env_key, json_payload)` passed once to Pi.
    pub pi_mcp_env: Option<(String, String)>,
}

/// Lifecycle hooks for owner-scoped chat sessions (preamble, env, MCP, usage limits, turn end).
pub trait ChatSessionHook: Send + Sync + 'static {
    fn preamble_for_session(&self, owner_id: &str, extra_automation_rules: bool) -> Option<String>;

    /// Tab-aware variant of [`Self::preamble_for_session`]. Allows plugins (such as
    /// Bots) to specialize the system prompt per session role (e.g., Main coordinator
    /// thread vs. normal chat thread vs. background task thread).
    fn preamble_for_tab(
        &self,
        owner_id: &str,
        tab_id: &str,
        extra_automation_rules: bool,
    ) -> Option<String> {
        let _ = tab_id;
        self.preamble_for_session(owner_id, extra_automation_rules)
    }

    fn env_for_session(&self, owner_id: &str, tab_id: &str) -> Vec<(String, String)>;

    /// Extra environment variable keys that must be cleared when a session has no owner.
    fn cleared_env_keys(&self) -> Vec<String> {
        Vec::new()
    }

    fn resolve_mcp(&self, owner_id: &str, agent: ChatAgentKind) -> Option<SessionMcpConfig>;

    fn resolve_policy_home(&self, owner_id: &str) -> Option<PathBuf>;

    /// Observe a parsed JSON line emitted on stdout; returns `true` if a usage/rate limit stop was recorded.
    fn on_stdout_json(
        &self,
        agent: ChatAgentKind,
        target_id: &str,
        owner_id: Option<&str>,
        record: &Value,
    ) -> bool;

    /// Observe stderr or final error output text; returns `true` if a usage/rate limit stop was recorded.
    fn on_output_text(
        &self,
        agent: ChatAgentKind,
        target_id: &str,
        owner_id: Option<&str>,
        text: &str,
    ) -> bool;

    fn on_turn_success(&self, target_id: &str);

    fn on_turn_end(&self, orch_session_id: &str);
}

/// Loopback HTTP route extension and policy gate plugged into `orchestration`.
pub trait HttpExtension: Send + Sync + 'static {
    fn dispatch_http(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: &HashMap<String, String>,
        body: &[u8],
    ) -> Option<(u16, String)>;

    fn check_http_policy(
        &self,
        session_id: Option<&str>,
        method: &str,
        path: &str,
    ) -> Result<(), String>;
}

/// Snapshot of an orchestrated worker synchronized into a Bot's Task Thread tab.
#[derive(Debug, Clone)]
pub struct BotWorkerSessionSync {
    pub worker_id: String,
    pub parent_session_id: String,
    pub tab_id: String,
    pub session_id: String,
    pub title: String,
    pub agent: String,
    pub cwd: String,
    pub status: String,
    pub worktree_path: Option<String>,
}
/// Orchestration item-ownership and worker-linking hooks.
pub trait OrchItemHook: Send + Sync + 'static {
    fn resolve_owner_for_session(&self, session_id: &str) -> Option<String>;

    fn validate_item_belongs_to_owner(
        &self,
        owner_id: &str,
        item_id: &str,
    ) -> Result<(), (u16, String)>;

    fn link_worker_to_item(
        &self,
        owner_id: &str,
        item_id: &str,
        worker_id: &str,
        title: Option<&str>,
    ) -> Result<(), String>;

    /// Mirror an orchestrated worker into the owning bot's Task Thread tabs (if applicable).
    fn sync_worker_session(&self, _owner_id: &str, _sync: &BotWorkerSessionSync) {}
}

/// Progress phases emitted during a headless single-turn execution.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SingleTurnPhase {
    Starting,
    Streaming,
    Retrying,
    Finished,
    Failed,
}

/// Normalized streaming/transcript event emitted by a [`SingleTurnRunner`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SingleTurnEvent {
    Progress {
        phase: SingleTurnPhase,
        status_line: Option<String>,
        text_preview: Option<String>,
    },
    AssistantText {
        text: String,
    },
    ToolCall {
        tool: String,
        input: Option<String>,
    },
    PolicyDenied {
        tool: String,
        reason: String,
    },
    Usage {
        input_tokens: u64,
        output_tokens: u64,
        cache_tokens: u64,
        cost_usd: Option<f64>,
    },
    Error {
        message: String,
    },
}

/// Sink receiving normalized events from a single-turn headless run.
pub trait SingleTurnSink: Send + Sync {
    fn on_event(&self, event: SingleTurnEvent);
}

/// Request payload for executing a single headless agent turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SingleTurnRequest {
    pub agent: ChatAgentKind,
    pub owner_id: String,
    pub home_path: PathBuf,
    #[allow(dead_code)]
    pub run_id: String,
    pub run_session_id: String,
    pub execution_policy: SessionExecutionPolicy,
    pub prompt: String,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub effort: Option<String>,
    pub permission: String,
}

/// Output returned by [`SingleTurnRunner::run_single_turn`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SingleTurnResult {
    pub reply_text: String,
    pub session_id: Option<String>,
    pub activity: Vec<String>,
}

/// Core runtime capability for running a single headless agent turn.
pub trait SingleTurnRunner: Send + Sync + 'static {
    fn run_single_turn(
        &self,
        req: SingleTurnRequest,
        sink: &dyn SingleTurnSink,
    ) -> Result<SingleTurnResult, String>;
}


/// Host capability allowing plugins to emit events onto the generic `plugin:event` channel.
pub trait PluginEventEmitter: Send + Sync + 'static {
    fn emit(&self, plugin_id: &str, event: &str, payload: Value);
}


/// Parent session execution state exposed across the host/plugin boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostSessionState {
    RpcIdle { tab_id: String, agent: String },
    RpcBusy { tab_id: String, agent: String },
    TerminalOrOffline,
}

/// Worker execution status exposed across the host/plugin boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostWorkerStatus {
    Running,
    WaitingAnswer,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl HostWorkerStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::WaitingAnswer)
    }
}

/// Lightweight worker DTO inspected by feature plugins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostWorkerRecord {
    pub id: String,
    pub title: String,
    pub status: HostWorkerStatus,
    pub parent_session_id: String,
    pub bot_item_id: Option<String>,
}

/// Host capability allowing plugins to inspect and resume orchestration workers.
pub trait WorkerHost: Send + Sync + 'static {
    fn list_workers(&self, parent_session_id: Option<&str>) -> Vec<HostWorkerRecord>;
    fn resume_worker(&self, worker_id: &str, message: Option<&str>) -> Result<(), String>;
}

/// Token usage counters reported for a managed workflow step session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostStepUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub total_tokens: u64,
}

/// Minimal project metadata exposed to plugins that launch runs against a workspace project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProjectSummary {
    pub id: String,
    pub name: String,
    pub path: String,
}

/// Parameters for launching or resuming a background workflow step RPC session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepSessionLaunch {
    pub tab_id: String,
    pub session_id: String,
    pub agent: String,
    pub cwd: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: String,
    pub resume: bool,
}

/// Core runtime capability for running persistent workflow step chat sessions.
pub trait StepSessionHost: Send + Sync + 'static {
    fn launch_step_session(&self, launch: &StepSessionLaunch) -> Result<(), String>;
    fn send_step_prompt(&self, tab_id: &str, agent: &str, text: &str) -> Result<(), String>;
    fn stop_step_session(&self, tab_id: &str, reason: &str) -> Result<(), String>;
    fn list_models(&self, agent: Option<&str>) -> Value;
    fn list_projects(&self) -> Vec<HostProjectSummary>;
}

/// Callback receiver notified by `chat_process` as workflow step sessions emit lifecycle events.
pub trait StepSessionObserver: Send + Sync + 'static {
    fn on_step_activity(
        &self,
        tab_id: &str,
        usage: Option<HostStepUsage>,
        total_cost_usd: Option<f64>,
    );
    fn on_step_approval_changed(&self, tab_id: &str, waiting: bool, tool: Option<String>);
    fn on_step_turn_end(&self, tab_id: &str, final_text: &str, is_error: bool, hit_limit: bool);
    fn on_step_exit(
        &self,
        tab_id: &str,
        code: Option<i32>,
        stderr_tail: &str,
        reason: &str,
        last_text: &str,
    );
}
// ----------------------------------------------------------------- Registries

fn chat_hook_slot() -> &'static Mutex<Option<Arc<dyn ChatSessionHook>>> {
    static SLOT: OnceLock<Mutex<Option<Arc<dyn ChatSessionHook>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn http_ext_slot() -> &'static Mutex<Vec<Arc<dyn HttpExtension>>> {
    static SLOT: OnceLock<Mutex<Vec<Arc<dyn HttpExtension>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(Vec::new()))
}

/// Server-side (never client-asserted) browser trust record for one session id.
///
/// Populated by `chat_process` launch/spawn and orchestration worker spec
/// construction, never from HTTP request headers. Used by the browser HTTP
/// bridge and the `--agent-host` bridge proxy to decide whether a session belongs
/// to a Bot or inherited a Bot's browser restriction (e.g. a spawned worker).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserSessionIdentity {
    pub session_id: String,
    pub bot_id: Option<String>,
    pub is_bot_worker: bool,
}

impl BrowserSessionIdentity {
    /// True when this session is owned by a Bot or inherited a Bot's restriction.
    pub fn is_bot_restricted(&self) -> bool {
        self.bot_id.is_some() || self.is_bot_worker
    }
}

const MAX_TRACKED_SESSION_IDENTITIES: usize = 16_384;

fn session_identity_slot() -> &'static Mutex<HashMap<String, BrowserSessionIdentity>> {
    static SLOT: OnceLock<Mutex<HashMap<String, BrowserSessionIdentity>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn trim_session_key(session_id: &str) -> Option<String> {
    let key = session_id.trim();
    (!key.is_empty() && key.len() <= 256).then(|| key.to_string())
}

/// Record that `session_id` belongs to a Bot session. Once marked as a Bot
/// session (or Bot worker), later non-bot registrations never downgrade it.
pub fn record_bot_session_identity(session_id: &str, bot_id: Option<&str>) {
    let Some(key) = trim_session_key(session_id) else { return };
    let bot = bot_id.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
    let mut map = session_identity_slot().lock_or_recover();
    let entry = map.entry(key.clone()).or_insert_with(|| BrowserSessionIdentity {
        session_id: key,
        bot_id: None,
        is_bot_worker: true,
    });
    if entry.bot_id.is_none() {
        entry.bot_id = bot;
    }
    // A Bot-owned session id is restricted even if bot_id itself is absent.
    entry.is_bot_worker = true;
}

/// Record that `session_id` is a worker spawned by a Bot (or inherited session).
pub fn record_bot_worker_identity(session_id: &str, bot_id: Option<&str>) {
    let Some(key) = trim_session_key(session_id) else { return };
    let bot = bot_id.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
    let mut map = session_identity_slot().lock_or_recover();
    let entry = map.entry(key.clone()).or_insert_with(|| BrowserSessionIdentity {
        session_id: key,
        bot_id: bot.clone(),
        is_bot_worker: true,
    });
    entry.is_bot_worker = true;
    if entry.bot_id.is_none() {
        entry.bot_id = bot;
    }
}

/// Record a server-verified non-Bot session. Never downgrades an existing Bot record.
pub fn record_non_bot_session_identity(session_id: &str) {
    let Some(key) = trim_session_key(session_id) else { return };
    let mut map = session_identity_slot().lock_or_recover();
    if map.contains_key(&key) {
        return;
    }
    if map.len() >= MAX_TRACKED_SESSION_IDENTITIES {
        if let Some(victim) = map.iter().find(|(_, v)| !v.is_bot_restricted()).map(|(k, _)| k.clone()) {
            map.remove(&victim);
        } else {
            return;
        }
    }
    map.insert(key.clone(), BrowserSessionIdentity {
        session_id: key,
        bot_id: None,
        is_bot_worker: false,
    });
}

/// Look up the server-side browser identity recorded for `session_id`.
pub fn session_bot_identity(session_id: &str) -> Option<BrowserSessionIdentity> {
    let key = trim_session_key(session_id)?;
    session_identity_slot().lock_or_recover().get(&key).cloned()
}

static BROWSER_OPEN: AtomicBool = AtomicBool::new(false);
pub fn set_browser_open(open: bool) { BROWSER_OPEN.store(open, Ordering::SeqCst); } pub fn browser_open() -> bool { BROWSER_OPEN.load(Ordering::SeqCst) }

/// True when `session_id` belongs to a Bot, a Bot worker, or is recorded by the
/// Bots plugin's own session-ownership registry.
pub fn is_bot_or_inherited_session(session_id: &str) -> bool {
    let sid = session_id.trim();
    if sid.is_empty() {
        return false;
    }
    if session_bot_identity(sid).is_some_and(|id| id.is_bot_restricted()) {
        return true;
    }
    resolve_owner_for_session(sid).is_some()
}

/// Resolve the Bot id to report for a Bot-owned session, when known.
pub fn resolve_session_bot_id(session_id: &str) -> Option<String> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return None;
    }
    if let Some(id) = session_bot_identity(sid) {
        if id.is_bot_restricted() {
            if let Some(bot) = id.bot_id {
                return Some(bot);
            }
            return resolve_owner_for_session(sid).or_else(|| Some("bot-worker".to_string()));
        }
        return None;
    }
    resolve_owner_for_session(sid)
}

fn orch_item_hook_slot() -> &'static Mutex<Option<Arc<dyn OrchItemHook>>> {
    static SLOT: OnceLock<Mutex<Option<Arc<dyn OrchItemHook>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn single_turn_runner_slot() -> &'static Mutex<Option<Arc<dyn SingleTurnRunner>>> {
    static SLOT: OnceLock<Mutex<Option<Arc<dyn SingleTurnRunner>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}


fn plugin_event_emitter_slot() -> &'static Mutex<Option<Arc<dyn PluginEventEmitter>>> {
    static SLOT: OnceLock<Mutex<Option<Arc<dyn PluginEventEmitter>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

type CloseChatSessionFn = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync + 'static>;

fn close_chat_session_slot() -> &'static Mutex<Option<CloseChatSessionFn>> {
    static SLOT: OnceLock<Mutex<Option<CloseChatSessionFn>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

type ParentSessionStateFn = Arc<dyn Fn(&str) -> HostSessionState + Send + Sync + 'static>;
type SendPromptFn = Arc<dyn Fn(&str, &str, &str) -> Result<(), String> + Send + Sync + 'static>;

fn parent_session_state_slot() -> &'static Mutex<Option<ParentSessionStateFn>> {
    static SLOT: OnceLock<Mutex<Option<ParentSessionStateFn>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn send_prompt_slot() -> &'static Mutex<Option<SendPromptFn>> {
    static SLOT: OnceLock<Mutex<Option<SendPromptFn>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn worker_host_slot() -> &'static Mutex<Option<Arc<dyn WorkerHost>>> {
    static SLOT: OnceLock<Mutex<Option<Arc<dyn WorkerHost>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Live background work currently hosted by the agent host process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostLiveWork {
    pub worker_ids: Vec<String>,
    pub automation_run_ids: Vec<String>,
}

type LiveWorkFn = Arc<dyn Fn() -> HostLiveWork + Send + Sync + 'static>;

fn live_work_slot() -> &'static Mutex<Option<LiveWorkFn>> {
    static SLOT: OnceLock<Mutex<Option<LiveWorkFn>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn step_session_host_slot() -> &'static Mutex<Option<Arc<dyn StepSessionHost>>> {
    static SLOT: OnceLock<Mutex<Option<Arc<dyn StepSessionHost>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn step_session_observer_slot() -> &'static Mutex<Option<Arc<dyn StepSessionObserver>>> {
    static SLOT: OnceLock<Mutex<Option<Arc<dyn StepSessionObserver>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

pub fn register_chat_hook(hook: Arc<dyn ChatSessionHook>) {
    *chat_hook_slot().lock_or_recover() = Some(hook);
}

pub fn register_http_extension(ext: Arc<dyn HttpExtension>) {
    http_ext_slot().lock_or_recover().push(ext);
}

pub fn register_orch_item_hook(hook: Arc<dyn OrchItemHook>) {
    *orch_item_hook_slot().lock_or_recover() = Some(hook);
}

pub fn register_single_turn_runner(runner: Arc<dyn SingleTurnRunner>) {
    *single_turn_runner_slot().lock_or_recover() = Some(runner);
}


pub fn register_plugin_event_emitter(emitter: Arc<dyn PluginEventEmitter>) {
    *plugin_event_emitter_slot().lock_or_recover() = Some(emitter);
}

pub fn register_close_chat_session<F>(f: F)
where
    F: Fn(&str, &str) -> Result<(), String> + Send + Sync + 'static,
{
    *close_chat_session_slot().lock_or_recover() = Some(Arc::new(f));
}

pub fn register_parent_session_state<F>(f: F)
where
    F: Fn(&str) -> HostSessionState + Send + Sync + 'static,
{
    *parent_session_state_slot().lock_or_recover() = Some(Arc::new(f));
}

pub fn register_send_prompt<F>(f: F)
where
    F: Fn(&str, &str, &str) -> Result<(), String> + Send + Sync + 'static,
{
    *send_prompt_slot().lock_or_recover() = Some(Arc::new(f));
}

pub fn register_worker_host(host: Arc<dyn WorkerHost>) {
    *worker_host_slot().lock_or_recover() = Some(host);
}

pub fn register_live_work_provider<F>(f: F)
where
    F: Fn() -> HostLiveWork + Send + Sync + 'static,
{
    *live_work_slot().lock_or_recover() = Some(Arc::new(f));
}

pub fn live_work() -> HostLiveWork {
    live_work_slot()
        .lock_or_recover()
        .as_ref()
        .map(|provider| provider())
        .unwrap_or_default()
}

pub fn register_step_session_host(host: Arc<dyn StepSessionHost>) {
    *step_session_host_slot().lock_or_recover() = Some(host);
}

pub fn register_step_session_observer(observer: Arc<dyn StepSessionObserver>) {
    *step_session_observer_slot().lock_or_recover() = Some(observer);
}

fn chat_hook() -> Option<Arc<dyn ChatSessionHook>> {
    chat_hook_slot().lock_or_recover().clone()
}

fn http_extensions() -> Vec<Arc<dyn HttpExtension>> {
    http_ext_slot().lock_or_recover().clone()
}

fn orch_item_hook() -> Option<Arc<dyn OrchItemHook>> {
    orch_item_hook_slot().lock_or_recover().clone()
}

fn single_turn_runner() -> Option<Arc<dyn SingleTurnRunner>> {
    single_turn_runner_slot().lock_or_recover().clone()
}

// ----------------------------------------------------------------- Dispatch helpers

pub fn preamble_for_session(owner_id: &str, extra_automation_rules: bool) -> Option<String> {
    chat_hook().and_then(|h| h.preamble_for_session(owner_id, extra_automation_rules))
}

pub fn preamble_for_tab(
    owner_id: &str,
    tab_id: &str,
    extra_automation_rules: bool,
) -> Option<String> {
    chat_hook().and_then(|h| h.preamble_for_tab(owner_id, tab_id, extra_automation_rules))
}

pub fn env_for_session(owner_id: &str, tab_id: &str) -> Vec<(String, String)> {
    chat_hook()
        .map(|h| h.env_for_session(owner_id, tab_id))
        .unwrap_or_default()
}

pub fn cleared_env_keys() -> Vec<String> {
    chat_hook()
        .map(|h| h.cleared_env_keys())
        .unwrap_or_default()
}

pub fn resolve_mcp(owner_id: &str, agent: ChatAgentKind) -> Option<SessionMcpConfig> {
    chat_hook().and_then(|h| h.resolve_mcp(owner_id, agent))
}

pub fn resolve_policy_home(owner_id: &str) -> Option<PathBuf> {
    chat_hook().and_then(|h| h.resolve_policy_home(owner_id))
}

pub fn on_stdout_json(
    agent: ChatAgentKind,
    target_id: &str,
    owner_id: Option<&str>,
    record: &Value,
) -> bool {
    chat_hook()
        .is_some_and(|h| h.on_stdout_json(agent, target_id, owner_id, record))
}

pub fn on_output_text(
    agent: ChatAgentKind,
    target_id: &str,
    owner_id: Option<&str>,
    text: &str,
) -> bool {
    chat_hook()
        .is_some_and(|h| h.on_output_text(agent, target_id, owner_id, text))
}

pub fn on_turn_success(target_id: &str) {
    if let Some(h) = chat_hook() {
        h.on_turn_success(target_id);
    }
}

pub fn on_turn_end(orch_session_id: &str) {
    if let Some(h) = chat_hook() {
        h.on_turn_end(orch_session_id);
    }
}

pub fn dispatch_http(
    method: &str,
    path: &str,
    query: &str,
    headers: &HashMap<String, String>,
    body: &[u8],
) -> Option<(u16, String)> {
    for ext in http_extensions() {
        if let Some(response) = ext.dispatch_http(method, path, query, headers, body) {
            return Some(response);
        }
    }
    None
}

pub fn check_http_policy(
    session_id: Option<&str>,
    method: &str,
    path: &str,
) -> Result<(), String> {
    for ext in http_extensions() {
        ext.check_http_policy(session_id, method, path)?;
    }
    Ok(())
}

pub fn resolve_owner_for_session(session_id: &str) -> Option<String> {
    orch_item_hook().and_then(|h| h.resolve_owner_for_session(session_id))
}

pub fn validate_item_belongs_to_owner(
    owner_id: &str,
    item_id: &str,
) -> Result<(), (u16, String)> {
    match orch_item_hook() {
        Some(h) => h.validate_item_belongs_to_owner(owner_id, item_id),
        None => Ok(()),
    }
}

pub fn link_worker_to_item(
    owner_id: &str,
    item_id: &str,
    worker_id: &str,
    title: Option<&str>,
) -> Result<(), String> {
    match orch_item_hook() {
        Some(h) => h.link_worker_to_item(owner_id, item_id, worker_id, title),
        None => Ok(()),
    }
}

pub fn sync_worker_session(owner_id: &str, sync: &BotWorkerSessionSync) {
    if let Some(h) = orch_item_hook() {
        h.sync_worker_session(owner_id, sync);
    }
}

pub fn run_single_turn(
    req: SingleTurnRequest,
    sink: &dyn SingleTurnSink,
) -> Result<SingleTurnResult, String> {
    let runner = single_turn_runner()
        .ok_or_else(|| "single-turn runner not registered".to_string())?;
    runner.run_single_turn(req, sink)
}


pub fn emit_plugin_event(plugin_id: &str, event: &str, payload: Value) {
    let emitter = plugin_event_emitter_slot().lock_or_recover().clone();
    if let Some(emitter) = emitter {
        emitter.emit(plugin_id, event, payload);
    }
}

pub fn close_chat_session(session_id: &str, reason: &str) -> Result<(), String> {
    let hook = close_chat_session_slot().lock_or_recover().clone();
    match hook {
        Some(f) => f(session_id, reason),
        None => Err("close_chat_session hook not registered".to_string()),
    }
}

pub fn parent_session_state(session_id: &str) -> HostSessionState {
    let hook = parent_session_state_slot().lock_or_recover().clone();
    match hook {
        Some(f) => f(session_id),
        None => HostSessionState::TerminalOrOffline,
    }
}

pub fn send_prompt(tab_id: &str, agent: &str, text: &str) -> Result<(), String> {
    let hook = send_prompt_slot().lock_or_recover().clone();
    match hook {
        Some(f) => f(tab_id, agent, text),
        None => Err("send_prompt hook not registered".to_string()),
    }
}

pub fn list_workers(parent_session_id: Option<&str>) -> Vec<HostWorkerRecord> {
    let host = worker_host_slot().lock_or_recover().clone();
    host.map(|h| h.list_workers(parent_session_id))
        .unwrap_or_default()
}

pub fn resume_worker(worker_id: &str, message: Option<&str>) -> Result<(), String> {
    let host = worker_host_slot().lock_or_recover().clone();
    match host {
        Some(h) => h.resume_worker(worker_id, message),
        None => Err("worker host not registered".to_string()),
    }
}

pub fn step_session_host() -> Option<Arc<dyn StepSessionHost>> {
    step_session_host_slot().lock_or_recover().clone()
}

pub fn on_step_activity(
    tab_id: &str,
    usage: Option<HostStepUsage>,
    total_cost_usd: Option<f64>,
) {
    let observer = step_session_observer_slot().lock_or_recover().clone();
    if let Some(observer) = observer {
        observer.on_step_activity(tab_id, usage, total_cost_usd);
    }
}

pub fn on_step_approval_changed(tab_id: &str, waiting: bool, tool: Option<String>) {
    let observer = step_session_observer_slot().lock_or_recover().clone();
    if let Some(observer) = observer {
        observer.on_step_approval_changed(tab_id, waiting, tool);
    }
}

pub fn on_step_turn_end(tab_id: &str, final_text: &str, is_error: bool, hit_limit: bool) {
    let observer = step_session_observer_slot().lock_or_recover().clone();
    if let Some(observer) = observer {
        observer.on_step_turn_end(tab_id, final_text, is_error, hit_limit);
    }
}

pub fn on_step_exit(
    tab_id: &str,
    code: Option<i32>,
    stderr_tail: &str,
    reason: &str,
    last_text: &str,
) {
    let observer = step_session_observer_slot().lock_or_recover().clone();
    if let Some(observer) = observer {
        observer.on_step_exit(tab_id, code, stderr_tail, reason, last_text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct PrefixHttpExt {
        prefix: &'static str,
        body: &'static str,
        deny_path: Option<&'static str>,
    }

    impl HttpExtension for PrefixHttpExt {
        fn dispatch_http(
            &self,
            _method: &str,
            path: &str,
            _query: &str,
            _headers: &HashMap<String, String>,
            _body: &[u8],
        ) -> Option<(u16, String)> {
            path.starts_with(self.prefix)
                .then(|| (200, self.body.to_string()))
        }

        fn check_http_policy(
            &self,
            _session_id: Option<&str>,
            _method: &str,
            path: &str,
        ) -> Result<(), String> {
            if self.deny_path == Some(path) {
                return Err(format!("blocked by {}", self.prefix));
            }
            Ok(())
        }
    }

    #[test]
    fn multiple_http_extensions_dispatch_by_route_and_chain_policy_checks() {
        register_http_extension(Arc::new(PrefixHttpExt {
            prefix: "/v1/host-spi-test-a/",
            body: r#"{"ok":true,"ext":"a"}"#,
            deny_path: Some("/v1/host-spi-test-denied"),
        }));
        register_http_extension(Arc::new(PrefixHttpExt {
            prefix: "/v1/host-spi-test-b/",
            body: r#"{"ok":true,"ext":"b"}"#,
            deny_path: Some("/v1/host-spi-test-denied-b"),
        }));

        let headers = HashMap::new();
        assert_eq!(
            dispatch_http("GET", "/v1/host-spi-test-a/ping", "", &headers, &[]),
            Some((200, r#"{"ok":true,"ext":"a"}"#.to_string()))
        );
        assert_eq!(
            dispatch_http("GET", "/v1/host-spi-test-b/ping", "", &headers, &[]),
            Some((200, r#"{"ok":true,"ext":"b"}"#.to_string()))
        );
        assert_eq!(
            dispatch_http("GET", "/v1/host-spi-test-unmatched", "", &headers, &[]),
            None
        );

        assert!(check_http_policy(None, "GET", "/v1/host-spi-test-a/ping").is_ok());
        assert!(check_http_policy(None, "POST", "/v1/host-spi-test-denied").is_err());
        assert!(check_http_policy(None, "POST", "/v1/host-spi-test-denied-b").is_err());
    }

    #[test]
    fn browser_session_identities_distinguish_bot_workers_and_never_downgrade() {
        record_bot_session_identity("sess-bot-main", Some("bot_alpha"));
        record_bot_worker_identity("sess-bot-worker-1", Some("bot_alpha"));
        record_bot_worker_identity("sess-bot-worker-2", Some("bot_alpha"));
        record_bot_session_identity("sess-bot-grandchild", Some("bot_alpha"));
        record_non_bot_session_identity("sess-human-1");
        record_non_bot_session_identity("sess-worker-human");

        let bot = session_bot_identity("sess-bot-main");
        assert!(bot.as_ref().is_some_and(|b| b.is_bot_restricted()));
        assert_eq!(bot.and_then(|b| b.bot_id).as_deref(), Some("bot_alpha"));
        assert!(is_bot_or_inherited_session("sess-bot-worker-1"));
        assert!(is_bot_or_inherited_session("sess-bot-worker-2"));
        assert_eq!(resolve_session_bot_id("sess-bot-worker-1").as_deref(), Some("bot_alpha"));

        // Late non-bot registration must never clear a Bot restriction.
        record_non_bot_session_identity("sess-bot-worker-1");
        assert!(is_bot_or_inherited_session("sess-bot-worker-1"));

        // Non-bot sessions and unknown sessions are not flagged as Bot-owned.
        assert!(!is_bot_or_inherited_session("sess-human-1"));
        assert!(session_bot_identity("sess-human-1").is_some());
        assert!(!is_bot_or_inherited_session("sess-human-1"));
        assert!(session_bot_identity("sess-never-registered-xyz").is_none());
        assert_eq!(resolve_session_bot_id("sess-human-1"), None);
        assert!(!is_bot_or_inherited_session(""));
    }
}
