//! Lightweight multi-agent orchestration control plane (`docs/lightweight-orchestration.md`).

mod http;
mod spawn;
mod store;
mod tasks;
mod types;
mod wake;
mod remote;
mod workers;
mod worktree;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_reap;
#[cfg(test)]
mod tests_cleanup;

use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mt_host::crypto_rand::random_hex;
use mt_host::git_worktree::is_path_within;
use mt_host::json_store::JsonStore;
use mt_host::loopback_http::{bind_loopback, Router};
use serde_json::Value;

use crate::lock::LockOrRecover;
use crate::state::App;

pub use http::{cache_claude_models, discover_models};
pub use types::{
    CircuitBreakerSnapshot, LaunchContext, OrchEvent, OrchEventSink, OrchRole, OrchRun,
    OrchRuntime, OrchTask, ParentNoticeSnapshot, ParentSessionState, PendingQuestion, RunStatus,
    TaskStatus, TasksChangedPayload, WakeItem, WakeKind, WorkerLaunch, WorkerRecord, WorkerStatus,
    WorkerUsage, WorkerWorktree, WorktreeCleanupError, WorktreeCleanupRemoved, WorktreeCleanupReport,
    WorktreeCleanupSkipped, WorktreeDiffSnapshot, WorktreeMergeResult,
    DEFAULT_IDLE_REAP_DELAY, DEFAULT_WORKER_TIMEOUT_SECS, DISPATCH_CIRCUIT_BREAK_FAILURES,
    MAX_ACTIVE_WORKERS_PER_PARENT,
};
pub use wake::format_wake_prompt;

use self::http::{build_router, serve_loop};
use self::store::load_persisted_state;
use self::types::{PersistedOrchState, Registry};

const BRIDGE_SCRIPT_NAME: &str = "mt-orch.mjs";
const BRIDGE_SCRIPT_SOURCE: &str = include_str!("../../../../extensions/mt-orch.mjs");
const BROWSER_SCRIPT_NAME: &str = "mt-browser.mjs";
const BROWSER_SCRIPT_SOURCE: &str = include_str!("../../../../extensions/mt-browser.mjs");
const STALL_WATCHDOG_POLL_MS: u64 = 250;
const STALL_WATCHDOG_CHECK_EVERY_MS: u64 = 5_000;

/// Core orchestration state + local HTTP control server.
pub struct OrchestrationService {
    token: String,
    pub(super) addr: SocketAddr,
    bridge_script: Option<PathBuf>,
    browser_script: Option<PathBuf>,
    worktrees_dir: PathBuf,
    store: JsonStore<PersistedOrchState>,
    registry: Mutex<Registry>,
    /// Serializes idle process reaping against `send` / `resume` respawns (locked before `registry`).
    process_lifecycle_lock: Mutex<()>,
    runtime: Arc<dyn OrchRuntime>,
    router: Router<OrchestrationService>,
    idle_reap_delay: Duration,
    shutdown: Arc<AtomicBool>,
    server_thread: Mutex<Option<thread::JoinHandle<()>>>,
    watchdog_thread: Mutex<Option<thread::JoinHandle<()>>>,
}

impl OrchestrationService {
    pub fn start(data_dir: &Path, runtime: Arc<dyn OrchRuntime>) -> Result<Arc<Self>, String> {
        Self::start_with_idle_reap_delay(data_dir, runtime, DEFAULT_IDLE_REAP_DELAY)
    }

