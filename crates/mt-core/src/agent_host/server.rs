//! Loopback TCP host lifecycle: single-instance mutex, discovery file, watchdog,
//! accept loop, and shared host state.

use std::collections::{HashMap, HashSet};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mt_host::crypto_rand::random_hex;
use serde_json::{json, Value};

use crate::lock::LockOrRecover;
use crate::orchestration::{OrchEvent, OrchestrationService};

use super::protocol::{
    self, DiscoveryRecord, MIN_COMPATIBLE_PROTOCOL, PROTOCOL_VERSION,
};
use super::server_conn;
pub(super) use super::server_conn::ConnHandle;
use super::session_buf::{sweep_spill_dir, SessionLogConfig};
use super::session_host::SessionHost;

const ACCEPT_POLL: Duration = Duration::from_millis(10);
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(10 * 60);
const DEFAULT_WATCHDOG: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy)]
pub struct AgentHostConfig {
    pub idle_exit: Duration,
    pub watchdog_interval: Duration,
    pub log_config: SessionLogConfig,
    /// Start the orchestration control plane inside this host process.
    pub enable_orchestration: bool,
    /// Install the host's service as the process-wide `orchestration` singleton.
    /// Only the real `--agent-host` process should do this.
    pub install_orchestration_global: bool,
}

impl Default for AgentHostConfig {
    fn default() -> Self {
        Self {
            idle_exit: DEFAULT_IDLE_EXIT,
            watchdog_interval: DEFAULT_WATCHDOG,
            log_config: SessionLogConfig::default(),
            enable_orchestration: true,
            install_orchestration_global: false,
        }
    }
}

pub(super) struct HostShared {
    pub(super) data_dir: PathBuf,
    pub(super) addr: SocketAddr,
    pub(super) token: String,
    pub(super) pid: u32,
    pub(super) host_epoch: u64,
    pub(super) config: AgentHostConfig,
    pub(super) draining: AtomicBool,
    pub(super) shutdown: AtomicBool,
    pub(super) clients: AtomicUsize,
    pub(super) next_conn_id: AtomicU64,
    pub(super) kicked_clients: AtomicU64,
    pub(super) sessions: Mutex<HashMap<String, Arc<SessionHost>>>,
    pub(super) open_lock: Mutex<()>,
    pub(super) opening: Arc<AtomicUsize>,
    pub(super) live_workers: Mutex<HashMap<String, String>>,
    pub(super) live_automation_runs: Mutex<HashSet<String>>,
    pub(super) orchestration: Mutex<Option<Arc<OrchestrationService>>>,
    pub(super) orch_subscribers: Mutex<Vec<Arc<ConnHandle>>>,
    exit_once: std::sync::Once,
    _live_mutex: protocol::NamedMutex,
}

pub struct AgentHost {
    shared: Arc<HostShared>,
    thread: Option<JoinHandle<()>>,
    watchdog: Option<JoinHandle<()>>,
    installed_global: Option<Arc<OrchestrationService>>,
}

impl AgentHost {
    pub fn start(data_dir: &Path) -> Result<Self, String> {
        Self::start_with_config(data_dir, AgentHostConfig::default())
    }

