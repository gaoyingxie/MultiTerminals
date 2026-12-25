//! Background chat host seam (`--agent-host`, Plan A).
//!
//! Enabled by default; `MT_AGENT_HOST=0` forces the in-process backend back.
pub mod client;
pub mod protocol;
mod protocol_mutex;
mod remote_client;
mod remote_connect;
mod remote_events;
mod remote_types;
pub mod runtime;
pub mod server;
mod server_conn;
mod server_ops;
mod server_orch_ops;
pub mod session_buf;
mod session_buf_types;
pub mod session_host;
mod automation_remote;
mod orch_host;
mod live_query;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use crate::chat_process::{
    ChatEventSink, ChatProcessInfo, ChatProcessSpec, ChatProcessStatus, ChatProcessSummary,
    PromptImage,
};
use crate::lock::LockOrRecover;

pub use client::{AgentHostClient, RemoteChatBackend};
pub use protocol::{
    ClientRole, DiscoveryRecord, LaunchEnvelope, Request, Response, SingleTurnRunContext,
    PROTOCOL_VERSION,
};
pub use runtime::AgentHostRuntime;
pub use server::{AgentHost, AgentHostConfig};
pub use session_buf::{PreSpawnWatermark, SessionItem, SessionLogConfig};

pub const AGENT_HOST_FLAG: &str = "--agent-host";
pub const MT_AGENT_HOST_ENV: &str = "MT_AGENT_HOST";

/// Summary of one live session reported by `list_sessions`.
#[derive(Debug, Clone, Default)]
pub struct LiveSessionSummary {
    pub tab_id: String,
    pub instance_id: String,
    pub pid: u32,
    pub live: bool,
    pub working: bool,
    pub latest_seq: u64,
    pub oldest_available_seq: u64,
    pub pending_approval_seq: Option<u64>,
    pub pending_approval_record: Option<Value>,
    pub pre_spawn_watermark: Option<PreSpawnWatermark>,
    pub model: Option<String>,
    pub permission: Option<String>,
}

/// One startup snapshot of the background host and its sessions.
#[derive(Debug, Clone, Default)]
pub struct HostSnapshot {
    pub host_epoch: u64,
    pub draining: bool,
    pub sessions: HashMap<String, LiveSessionSummary>,
}

/// Result of a hot `attach(after_seq)` request on a surviving remote session.
#[derive(Debug, Clone, Default)]
pub struct HotAttachInfo {
    pub instance_id: String,
    pub latest_seq: u64,
    pub oldest_available_seq: u64,
    pub overflow: bool,
    pub pending_approval_seq: Option<u64>,
    pub pending_approval_record: Option<Value>,
    pub pre_spawn_watermark: Option<PreSpawnWatermark>,
    pub running: bool,
    pub working: bool,
    pub pid: u32,
    pub model: Option<String>,
    pub permission: Option<String>,
}

/// Backend seam covering the existing `chat_process` call surface. The default
/// implementation delegates to `chat_process` with zero behavioural change.
pub trait ChatBackend: Send + Sync {
    fn open(
        &self,
        spec: ChatProcessSpec,
        on_event: ChatEventSink,
    ) -> Result<ChatProcessInfo, String>;
    fn send(&self, tab_id: &str, line: &str) -> Result<(), String>;
    fn send_prompt(&self, tab_id: &str, agent: &str, text: &str) -> Result<(), String>;
    fn close(&self, tab_id: &str, reason: &str) -> Result<(), String>;
    fn is_running(&self, tab_id: &str) -> bool;
    fn status(&self, tab_id: &str) -> Option<ChatProcessStatus>;
    fn list(&self) -> Vec<ChatProcessSummary>;
    fn shutdown_all(&self);

    fn send_prompt_with_images(
        &self,
        tab_id: &str,
        agent: &str,
        text: &str,
        images: &[PromptImage],
    ) -> Result<(), String> {
        if images.is_empty() {
            self.send_prompt(tab_id, agent, text)
        } else {
            Err("image prompts require the agent host backend".into())
        }
    }

    fn close_if_pid(
        &self,
        tab_id: &str,
        _expected_pid: Option<u32>,
        reason: &str,
    ) -> Result<(), String> {
        self.close(tab_id, reason)
    }

    fn is_remote(&self) -> bool {
        false
    }

    fn host_snapshot(&self) -> Result<HostSnapshot, String> {
        Ok(HostSnapshot::default())
    }

    fn attach_hot(
        &self,
        _tab_id: &str,
        _after_seq: u64,
        _on_event: ChatEventSink,
    ) -> Result<HotAttachInfo, String> {
        Err("hot attach is only available on the remote agent host backend".into())
    }