    pub fn start_with_idle_reap_delay(
        data_dir: &Path,
        runtime: Arc<dyn OrchRuntime>,
        idle_reap_delay: Duration,
    ) -> Result<Arc<Self>, String> {
        let listener = bind_loopback(0).map_err(|e| format!("failed to bind orchestration listener: {e}"))?;
        let addr = listener.local_addr().map_err(|e| format!("failed to inspect orchestration listener addr: {e}"))?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let store = JsonStore::new(data_dir.join("orchestration.json"), "orch");
        let initial_registry = load_persisted_state(store.path());

        let service = Arc::new(Self {
            token: random_hex(32), addr,
            bridge_script: crate::pi_ext::ensure_file(data_dir, BRIDGE_SCRIPT_NAME, BRIDGE_SCRIPT_SOURCE, "orch"),
            browser_script: crate::pi_ext::ensure_file(data_dir, BROWSER_SCRIPT_NAME, BROWSER_SCRIPT_SOURCE, "browser"),
            worktrees_dir: data_dir.join("worktrees"), store, registry: Mutex::new(initial_registry),
            process_lifecycle_lock: Mutex::new(()), runtime, router: build_router(), idle_reap_delay,
            shutdown: Arc::clone(&shutdown), server_thread: Mutex::new(None), watchdog_thread: Mutex::new(None),
        });
        let (svc_http, sd_http) = (Arc::clone(&service), Arc::clone(&shutdown));
        let handle = thread::Builder::new().name("mt-orch-http".into())
            .spawn(move || serve_loop(listener, svc_http, sd_http))
            .map_err(|e| format!("failed to start orchestration HTTP thread: {e}"))?;
        let (svc_wd, sd_wd) = (Arc::clone(&service), Arc::clone(&shutdown));
        let watchdog = thread::Builder::new().name("mt-orch-watchdog".into())
            .spawn(move || watchdog_loop(svc_wd, sd_wd)).ok();
        *service.server_thread.lock_or_recover() = Some(handle);
        *service.watchdog_thread.lock_or_recover() = watchdog;
        Ok(service)
    }

    pub fn base_url(&self) -> String { format!("http://{}", self.addr) }
    pub fn endpoint(&self) -> (String, String) { (self.base_url(), self.token.clone()) }
    #[cfg(test)] pub fn token(&self) -> &str { &self.token }
    #[cfg(test)] pub fn bridge_script_path(&self) -> Option<&Path> { self.bridge_script.as_deref() }
    #[cfg(test)] pub(super) fn worktrees_dir(&self) -> &Path { &self.worktrees_dir }
    pub fn bridge_command(&self) -> Option<String> { Some(format!("node \"{}\"", self.bridge_script.as_deref()?.display())) }
    pub fn browser_bridge_command(&self) -> Option<String> { Some(format!("node \"{}\"", self.browser_script.as_deref()?.display())) }

    pub fn env_for_launch(&self, ctx: &LaunchContext) -> Vec<(String, String)> {
        let mut envs = vec![
            ("MT_ORCH_URL".into(), self.base_url()),
            ("MT_ORCH_TOKEN".into(), self.token.clone()),
            ("MT_SESSION_ID".into(), ctx.session_id.clone()),
            ("MT_ORCH_ROLE".into(), ctx.role.as_str().into()),
        ];
        if let Some(p) = &self.bridge_script { envs.push(("MT_ORCH_SCRIPT".into(), p.display().to_string())); }
        if let Some(cmd) = self.bridge_command() { envs.push(("MT_ORCH_CMD".into(), cmd)); }
        if should_inject_browser_env(&ctx.session_id) {
            if let Some(p) = &self.browser_script { envs.push(("MT_BROWSER_SCRIPT".into(), p.display().to_string())); }
            if let Some(cmd) = self.browser_bridge_command() { envs.push(("MT_BROWSER_CMD".into(), cmd)); } if crate::host_spi::browser_open() { envs.push(("MT_BROWSER_OPEN".into(), "1".into())); }
        }
        if let Some(wid) = &ctx.worker_id { envs.push(("MT_WORKER_ID".into(), wid.clone())); }
        envs
    }