    pub fn start_with_config(data_dir: &Path, config: AgentHostConfig) -> Result<Self, String> {
        let live = protocol::acquire_live_mutex(data_dir)?.ok_or_else(|| {
            "an agent host is already running for this data directory".to_string()
        })?;
        let listener = mt_host::loopback_http::bind_loopback(0)
            .map_err(|e| format!("failed to bind agent host listener: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("failed to inspect agent host addr: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("failed to make agent host listener nonblocking: {e}"))?;
        let _ = std::fs::create_dir_all(data_dir);
        sweep_spill_dir(data_dir);

        let pid = std::process::id();
        let host_epoch = unix_millis();
        let token = random_hex(32);
        let shared = Arc::new(HostShared {
            data_dir: data_dir.to_path_buf(),
            addr,
            token: token.clone(),
            pid,
            host_epoch,
            config,
            draining: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            clients: AtomicUsize::new(0),
            next_conn_id: AtomicU64::new(0),
            kicked_clients: AtomicU64::new(0),
            sessions: Mutex::new(HashMap::new()),
            open_lock: Mutex::new(()),
            opening: Arc::new(AtomicUsize::new(0)),
            live_workers: Mutex::new(HashMap::new()),
            live_automation_runs: Mutex::new(HashSet::new()),
            orchestration: Mutex::new(None),
            orch_subscribers: Mutex::new(Vec::new()),
            exit_once: std::sync::Once::new(),
            _live_mutex: live,
        });
        let mut installed_global = None;
        if config.enable_orchestration {
            match super::orch_host::start_for_host(&shared) {
                Ok(service) => {
                    *shared.orchestration.lock_or_recover() = Some(Arc::clone(&service));
                    if config.install_orchestration_global {
                        crate::orchestration::install_service(Arc::clone(&service));
                        installed_global = Some(service);
                    }
                }
                Err(error) => {
                    crate::log::log(
                        "agent-host",
                        "orchestration control plane could not start",
                        Some(&error),
                    );
                }
            }
        }
        let record = DiscoveryRecord {
            protocol: PROTOCOL_VERSION,
            min_compatible_protocol: MIN_COMPATIBLE_PROTOCOL,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            addr: addr.to_string(),
            token,
            pid,
            host_epoch,
            draining: false,
            started_at: multiterminals_protocol::iso8601(host_epoch as i64),
        };
        protocol::write_discovery(data_dir, &record)?;

        let watchdog_shared = Arc::clone(&shared);
        let watchdog = match thread::Builder::new()
            .name("mt-agent-host-watchdog".into())
            .spawn(move || watchdog_loop(watchdog_shared))
        {
            Ok(handle) => handle,
            Err(error) => {
                protocol::remove_discovery_if_owned(data_dir, pid);
                return Err(format!("could not start agent host watchdog: {error}"));
            }
        };
        let thread_shared = Arc::clone(&shared);
        let handle = match thread::Builder::new()
            .name("mt-agent-host".into())
            .spawn(move || accept_loop(listener, thread_shared))
        {
            Ok(handle) => handle,
            Err(error) => {
                shared.shutdown.store(true, Ordering::SeqCst);
                let _ = watchdog.join();
                shared.cleanup_on_exit("start-abort");
                return Err(format!("could not start agent host thread: {error}"));
            }
        };
        Ok(Self {
            shared,
            thread: Some(handle),
            watchdog: Some(watchdog),
            installed_global,
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.shared.addr
    }

    pub fn token(&self) -> &str {
        &self.shared.token
    }

    pub fn is_shutdown(&self) -> bool {
        self.shared.shutdown.load(Ordering::SeqCst)
    }

    pub fn shutdown(&self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
    }

    pub fn wait(mut self) {
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.watchdog.take() {
            let _ = handle.join();
        }
        self.shared.cleanup_on_exit("host-wait");
        if let Some(service) = self.installed_global.take() {
            crate::orchestration::uninstall_service(&service);
        }
    }
}

impl Drop for AgentHost {
    fn drop(&mut self) {
        // Never block in Drop; ask accept loop and watchdog to run bounded cleanup.
        self.shared.shutdown.store(true, Ordering::SeqCst);
    }
}

/// Marks an in-flight session/worker spawn (process creation queued on global
/// locks before registration) so the watchdog never idle-exits or drains the
/// host underneath an open that has not reached `sessions` yet.
pub(super) struct OpenWorkGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for OpenWorkGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

impl HostShared {
    pub(super) fn open_work_guard(&self) -> OpenWorkGuard {
        self.opening.fetch_add(1, Ordering::SeqCst);
        OpenWorkGuard { counter: Arc::clone(&self.opening) }
    }

    pub(super) fn sessions_snapshot(&self) -> Vec<Arc<SessionHost>> {
        self.sessions.lock_or_recover().values().cloned().collect()
    }

    pub(super) fn is_idle(&self) -> bool {
        self.opening.load(Ordering::SeqCst) == 0
            && self.sessions_snapshot()
                .iter()
                .all(|session| !session.is_live() && !session.has_active_work())
            && !self.has_live_background_work()
    }

    pub(super) fn has_active_work(&self) -> bool {
        self.sessions_snapshot()
            .iter()
            .any(|session| session.has_active_work())
            || self.has_live_background_work()
    }

    pub(super) fn has_live_background_work(&self) -> bool {
        !self.live_workers.lock_or_recover().is_empty()
            || !self.live_automation_runs.lock_or_recover().is_empty()
    }

    pub(super) fn register_live_worker(&self, worker_id: &str, tab_id: &str) {
        self.live_workers
            .lock_or_recover()
            .insert(worker_id.to_string(), tab_id.to_string());
    }

    pub(super) fn unregister_worker_tab(&self, tab_id: &str) {
        self.live_workers.lock_or_recover().retain(|_, tab| tab != tab_id);
    }

    pub(super) fn clear_live_workers(&self) {
        self.live_workers.lock_or_recover().clear();
    }

    pub(super) fn live_worker_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.live_workers.lock_or_recover().keys().cloned().collect();
        ids.sort();
        ids
    }

    pub(super) fn begin_automation_run(&self, run_id: &str) {
        self.live_automation_runs.lock_or_recover().insert(run_id.to_string());
    }

    pub(super) fn end_automation_run(&self, run_id: &str) {
        self.live_automation_runs.lock_or_recover().remove(run_id);
    }

    pub(super) fn live_automation_run_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.live_automation_runs.lock_or_recover().iter().cloned().collect();
        ids.sort();
        ids
    }

    pub(super) fn orchestration_service(&self) -> Option<Arc<OrchestrationService>> {
        self.orchestration.lock_or_recover().clone()
    }

    pub(super) fn shutdown_orchestration(&self) {
        let service = self.orchestration.lock_or_recover().take();
        if let Some(service) = service {
            shutdown_orch_service(service);
        }
        self.clear_live_workers();
        self.live_automation_runs.lock_or_recover().clear();
    }

    pub(super) fn subscribe_orch(&self, conn: Arc<ConnHandle>) {
        let mut subscribers = self.orch_subscribers.lock_or_recover();
        if !subscribers.iter().any(|current| current.id() == conn.id()) {
            subscribers.push(conn);
        }
    }

    pub(super) fn detach_orch_subscriber(&self, conn_id: u64) {
        self.orch_subscribers
            .lock_or_recover()
            .retain(|conn| conn.id() != conn_id);
    }

    pub(super) fn broadcast_orch_event(&self, event: &OrchEvent) {
        let Ok(value) = serde_json::to_value(event) else {
            return;
        };
        let line = match super::protocol::encode_line(&super::protocol::Response::OrchEvent { event: value }) {
            Ok(line) => line,
            Err(_) => return,
        };
        let mut subscribers = self.orch_subscribers.lock_or_recover();
        let mut dead = Vec::new();
        for conn in subscribers.iter() {
            if !conn.try_send_line(&line) {
                dead.push(conn.id());
            }
        }
        if !dead.is_empty() {
            subscribers.retain(|conn| !dead.contains(&conn.id()));
        }
    }

    pub(super) fn counts(&self) -> (u64, u64, u64) {
        let sessions = self.sessions_snapshot();
        let mut live = 0u64;
        let mut active = 0u64;
        let mut pending = 0u64;
        for session in sessions {
            if session.is_live() {
                live += 1;
            }
            if session.has_active_work() {
                active += 1;
            }
            pending += session.pending_approval_count();
        }
        (live, active, pending)
    }

    pub(super) fn stats_value(&self) -> Value {
        let (live, active, pending) = self.counts();
        json!({
            "liveSessions": live,
            "activeTurns": active,
            "pendingApprovals": pending,
            "clients": self.clients.load(Ordering::SeqCst),
            "kickedClients": self.kicked_clients.load(Ordering::SeqCst),
            "draining": self.draining.load(Ordering::SeqCst),
            "hostEpoch": self.host_epoch,
            "pid": self.pid,
            "appVersion": env!("CARGO_PKG_VERSION"),
            "liveWorkerIds": self.live_worker_ids(),
            "liveAutomationRunIds": self.live_automation_run_ids(),
        })
    }

    pub(super) fn detach_connection(&self, conn_id: u64) {
        for session in self.sessions_snapshot() {
            session.detach(conn_id);
        }
    }

    pub(super) fn close_all_sessions(&self, reason: &str) {
        let sessions: Vec<Arc<SessionHost>> = {
            let mut map = self.sessions.lock_or_recover();
            map.drain().map(|(_, session)| session).collect()
        };
        for session in sessions {
            session.shutdown(reason);
        }
    }

    /// Bounded, once-only teardown of everything this host owns. Runs on normal
    /// shutdown, draining, idle exit, and orphan takeover so no `pi`/`claude`/
    /// `codex` child process (including orchestration workers outside `sessions`)
    /// survives the host. Never deletes another host's discovery file or spill.
    pub(super) fn cleanup_on_exit(&self, reason: &str) {
        self.exit_once.call_once(|| {
            let sessions = {
                let mut map = self.sessions.lock_or_recover();
                map.drain().map(|(_, session)| session).collect::<Vec<_>>()
            };
            let worker_tabs: Vec<String> = self
                .live_workers
                .lock_or_recover()
                .values()
                .cloned()
                .collect();
            // Close sessions and worker processes in parallel so total shutdown
            // latency stays bounded by a single close_and_wait window (~3 s),
            // not sessions_count * 3 s. Only touches this host's tab ids so
            // in-process test hosts never kill each other's processes.
            thread::scope(|scope| {
                for session in &sessions {
                    scope.spawn(move || session.shutdown(reason));
                }
                for tab_id in &worker_tabs {
                    scope.spawn(move || {
                        let _ = crate::chat_process::close_and_wait(tab_id, reason);
                    });
                }
            });
            self.shutdown_orchestration();
            self.wait_for_owned_chat_processes(&sessions, &worker_tabs, Duration::from_secs(5));
            protocol::remove_discovery_if_owned(&self.data_dir, self.pid);
            let discovery_gone_or_ours = match protocol::read_discovery(&self.data_dir) {
                None => true,
                Some(record) => record.pid == self.pid && record.host_epoch == self.host_epoch,
            };
            if discovery_gone_or_ours {
                sweep_spill_dir(&self.data_dir);
            }
        });
    }

    fn wait_for_owned_chat_processes(
        &self,
        sessions: &[Arc<SessionHost>],
        worker_tabs: &[String],
        timeout: Duration,
    ) {
        let deadline = Instant::now() + timeout;
        loop {
            let mut any_live = sessions.iter().any(|session| session.is_live());
            if !any_live {
                for tab_id in worker_tabs {
                    if crate::chat_process::is_running(tab_id) {
                        any_live = true;
                        break;
                    }
                }
            }
            if !any_live || Instant::now() >= deadline {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    pub(super) fn mark_discovery_draining(&self) {
        let Some(mut record) = protocol::read_discovery(&self.data_dir) else {
            return;
        };
        if record.pid != self.pid || record.draining {
            return;
        }
        record.draining = true;
        if let Err(error) = protocol::write_discovery(&self.data_dir, &record) {
            crate::log::log(
                "agent-host",
                "could not mark discovery as draining",
                Some(&error),
            );
        }
    }
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// `OrchestrationService::shutdown` sends only one 200 ms wake-up connect to its
/// HTTP accept loop before blocking on `join()`. Under load that single connect
/// can fail, leaving `mt-orch-http` asleep in `accept()` forever and hanging host
/// exit. Run it on a helper thread and keep nudging the loopback port until it
/// finishes (with an overall time cap so host exit never wedges indefinitely).
fn shutdown_orch_service(service: Arc<OrchestrationService>) {
    let addr: Option<SocketAddr> = service
        .base_url()
        .strip_prefix("http://")
        .unwrap_or("")
        .parse()
        .ok();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let worker_service = Arc::clone(&service);
    if thread::Builder::new()
        .name("mt-agent-orch-shutdown".into())
        .spawn(move || {
            worker_service.shutdown();
            let _ = done_tx.send(());
        })
        .is_err()
    {
        // Could not spawn a helper: make sure a wake-up sits in the backlog and
        // fall back to the direct call rather than leaking the service.
        if let Some(addr) = addr {
            let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(500));
        }
        service.shutdown();
        return;
    }

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match done_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    crate::log::log(
                        "agent-host",
                        "orchestration service shutdown did not join in time",
                        None,
                    );
                    return;
                }
                if let Some(addr) = addr {
                    if let Ok(stream) =
                        TcpStream::connect_timeout(&addr, Duration::from_millis(200))
                    {
                        drop(stream);
                    }
                }
            }
        }
    }
}