    fn session_last_seq(&self, _tab_id: &str) -> Option<u64> {
        None
    }

    fn host_epoch(&self) -> u64 {
        0
    }

    fn session_instance_id(&self, _tab_id: &str) -> Option<String> {
        None
    }

    /// Stop reconnecting and close the IPC connection without ending host sessions.
    fn disconnect(&self) {}
}

/// Chooses `RemoteChatBackend` when opted in and falls back to the in-process
/// backend for an individual tab (without splitting later calls for that tab
/// across two backends) when opening through the host fails.
pub struct ChatBackendRouter {
    remote: Option<Arc<RemoteChatBackend>>,
    in_process: Arc<dyn ChatBackend>,
    remote_active: AtomicBool,
    /// Tabs whose process currently lives in `in_process` after a per-tab fallback.
    local_tabs: Mutex<HashSet<String>>,
    /// Last successful `ListSessions` snapshot, used when the host is temporarily unreachable.
    last_host_snapshot: Mutex<Option<HostSnapshot>>,
}

impl ChatBackendRouter {
    pub fn new(enabled: bool) -> Self {
        Self::with_data_dir(enabled, mt_host::paths::user_data_dir())
    }

    pub fn with_data_dir(enabled: bool, data_dir: PathBuf) -> Self {
        let remote = enabled.then(|| Arc::new(RemoteChatBackend::new(data_dir)));
        let remote_active = AtomicBool::new(remote.is_some());
        Self {
            remote,
            in_process: Arc::new(crate::chat_process::InProcessChatBackend),
            remote_active,
            local_tabs: Mutex::new(HashSet::new()),
            last_host_snapshot: Mutex::new(None),
        }
    }

    pub fn using_remote(&self) -> bool {
        self.remote.is_some() && self.remote_active.load(Ordering::SeqCst)
    }

    fn active_remote(&self) -> Option<&Arc<RemoteChatBackend>> {
        self.using_remote().then(|| self.remote.as_ref()).flatten()
    }

    fn disable_remote(&self, operation: &str, error: &str) {
        if self.remote.is_some() && self.remote_active.swap(false, Ordering::SeqCst) {
            crate::log::log(
                "agent-host",
                "falling back to the in-process chat backend",
                Some(&format!("op={operation} error={error}")),
            );
        }
    }

    fn is_local_tab(&self, tab_id: &str) -> bool {
        self.local_tabs.lock_or_recover().contains(tab_id)
    }

    fn tab_backend(&self, tab_id: &str) -> &dyn ChatBackend {
        if self.is_local_tab(tab_id) {
            return self.in_process.as_ref();
        }
        match self.active_remote() {
            Some(remote) => remote.as_ref(),
            None => self.in_process.as_ref(),
        }
    }

    fn open_local(&self, spec: ChatProcessSpec, on_event: ChatEventSink) -> Result<ChatProcessInfo, String> {
        let tab_id = spec.tab_id.clone();
        let result = self.in_process.open(spec, on_event);
        if result.is_ok() {
            self.local_tabs.lock_or_recover().insert(tab_id);
        }
        result
    }
}

fn is_global_remote_error(error: &str) -> bool {
    error.to_ascii_lowercase().contains("incompatible protocol")
}

impl ChatBackend for ChatBackendRouter {
    fn open(
        &self,
        spec: ChatProcessSpec,
        on_event: ChatEventSink,
    ) -> Result<ChatProcessInfo, String> {
        if let Some(remote) = self.active_remote() {
            match remote.open(spec.clone(), Arc::clone(&on_event)) {
                Ok(info) => {
                    if self.local_tabs.lock_or_recover().remove(&spec.tab_id) {
                        let _ = self.in_process.close(&spec.tab_id, "switched-to-host");
                    }
                    return Ok(info);
                }
                Err(error) => {
                    // OpenSession may have succeeded on the host even though a
                    // follow-up call failed: close the remote tab before opening
                    // locally so two processes never write the same conversation.
                    remote.close_bounded(&spec.tab_id, "fallback-cleanup", Duration::from_secs(3));
                    if is_global_remote_error(&error) {
                        self.disable_remote("open", &error);
                    } else {
                        crate::log::log(
                            "agent-host",
                            "remote open failed for tab; falling back locally for this tab only",
                            Some(&format!("tab={} error={error}", spec.tab_id)),
                        );
                    }
                    return self.open_local(spec, on_event);
                }
            }
        }
        self.open_local(spec, on_event)
    }