    pub fn shutdown(&self) {
        if self.shutdown.swap(true, Ordering::SeqCst) { return; }
        // Keep waking the blocking accept() loop until the server thread has
        // exited: a single 200ms wake connection can time out under load and
        // would otherwise leave `join()` blocked forever.
        let wake_addr = self.addr;
        let server_exited = Arc::new(AtomicBool::new(false));
        let wake_done = Arc::clone(&server_exited);
        let waker = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(15);
            while !wake_done.load(Ordering::SeqCst) && Instant::now() < deadline {
                let _ = TcpStream::connect_timeout(&wake_addr, Duration::from_millis(200));
                thread::sleep(Duration::from_millis(50));
            }
        });
        if let Some(h) = self.server_thread.lock_or_recover().take() { let _ = h.join(); }
        server_exited.store(true, Ordering::SeqCst);
        let _ = waker.join();
        if let Some(h) = self.watchdog_thread.lock_or_recover().take() { let _ = h.join(); }
        let tabs_to_stop: Vec<String> = {
            let reg = &mut *self.registry.lock_or_recover();
            let now = now_ms();
            reg.pending_reaps.clear();
            let mut tabs = Vec::new();
            for w in reg.workers.values_mut() {
                if w.status.is_active() {
                    w.status = WorkerStatus::Interrupted;
                    w.waiting_approval = false;
                    w.approval_tool = None;
                    w.stalled = false;
                    w.updated_at = now;
                    tabs.push(w.tab_id.clone());
                    reg.reaped_workers.insert(w.id.clone());
                } else if matches!(w.status, WorkerStatus::Completed | WorkerStatus::Failed) && !reg.reaped_workers.contains(&w.id) {
                    tabs.push(w.tab_id.clone());
                    reg.reaped_workers.insert(w.id.clone());
                }
            }
            tabs
        };
        self.persist_state();
        for tab_id in tabs_to_stop { self.runtime.stop_worker_process(&tab_id, "shutdown"); }
    }
}

fn watchdog_loop(service: Arc<OrchestrationService>, shutdown: Arc<AtomicBool>) {
    let poll_ms = (service.idle_reap_delay.as_millis() as u64 / 2).clamp(10, STALL_WATCHDOG_POLL_MS);
    let mut stall_elapsed_ms: u64 = 0;
    while !shutdown.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(poll_ms));
        if shutdown.load(Ordering::SeqCst) { break; }
        let _ = service.reap_idle_workers(Instant::now());
        stall_elapsed_ms = stall_elapsed_ms.saturating_add(poll_ms);
        if stall_elapsed_ms >= STALL_WATCHDOG_CHECK_EVERY_MS {
            stall_elapsed_ms = 0;
            let _ = service.check_stalled_workers(now_ms());
        }
    }
}

pub fn map_claude_permission(permission: &str) -> &'static str {
    crate::chat_process::normalize_permission(permission)
}

pub fn build_worker_spec(launch: &WorkerLaunch) -> Result<crate::chat_process::ValidatedLaunchSpec, String> {
    record_worker_browser_origin(launch);
    let pi_session_file = (launch.resume && launch.agent == "pi").then(|| {
        crate::pi_session::sessions(&launch.cwd).into_iter().find(|s| s.id == launch.session_id).map(|s| s.path)
    }).flatten();
    let session_id = if pi_session_file.is_some() { None } else { Some(launch.session_id.clone()) };
    let fresh = !launch.resume || (launch.agent == "pi" && pi_session_file.is_none());
    crate::chat_process::ValidatedLaunchSpec::build(crate::chat_process::LaunchSpecInput {
        tab_id: launch.tab_id.clone(), cwd: launch.cwd.clone(), agent: Some(launch.agent.clone()),
        surface: crate::chat_process::LaunchSurface::Headless, permission: Some(launch.permission.clone()),
        restricted: false, session_file: pi_session_file, session_id, fork_from: None,
        fresh: Some(fresh), provider: launch.provider.clone(), model: launch.model.clone(),
        split_pi_model_prefix: false, effort: launch.effort.clone(), thinking_level: None,
        extra_args: Vec::new(), bot_id: None,
    })
}