fn watchdog_loop(shared: Arc<HostShared>) {
    let mut idle_since = Instant::now();
    while !shared.shutdown.load(Ordering::SeqCst) {
        thread::sleep(shared.config.watchdog_interval);
        if shared.shutdown.load(Ordering::SeqCst) {
            break;
        }
        if let Some(record) = protocol::read_discovery(&shared.data_dir) {
            if record.pid != shared.pid || record.host_epoch != shared.host_epoch {
                crate::log::log(
                    "agent-host",
                    "discovery belongs to a newer host; exiting superseded host",
                    Some(&format!(
                        "selfPid={} selfEpoch={} recordPid={} recordEpoch={}",
                        shared.pid, shared.host_epoch, record.pid, record.host_epoch
                    )),
                );
                shared.draining.store(true, Ordering::SeqCst);
                shared.shutdown.store(true, Ordering::SeqCst);
                shared.cleanup_on_exit("superseded");
                break;
            }
            if record.draining && !shared.draining.load(Ordering::SeqCst) {
                shared.draining.store(true, Ordering::SeqCst);
            }
        }
        let (live, _active, pending) = shared.counts();
        // `has_active_work` only counts in-flight turns, pending approvals and
        // live workers/automations, not idle child processes — so once draining
        // and no turn is active we exit even with `live > 0` and close children.
        let active_work = shared.has_active_work();
        let opening = shared.opening.load(Ordering::SeqCst);
        if shared.draining.load(Ordering::SeqCst) && !active_work && opening == 0 {
            shared.shutdown.store(true, Ordering::SeqCst);
            shared.cleanup_on_exit("draining");
            break;
        }
        if !shared.draining.load(Ordering::SeqCst) && live == 0 && pending == 0 && !active_work && opening == 0 {
            if idle_since.elapsed() >= shared.config.idle_exit {
                shared.shutdown.store(true, Ordering::SeqCst);
                shared.cleanup_on_exit("idle-timeout");
                break;
            }
        } else {
            idle_since = Instant::now();
        }
    }
}