    fn send(&self, tab_id: &str, line: &str) -> Result<(), String> {
        self.tab_backend(tab_id).send(tab_id, line)
    }

    fn send_prompt(&self, tab_id: &str, agent: &str, text: &str) -> Result<(), String> {
        self.tab_backend(tab_id).send_prompt(tab_id, agent, text)
    }

    fn send_prompt_with_images(
        &self,
        tab_id: &str,
        agent: &str,
        text: &str,
        images: &[PromptImage],
    ) -> Result<(), String> {
        self.tab_backend(tab_id)
            .send_prompt_with_images(tab_id, agent, text, images)
    }

    fn close(&self, tab_id: &str, reason: &str) -> Result<(), String> {
        let result = self.tab_backend(tab_id).close(tab_id, reason);
        self.local_tabs.lock_or_recover().remove(tab_id);
        result
    }

    fn close_if_pid(
        &self,
        tab_id: &str,
        expected_pid: Option<u32>,
        reason: &str,
    ) -> Result<(), String> {
        let result = self.tab_backend(tab_id).close_if_pid(tab_id, expected_pid, reason);
        self.local_tabs.lock_or_recover().remove(tab_id);
        result
    }

    fn is_running(&self, tab_id: &str) -> bool {
        self.tab_backend(tab_id).is_running(tab_id)
    }

    fn status(&self, tab_id: &str) -> Option<ChatProcessStatus> {
        self.tab_backend(tab_id).status(tab_id)
    }

    fn list(&self) -> Vec<ChatProcessSummary> {
        let Some(remote) = self.active_remote() else {
            return self.in_process.list();
        };
        let local_tabs = self.local_tabs.lock_or_recover();
        let mut out: Vec<ChatProcessSummary> = remote
            .list()
            .into_iter()
            .filter(|summary| !local_tabs.contains(&summary.tab_id))
            .collect();
        for summary in self.in_process.list() {
            if local_tabs.contains(&summary.tab_id) {
                out.push(summary);
            }
        }
        out
    }

    fn shutdown_all(&self) {
        if let Some(remote) = self.remote.as_ref() {
            remote.shutdown_all();
        }
        self.in_process.shutdown_all();
    }

    fn is_remote(&self) -> bool {
        self.using_remote()
    }