/// Register worker `session_id` -> browser bot restriction on the server side so
/// a Bot cannot escape browser gating by spawning a Task Thread (`mt-orch spawn`).
fn record_worker_browser_origin(launch: &WorkerLaunch) {
    if crate::host_spi::is_bot_or_inherited_session(&launch.parent_session_id) {
        let bot_id = crate::host_spi::resolve_session_bot_id(&launch.parent_session_id);
        crate::host_spi::record_bot_worker_identity(&launch.session_id, bot_id.as_deref());
        // Also key by tab_id in case a child resolves identity through its tab.
        crate::host_spi::record_bot_worker_identity(&launch.tab_id, bot_id.as_deref());
    } else {
        crate::host_spi::record_non_bot_session_identity(&launch.session_id);
        crate::host_spi::record_non_bot_session_identity(&launch.tab_id);
    }
}

/// Whether browser bridge bootstrap variables should be injected for `session_id`.
fn should_inject_browser_env(session_id: &str) -> bool {
    !crate::host_spi::is_bot_or_inherited_session(session_id)
}

#[cfg(test)]
mod worker_browser_origin_tests {
    use super::*;

    fn make_launch(parent_session_id: &str, worker_session_id: &str, tag: &str) -> WorkerLaunch {
        WorkerLaunch {
            worker_id: format!("wrk-d2-{tag}"),
            parent_session_id: parent_session_id.to_string(),
            tab_id: format!("orch-wrk-d2-{tag}"),
            session_id: worker_session_id.to_string(),
            agent: "claude".to_string(),
            cwd: std::env::temp_dir().display().to_string(),
            provider: None,
            model: None,
            effort: None,
            permission: "default".to_string(),
            resume: false,
        }
    }

    #[test]
    fn worker_spawned_by_bot_inherits_browser_restriction_and_env_stripping() {
        let bot_parent = format!("d2-bot-parent-{}", mt_host::mint_uuid_v4());
        crate::host_spi::record_bot_session_identity(&bot_parent, Some("bot_parent_d2"));
        let worker_sid = mt_host::mint_uuid_v4();
        let launch = make_launch(&bot_parent, &worker_sid, "bot");
        assert!(build_worker_spec(&launch).is_ok());

        // Worker session is now server-side registered as inheriting Bot restriction.
        assert!(crate::host_spi::is_bot_or_inherited_session(&worker_sid));
        assert!(crate::host_spi::session_bot_identity(&worker_sid).is_some_and(|i| i.is_bot_restricted()));
        assert!(!should_inject_browser_env(&worker_sid));
    }

    #[test]
    fn worker_spawned_by_human_session_keeps_browser_bootstrap_allowed() {
        let human_parent = format!("d2-human-parent-{}", mt_host::mint_uuid_v4());
        crate::host_spi::record_non_bot_session_identity(&human_parent);
        let worker_sid = mt_host::mint_uuid_v4();
        let launch = make_launch(&human_parent, &worker_sid, "human");
        assert!(build_worker_spec(&launch).is_ok());
        assert!(!crate::host_spi::is_bot_or_inherited_session(&worker_sid));
        assert!(should_inject_browser_env(&worker_sid));
    }
}

struct LiveRuntime { app: Arc<App>, events: Arc<dyn OrchEventSink> }