fn accept_loop(listener: TcpListener, shared: Arc<HostShared>) {
    while !shared.shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let connection_shared = Arc::clone(&shared);
                let _ = thread::Builder::new()
                    .name("mt-agent-host-conn".into())
                    .spawn(move || server_conn::handle_connection(stream, connection_shared));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL);
            }
            Err(error) => {
                crate::log::log(
                    "agent-host",
                    "loopback accept failed",
                    Some(&error.to_string()),
                );
                thread::sleep(ACCEPT_POLL);
            }
        }
    }
    shared.cleanup_on_exit("host-exit");
}

/// HTTP verb lines are rejected explicitly so a browser cross-site request or
/// DNS-rebinding probe can never be mistaken for an NDJSON client frame.
pub(super) fn is_http_method_line(line: &str) -> bool {
    let method = line.split_whitespace().next().unwrap_or("");
    matches!(
        method,
        "GET" | "POST" | "PUT" | "DELETE" | "HEAD" | "OPTIONS" | "PATCH" | "TRACE" | "CONNECT"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_flight_open_blocks_idle_exit_and_idle_state_until_completed() {
        let data_dir = std::env::temp_dir().join(format!("mt-open-work-guard-{}", random_hex(16)));
        std::fs::create_dir_all(&data_dir).unwrap();
        let host = AgentHost::start_with_config(
            &data_dir,
            AgentHostConfig {
                idle_exit: Duration::from_millis(200),
                watchdog_interval: Duration::from_millis(10),
                log_config: SessionLogConfig::default(),
                enable_orchestration: false,
                install_orchestration_global: false,
            },
        )
        .unwrap();

        let guard = host.shared.open_work_guard();
        // Hold an in-flight open well past idle_exit (3x). Without the opening
        // counter the watchdog sees zero live sessions and exits mid-open.
        thread::sleep(Duration::from_millis(700));
        assert!(
            !host.is_shutdown(),
            "host idle-exited while an OpenSession was still in flight"
        );
        assert!(!host.shared.is_idle(), "host must not report idle during an open");

        drop(guard);
        assert!(host.shared.is_idle(), "idle state returns once open completes");
        // With no sessions and the open finished, idle timeout now proceeds.
        host.wait();
        assert!(!protocol::discovery_path(&data_dir).exists());
        let _ = std::fs::remove_dir_all(&data_dir);
    }
}