    fn host_snapshot(&self) -> Result<HostSnapshot, String> {
        let Some(remote) = self.active_remote() else {
            return Ok(HostSnapshot::default());
        };
        let mut last_error = String::new();
        for attempt in 0..2 {
            match remote.host_snapshot() {
                Ok(mut snapshot) => {
                    let local_tabs = self.local_tabs.lock_or_recover();
                    snapshot.sessions.retain(|tab_id, _| !local_tabs.contains(tab_id));
                    *self.last_host_snapshot.lock_or_recover() = Some(snapshot.clone());
                    return Ok(snapshot);
                }
                Err(error) => {
                    last_error = error;
                    if attempt == 0 {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        }
        if is_global_remote_error(&last_error) {
            self.disable_remote("list_sessions", &last_error);
        }
        let cached = self.last_host_snapshot.lock_or_recover().clone();
        if let Some(mut snapshot) = cached {
            let local_tabs = self.local_tabs.lock_or_recover();
            snapshot.sessions.retain(|tab_id, _| !local_tabs.contains(tab_id));
            crate::log::log(
                "agent-host",
                "list_sessions failed; returning last known host snapshot",
                Some(&last_error),
            );
            return Ok(snapshot);
        }
        Err(format!("agent host list_sessions failed: {last_error}"))
    }

    fn attach_hot(
        &self,
        tab_id: &str,
        after_seq: u64,
        on_event: ChatEventSink,
    ) -> Result<HotAttachInfo, String> {
        if self.is_local_tab(tab_id) {
            return Err("tab is running in-process".into());
        }
        let Some(remote) = self.active_remote() else {
            return Err("agent host backend is not active".into());
        };
        remote.attach_hot(tab_id, after_seq, on_event)
    }

    fn session_last_seq(&self, tab_id: &str) -> Option<u64> {
        if self.is_local_tab(tab_id) {
            return None;
        }
        self.active_remote()
            .and_then(|remote| remote.session_last_seq(tab_id))
    }
    fn host_epoch(&self) -> u64 {
        self.active_remote()
            .map(|remote| remote.host_epoch())
            .unwrap_or(0)
    }

    fn session_instance_id(&self, tab_id: &str) -> Option<String> {
        if self.is_local_tab(tab_id) {
            return None;
        }
        self.active_remote()
            .and_then(|remote| remote.session_instance_id(tab_id))
    }

    fn disconnect(&self) {
        if let Some(remote) = self.remote.as_ref() {
            remote.disconnect();
        }
    }
}

fn env_flag(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1"))
}

pub(super) fn flag_env_enabled(name: &str) -> bool {
    let value = std::env::var(name).ok();
    env_flag(value.as_deref())
}

/// `MT_AGENT_HOST=1` gates the remote backend through the environment override.
pub fn agent_host_enabled() -> bool {
    let value = std::env::var(MT_AGENT_HOST_ENV).ok();
    agent_host_enabled_from(value.as_deref())
}

fn agent_host_enabled_from(value: Option<&str>) -> bool {
    env_flag(value)
}

/// Combined launch decision: `MT_AGENT_HOST=1` forces on, `=0` forces off,
/// otherwise the persisted `Settings.chat_agent_host` decides (default on).
/// Smoke/headless launches only use the host when explicitly forced via env.
pub fn agent_host_requested_for_launch(smoke: bool, headless: bool, settings_enabled: bool) -> bool {
    let value = std::env::var(MT_AGENT_HOST_ENV).ok();
    agent_host_requested_for_launch_from(smoke, headless, settings_enabled, value.as_deref())
}

fn agent_host_requested_for_launch_from(
    smoke: bool,
    headless: bool,
    settings_enabled: bool,
    env: Option<&str>,
) -> bool {
    if smoke || headless {
        return env.map(str::trim) == Some("1");
    }
    agent_host_requested_from(settings_enabled, env)
}
pub fn agent_host_requested(settings_enabled: bool) -> bool {
    let value = std::env::var(MT_AGENT_HOST_ENV).ok();
    agent_host_requested_from(settings_enabled, value.as_deref())
}

fn agent_host_requested_from(settings_enabled: bool, env: Option<&str>) -> bool {
    match env.map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => settings_enabled,
    }
}

/// The backend selected for this process: the remote host client when opted in,
/// otherwise the default zero-overhead in-process implementation.
pub fn chat_backend() -> Arc<dyn ChatBackend> {
    chat_backend_for(agent_host_enabled())
}

pub fn chat_backend_for(enabled: bool) -> Arc<dyn ChatBackend> {
    if enabled {
        Arc::new(RemoteChatBackend::new(mt_host::paths::user_data_dir()))
    } else {
        Arc::new(crate::chat_process::InProcessChatBackend)
    }
}

pub(super) fn parse_data_dir(args: &[String]) -> Result<PathBuf, String> {
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if let Some(value) = arg.strip_prefix("--data-dir=") {
            if value.trim().is_empty() {
                return Err("--data-dir requires a path".to_string());
            }
            return Ok(PathBuf::from(value));
        }
        if arg == "--data-dir" {
            let value = args
                .get(index + 1)
                .ok_or_else(|| "--data-dir requires a path".to_string())?;
            if value.starts_with("--") {
                return Err("--data-dir requires a path".to_string());
            }
            return Ok(PathBuf::from(value));
        }
        index += 1;
    }
    Ok(mt_host::paths::user_data_dir())
}

/// Entry point for `multiterminals.exe --agent-host`; returns the process exit
/// code without initializing GPUI, D3D11 or DirectWrite.
pub fn run_from_args(args: &[String]) -> i32 {
    let data_dir = match parse_data_dir(args) {
        Ok(dir) => dir,
        Err(error) => {
            crate::log::log("agent-host", "invalid --agent-host arguments", Some(&error));
            return 70;
        }
    };
    let config = AgentHostConfig {
        enable_orchestration: true,
        install_orchestration_global: true,
        ..AgentHostConfig::default()
    };
    match AgentHost::start_with_config(&data_dir, config) {
        Ok(host) => {
            crate::log::log(
                "agent-host",
                "agent host listening",
                Some(&format!("addr={} pid={}", host.addr(), std::process::id())),
            );
            host.wait();
            0
        }
        Err(error) => {
            crate::log::log("agent-host", "could not start the agent host", Some(&error));
            70
        }
    }
}

pub use live_query::{
    launch_active, live_work, remote_close_session, remote_parent_session_state,
    remote_send_prompt, run_single_turn_on_host, set_launch_active, shutdown_host,
};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod chaos_mock_tests;
#[cfg(test)]
mod chaos_support_tests;
#[cfg(test)]
mod chaos_tests;
#[cfg(test)]
mod session_buf_tests;
#[cfg(test)]
mod nsis_overwrite_tests;
#[cfg(test)]
mod host_orchestration_tests;
#[cfg(test)]
mod lifecycle_fix_tests;