impl OrchRuntime for LiveRuntime {
    fn allowed_project_roots(&self) -> Vec<PathBuf> {
        self.app.read(|s| s.projects.iter().map(|p| PathBuf::from(&p.path)).collect())
    }
    fn default_cwd_for_session(&self, session_id: &str) -> Option<PathBuf> {
        if let Some(cwd) = crate::chat_process::cwd_for_session(session_id) {
            return Some(PathBuf::from(cwd));
        }
        self.app.read(|st| {
            st.sessions
                .iter()
                .find(|s| s.id == session_id || s.conversation_id.as_deref() == Some(session_id))
                .filter(|s| !s.cwd.trim().is_empty())
                .map(|s| PathBuf::from(&s.cwd))
        })
    }
    fn default_agent_for_session(&self, sid: &str) -> Option<String> { crate::chat_process::agent_for_session(sid) }
    fn spawn_worker_process(&self, launch: &WorkerLaunch) -> Result<(), String> {
        let spec = build_worker_spec(launch)?;
        crate::chat_process::open_headless_validated(spec, LaunchContext::worker(&launch.session_id, &launch.worker_id)).map(|_| ())
    }
    fn send_prompt(&self, tab: &str, agent: &str, text: &str) -> Result<(), String> { crate::chat_process::send_prompt(tab, agent, text) }
    fn parent_session_state(&self, sid: &str) -> ParentSessionState { crate::chat_process::parent_session_state(sid) }
    fn stop_worker_process(&self, tab_id: &str, reason: &str) {
        if let Err(err) = crate::chat_process::close_and_wait(tab_id, reason) {
            crate::log::log("orch", "failed to close worker process", Some(&format!("tab={tab_id} err={err}")));
        }
    }
    fn list_models(&self, agent: Option<&str>) -> Value { discover_models(agent) }
    fn emit_event(&self, event: OrchEvent) {
        let label = match &event {
            OrchEvent::WorkerSpawned { worker } => format!("spawned {}", worker.id),
            OrchEvent::WorkerUpdated { worker } => format!("updated {}", worker.id),
            OrchEvent::WorkerAsked { worker } => format!("asked {}", worker.id),
            OrchEvent::WorkerDone { worker } => format!("done {}", worker.id),
            OrchEvent::WorkerStopped { worker } => format!("stopped {}", worker.id),
            OrchEvent::ParentWoken { parent_session_id, item_count } => format!("woke parent={parent_session_id} items={item_count}"),
            OrchEvent::ParentNotice { parent_session_id, items, .. } => format!("parent notice parent={parent_session_id} items={}", items.len()),
            OrchEvent::CircuitBreakerChanged { parent_session_id, failures, open } => format!("circuit breaker parent={parent_session_id} failures={failures} open={open}"),
            OrchEvent::TasksChanged { parent_session_id, run_id } => format!("tasks changed parent={parent_session_id} run={run_id}"),
        };
        crate::log::log("orch", &label, None);
        crate::orchestration_bot_sync::sync_event(&event);
        if !matches!(&event, OrchEvent::ParentWoken { .. }) { self.events.emit(event); }
    }
}

// Global backend wired by the shell (or the agent host) and consumed by `chat_process`.
enum Backend {
    Local(Arc<OrchestrationService>),
    Remote(Arc<remote::RemoteOrch>),
}

static GLOBAL: Mutex<Option<Backend>> = Mutex::new(None);

fn local_service() -> Option<Arc<OrchestrationService>> {
    match GLOBAL.lock_or_recover().as_ref() {
        Some(Backend::Local(service)) => Some(Arc::clone(service)),
        _ => None,
    }
}

fn remote_orch() -> Option<Arc<remote::RemoteOrch>> {
    match GLOBAL.lock_or_recover().as_ref() {
        Some(Backend::Remote(remote)) => Some(Arc::clone(remote)),
        _ => None,
    }
}

pub(crate) fn require_global() -> Result<Arc<OrchestrationService>, String> {
    local_service().ok_or_else(|| "orchestration service is not initialized".to_string())
}

pub fn install_service(service: Arc<OrchestrationService>) {
    *GLOBAL.lock_or_recover() = Some(Backend::Local(service));
}

pub fn uninstall_service(service: &Arc<OrchestrationService>) {
    let mut guard = GLOBAL.lock_or_recover();
    let matches = matches!(guard.as_ref(), Some(Backend::Local(current)) if Arc::ptr_eq(current, service));
    if matches {
        *guard = None;
    }
}

pub fn init(app: Arc<App>, events: Arc<dyn OrchEventSink>, data_dir: &Path) {
    init_with_agent_host(app, events, data_dir, false);
}

/// Initialize either the in-process service or the IPC proxy to the agent host.
pub fn init_with_agent_host(
    app: Arc<App>,
    events: Arc<dyn OrchEventSink>,
    data_dir: &Path,
    use_host: bool,
) -> bool {
    let mut guard = GLOBAL.lock_or_recover();
    let existing_remote = matches!(guard.as_ref(), Some(Backend::Remote(_)));
    if guard.is_some() {
        return existing_remote;
    }
    if use_host {
        match crate::agent_host::runtime::ensure_host_discovery(data_dir) {
            Ok(_record) => {
                let remote = remote::RemoteOrch::start(data_dir.to_path_buf(), events);
                let endpoint = remote::http_endpoint(&remote);
                crate::log::log(
                    "orch",
                    "orchestration control plane hosted by the agent host",
                    endpoint.map(|(url, _)| format!("url={url}")).as_deref(),
                );
                *guard = Some(Backend::Remote(remote));
                return true;
            }
            Err(err) => crate::log::log(
                "orch",
                "agent host unavailable; falling back to the in-process orchestration service",
                Some(&err),
            ),
        }
    }
    match OrchestrationService::start(data_dir, Arc::new(LiveRuntime { app, events })) {
        Ok(service) => {
            crate::log::log(
                "orch",
                "orchestration control server listening",
                Some(&format!("url={}", service.base_url())),
            );
            *guard = Some(Backend::Local(service));
        }
        Err(err) => crate::log::log("orch", "orchestration disabled for this launch", Some(&err)),
    }
    false
}

/// Stop the in-process service. Remote proxies leave the host orchestration alive.
pub fn shutdown() {
    if let Some(service) = local_service() {
        service.shutdown();
    }
}

/// Stop orchestration everywhere (KillAndClose). Remote mode asks the host to stop.
pub fn shutdown_background() {
    if let Some(remote) = remote_orch() {
        remote::shutdown_orchestration(&remote);
        remote.disconnect();
        return;
    }
    if let Some(service) = local_service() {
        service.shutdown();
    }
}

/// Drop the UI-side proxy/event stream without ending host workers or sessions.
pub fn disconnect_remote() {
    if let Some(remote) = remote_orch() {
        remote.disconnect();
    }
}

#[allow(dead_code)]
pub fn http_endpoint() -> Option<(String, String)> {
    if let Some(remote) = remote_orch() {
        return remote::http_endpoint(&remote);
    }
    local_service().map(|service| (service.base_url(), service.token.clone()))
}

pub fn on_session_idle(session_id: &str) {
    if let Some(service) = local_service() {
        service.on_session_idle(session_id);
    }
}

pub fn on_parent_exit(session_id: &str) {
    if let Some(service) = local_service() {
        service.on_parent_exit(session_id);
    }
}

pub fn on_worker_turn_end_with_limit(tab_id: &str, text: &str, is_error: bool, hit_limit: bool) {
    if let Some(service) = local_service() {
        service.on_worker_turn_end_with_limit(tab_id, text, is_error, hit_limit);
    }
}

pub fn on_worker_exit(tab_id: &str, code: Option<i32>, stderr_tail: &str, reason: &str, last_text: &str) {
    if let Some(service) = local_service() {
        service.on_worker_exit(tab_id, code, stderr_tail, reason, last_text);
    }
}

pub fn on_worker_approval_changed(tab_id: &str, waiting: bool, tool: Option<String>) {
    if let Some(service) = local_service() {
        service.on_worker_approval_changed(tab_id, waiting, tool);
    }
}

pub fn on_worker_activity(tab_id: &str, usage_delta: Option<WorkerUsage>, total_cost_usd: Option<f64>) {
    if let Some(service) = local_service() {
        service.on_worker_activity(tab_id, usage_delta, total_cost_usd);
    }
}

pub fn list_workers(parent_session_id: Option<&str>) -> Vec<WorkerRecord> {
    if let Some(remote) = remote_orch() {
        return remote::worker_list(&remote, parent_session_id);
    }
    local_service().map_or_else(Vec::new, |service| match parent_session_id {
        Some(parent) => service.list_workers(parent),
        None => service.list_all_workers(),
    })
}

pub fn stop_worker(worker_id: &str) -> Result<WorkerRecord, String> {
    if let Some(remote) = remote_orch() {
        return remote::stop_worker(&remote, worker_id);
    }
    local_service()
        .ok_or_else(|| "orchestration service is not running".to_string())?
        .stop_worker_from_ui(worker_id)
}

pub fn stop_all(parent_session_id: &str) -> Vec<WorkerRecord> {
    if let Some(remote) = remote_orch() {
        return remote::stop_all(&remote, parent_session_id);
    }
    local_service().map_or_else(Vec::new, |service| {
        service.stop_all_for_parent_from_ui(parent_session_id)
    })
}

pub fn close_workers(worker_ids: &[String]) -> usize {
    if let Some(remote) = remote_orch() {
        return remote::close_workers(&remote, worker_ids);
    }
    local_service().map_or(0, |service| service.close_workers_from_ui(worker_ids))
}

pub fn close_workers_for_session(session_id: &str, conversation_id: Option<&str>) -> usize {
    let ids: Vec<String> = list_workers(None)
        .into_iter()
        .filter(|w| w.parent_session_id == session_id || conversation_id == Some(w.parent_session_id.as_str()))
        .map(|w| w.id)
        .collect();
    close_workers(&ids)
}

pub fn list_notices() -> Vec<ParentNoticeSnapshot> {
    if let Some(remote) = remote_orch() {
        return remote::list_notices(&remote);
    }
    local_service().map_or_else(Vec::new, |service| service.list_manual_notices())
}

pub fn dismiss_notices(parent_session_id: &str) -> Vec<WakeItem> {
    if let Some(remote) = remote_orch() {
        return remote::dismiss_notices(&remote, parent_session_id);
    }
    local_service().map_or_else(Vec::new, |service| service.take_manual_notices(parent_session_id))
}

pub fn list_circuit_breakers() -> Vec<CircuitBreakerSnapshot> {
    if let Some(remote) = remote_orch() {
        return remote::list_breakers(&remote);
    }
    local_service().map_or_else(Vec::new, |service| service.list_circuit_breakers())
}

pub fn reset_circuit_breaker(parent_session_id: &str) -> bool {
    if let Some(remote) = remote_orch() {
        return remote::reset_breaker(&remote, parent_session_id);
    }
    local_service().is_some_and(|service| service.reset_circuit_breaker(parent_session_id, false))
}

pub fn reset_circuit_breaker_if_open(parent_session_id: &str) -> bool {
    if let Some(remote) = remote_orch() {
        return remote::reset_breaker(&remote, parent_session_id);
    }
    local_service().is_some_and(|service| service.reset_circuit_breaker(parent_session_id, true))
}

pub fn worktree_diff(worker_id: &str) -> Result<WorktreeDiffSnapshot, String> {
    if let Some(remote) = remote_orch() {
        return remote::worktree_diff(&remote, worker_id);
    }
    require_global()?.worktree_diff(worker_id)
}

pub fn worktree_merge(worker_id: &str) -> Result<WorktreeMergeResult, String> {
    if let Some(remote) = remote_orch() {
        return remote::worktree_merge(&remote, worker_id);
    }
    require_global()?.worktree_merge(worker_id)
}

pub fn resume_worker(worker_id: &str, message: Option<&str>) -> Result<WorkerRecord, String> {
    if let Some(remote) = remote_orch() {
        return remote::resume_worker(&remote, worker_id, message);
    }
    require_global()?.resume_worker(worker_id, message)
}

pub fn send_to_worker(worker_id: &str, message: &str) -> Result<WorkerRecord, String> {
    if let Some(remote) = remote_orch() {
        return remote::send_to_worker(&remote, worker_id, message);
    }
    require_global()?.send_to_worker(worker_id, message)
}

pub fn list_runs(parent_session_id: Option<&str>) -> Vec<OrchRun> {
    if let Some(remote) = remote_orch() {
        return remote::list_runs(&remote, parent_session_id);
    }
    local_service().map(|service| service.list_runs(parent_session_id)).unwrap_or_default()
}

pub fn list_tasks(parent_session_id: Option<&str>, run_id: Option<&str>, ready_only: bool) -> Vec<OrchTask> {
    if let Some(remote) = remote_orch() {
        return remote::list_tasks(&remote, parent_session_id, run_id, ready_only);
    }
    local_service()
        .map(|service| service.list_tasks(parent_session_id, run_id, ready_only))
        .unwrap_or_default()
}

pub fn decide_gate(task_id: &str, approved: bool, note: Option<&str>) -> Result<OrchTask, String> {
    if let Some(remote) = remote_orch() {
        return remote::decide_gate(&remote, task_id, approved, note);
    }
    require_global()?.decide_gate(task_id, approved, note)
}

pub fn worktree_clean(worker_id: &str, force: bool) -> Result<WorkerRecord, String> {
    if let Some(remote) = remote_orch() {
        return remote::worktree_clean(&remote, worker_id, force);
    }
    require_global()?.worktree_clean(worker_id, force)
}

pub fn env_for_launch(ctx: &LaunchContext) -> Vec<(String, String)> {
    if let Some(remote) = remote_orch() {
        return remote::env_for_launch(&remote, ctx);
    }
    local_service().map(|service| service.env_for_launch(ctx)).unwrap_or_default()
}
/// Single-line, cmd.exe-safe system prompt appendix for Claude Code (`--append-system-prompt`).
pub fn claude_system_prompt(role: OrchRole) -> Option<String> {
    if local_service().is_none() && remote_orch().is_none() {
        return None;
    }
    Some(build_claude_system_prompt(role))
}

pub fn build_claude_system_prompt(role: OrchRole) -> String {
    match role {
        OrchRole::Coordinator => concat!(
            "MultiTerminals Orchestration: run node with env MT_ORCH_SCRIPT. ",
            "Core: spawn --task TEXT [--model ID] [--worktree], models, send --to ID --message TEXT, list, stop --worker ID or --all. ",
            "Prefer over built-in Agent/subagent tools for workers, multi-model runs, parallel edits, worktrees, cross-project/trackable tasks; built-in subagents only for quick read-only lookups. ",
            "Omit --agent unless switching CLI; check models first; --worktree for parallel repo edits. ",
            "Max 8 active workers; auto-wake on results (no polling). - reads stdin; --help all flags (effort, timeout, send-key, DAG/gates, resume)."
        ).to_string(),
        OrchRole::Worker => concat!(
            "MultiTerminals Worker: delegated background worker (nested spawn disabled). ",
            "Run node with env MT_ORCH_SCRIPT; stay strictly on task. ",
            "If blocked: ask --question TEXT [--options A,B]. ",
            "Before ending turn always done --summary TEXT [--status completed or failed] [--artifacts PATHS] (- reads stdin)."
        ).to_string(),
    }
}

/// Single-line, cmd.exe-safe browser bridge appendix for non-bot Claude/Codex sessions.
pub fn browser_system_prompt() -> Option<String> {
    if local_service().is_none() && remote_orch().is_none() {
        return None;
    }
    Some(build_browser_system_prompt())
}

pub fn build_browser_system_prompt() -> String {
    concat!(
        "MultiTerminals Local Browser: run node with MT_BROWSER_SCRIPT (or MT_BROWSER_CMD) to control the built-in WebView2 browser (localhost/127.0.0.1/[::1] policy only). ",
        "Commands: status, open [URL], navigate URL, snapshot, click SELECTOR, type SELECTOR TEXT, console, screenshot [--out PATH]. ",
        "Write commands return effects with new consoleErrors/httpErrors (HTTP 4xx/5xx)."
    )
    .to_string()
}

pub(super) fn trim_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|s| !s.is_empty()).map(ToOwned::to_owned)
}

pub(super) fn derive_title(task: &str) -> String {
    let trimmed = task.lines().find(|l| !l.trim().is_empty()).unwrap_or("Worker").trim();
    let mut out: String = trimmed.chars().take(48).collect();
    if trimmed.chars().count() > 48 { out.push('…'); }
    out
}

pub(super) fn is_within_any_root(candidate: &Path, roots: &[PathBuf]) -> bool {
    candidate.exists() && roots.iter().any(|root| root.exists() && is_path_within(root, candidate))
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}
