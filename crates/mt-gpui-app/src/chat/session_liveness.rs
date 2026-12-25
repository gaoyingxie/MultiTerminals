//! Backend-routed session liveness and live-session binding helpers.
//!
//! In `--agent-host` mode, worker and chat child processes live inside the
//! `mt-agent-host` process, never in the UI process's `chat_process` registry.
//! Every liveness question must therefore go through `ChatBackend` (plus its
//! `host_snapshot` for sessions this UI client has not subscribed to yet).

use mt_core::agent_host::{ChatBackend, HostSnapshot};

/// Return `true` when `tab_id` has a live process on the given backend.
///
/// - `backend.is_running` covers both local `chat_process` (in-process backend)
///   and sessions already subscribed by this remote client.
/// - For remote backends, `snapshot` (host `ListSessions`) also covers workers
///   and orchestration sessions this UI never opened directly.
pub(crate) fn tab_running_in_backend(
    backend: &dyn ChatBackend,
    snapshot: Option<&HostSnapshot>,
    tab_id: &str,
) -> bool {
    if backend.is_running(tab_id) {
        return true;
    }
    if !backend.is_remote() {
        return false;
    }
    let Some(snapshot) = snapshot else { return false };
    snapshot
        .sessions
        .get(tab_id)
        .or_else(|| snapshot.sessions.values().find(|s| s.tab_id == tab_id))
        .is_some_and(|summary| summary.live)
}

/// Stateless liveness probe for workflow step helpers that do not hold a
/// `ChatWorkspace` reference. Uses the process-wide shared backend selected by
/// `chat::init_backend` (in-process fallback only when host mode is off).
pub(crate) fn shared_backend_tab_running(tab_id: &str) -> bool {
    if tab_id.trim().is_empty() {
        return false;
    }
    let backend = super::shared_chat_backend();
    if backend.is_running(tab_id) {
        return true;
    }
    if backend.is_remote() {
        return backend
            .host_snapshot()
            .ok()
            .and_then(|snap| snap.sessions.get(tab_id).map(|s| s.live))
            .unwrap_or(false);
    }
    false
}

/// Pure resolver for the `conversation_id` a live bot thread should keep.
///
/// Never mints a new random session id for an already-running process: keeps a
/// non-empty slot binding or stored thread binding instead.
pub(crate) fn resolve_live_conversation(
    slot_conversation: Option<&str>,
    stored_conversation: &str,
) -> String {
    if let Some(slot) = slot_conversation.map(str::trim).filter(|s| !s.is_empty()) {
        return slot.to_string();
    }
    stored_conversation.trim().to_string()
}

impl super::ChatWorkspace {
    /// The effective agent-host decision this workspace was created with.
    pub fn agent_host_enabled(&self) -> bool {
        self.agent_host_enabled
    }

    /// Whether `tab_id` is currently running on this workspace's active
    /// backend (local registry in local mode; subscription table or host
    /// `ListSessions` snapshot in host mode). Never queries the UI process's
    /// `chat_process` registry directly for host workers.
    pub(crate) fn session_running_in_backend(&self, tab_id: &str) -> bool {
        tab_running_in_backend(
            self.backend.as_ref(),
            Some(&self.host_snapshot),
            tab_id,
        )
    }

    pub(crate) fn refresh_host_snapshot_if_stale(&mut self) {
        if !self.backend.is_remote() {
            return;
        }
        let stale = self
            .host_snapshot_checked_at
            .map(|at| at.elapsed() >= std::time::Duration::from_secs(2))
            .unwrap_or(true);
        if stale {
            self.refresh_host_snapshot();
        }
    }

    /// Attach UI state to an already-running remote worker/session via
    /// `attach_hot` (pure attach on the host) instead of `open`. Host `open`
    /// replaces any session whose launch spec differs from the running one, so
    /// using `attach_hot` here guarantees a live worker is never killed and
    /// respawned just because the UI opened its thread.
    ///
    /// Returns `true` when hot attach was started (transcript/base state is
    /// restored by `apply_base_state` + replay, so caller must skip local disk
    /// history restore).
    pub(crate) fn try_attach_live_remote_slot(&mut self, index: usize, cx: &mut gpui::Context<super::ChatWorkspace>) -> bool {
        if !self.backend.is_remote() {
            return false;
        }
        self.refresh_host_snapshot_if_stale();
        let tab_id = self.sessions[index].state.tab_id.clone();
        let Some(summary) = self
            .host_snapshot
            .sessions
            .get(&tab_id)
            .filter(|s| s.live)
            .cloned()
        else {
            return false;
        };
        let plan = super::hot_checkpoint::plan_recovery(
            &self.hot_data_dir,
            self.host_snapshot.host_epoch,
            &summary,
        );
        if plan.level == super::hot_checkpoint::HotRecoveryLevel::Level4Cold {
            return false;
        }
        let agent = self.sessions[index].state.agent;
        let conversation_id = self.sessions[index].state.conversation_id.clone();
        {
            let slot = &mut self.sessions[index];
            slot.deferred_restore = false;
            slot.state.archived = false;
            super::hot_checkpoint::apply_base_state(
                &mut slot.state,
                agent,
                &plan,
                conversation_id.as_deref(),
            );
            // `apply_base_state` for Level1/2 applies checkpoint contents; make
            // sure the binding conversation id stays the authoritative one.
            if let Some(conv) = conversation_id.filter(|c| !c.trim().is_empty()) {
                slot.state.conversation_id = Some(conv);
            }
            slot.last_applied_seq = plan.attach_after_seq;
            slot.host_epoch = plan.host_epoch;
            slot.instance_id = Some(plan.summary.instance_id.clone());
            slot.hot_live = true;
            slot.pid = Some(plan.summary.pid);
            slot.opening = true;
        }
        self.sync_session(index, cx);
        self.spawn_hot_attach(index, plan.attach_after_seq, cx);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::agent_host::{HotAttachInfo, LiveSessionSummary};
    use mt_core::chat_process::{
        ChatEventSink, ChatProcessInfo, ChatProcessSpec, ChatProcessStatus, ChatProcessSummary,
    };
    use std::collections::HashSet;

    struct MockBackend {
        remote: bool,
        subscribed_running: HashSet<String>,
    }

    impl ChatBackend for MockBackend {
        fn open(&self, _spec: ChatProcessSpec, _sink: ChatEventSink) -> Result<ChatProcessInfo, String> {
            Err("not used".into())
        }
        fn send(&self, _tab_id: &str, _line: &str) -> Result<(), String> { Ok(()) }
        fn send_prompt(&self, _tab_id: &str, _agent: &str, _text: &str) -> Result<(), String> { Ok(()) }
        fn close(&self, _tab_id: &str, _reason: &str) -> Result<(), String> { Ok(()) }
        fn is_running(&self, tab_id: &str) -> bool { self.subscribed_running.contains(tab_id) }
        fn status(&self, _tab_id: &str) -> Option<ChatProcessStatus> { None }
        fn list(&self) -> Vec<ChatProcessSummary> { Vec::new() }
        fn shutdown_all(&self) {}
        fn is_remote(&self) -> bool { self.remote }
        fn attach_hot(&self, _t: &str, _s: u64, _sink: ChatEventSink) -> Result<HotAttachInfo, String> {
            Err("not used".into())
        }
    }

    #[test]
    fn local_backend_ignores_host_snapshot() {
        let backend = MockBackend { remote: false, subscribed_running: HashSet::new() };
        let mut snapshot = HostSnapshot::default();
        snapshot.sessions.insert("w1".into(), LiveSessionSummary {
            tab_id: "w1".into(), live: true, ..LiveSessionSummary::default()
        });
        assert!(!tab_running_in_backend(&backend, Some(&snapshot), "w1"));
        assert!(!tab_running_in_backend(&backend, None, "w1"));
    }

    #[test]
    fn remote_backend_sees_orchestration_worker_from_host_snapshot() {
        // Worker was spawned by orchestration inside the host, so the UI's
        // RemoteChatBackend subscription table does not know it yet.
        let backend = MockBackend { remote: true, subscribed_running: HashSet::new() };
        let mut snapshot = HostSnapshot::default();
        snapshot.sessions.insert("worker-tab-1".into(), LiveSessionSummary {
            tab_id: "worker-tab-1".into(), live: true, pid: 4321, ..LiveSessionSummary::default()
        });
        assert!(tab_running_in_backend(&backend, Some(&snapshot), "worker-tab-1"));

        // Once subscribed locally (e.g. after open/attach), is_running suffices.
        let subscribed = MockBackend {
            remote: true,
            subscribed_running: HashSet::from(["worker-tab-2".to_string()]),
        };
        assert!(tab_running_in_backend(&subscribed, None, "worker-tab-2"));
    }

    #[test]
    fn remote_snapshot_dead_session_is_not_live() {
        let backend = MockBackend { remote: true, subscribed_running: HashSet::new() };
        let mut snapshot = HostSnapshot::default();
        snapshot.sessions.insert("dead".into(), LiveSessionSummary {
            tab_id: "dead".into(), live: false, ..LiveSessionSummary::default()
        });
        assert!(!tab_running_in_backend(&backend, Some(&snapshot), "dead"));
    }

    #[test]
    fn resolve_live_conversation_prefers_existing_non_empty_bindings() {
        assert_eq!(resolve_live_conversation(Some(" slot-s "), "stored-s"), "slot-s");
        assert_eq!(resolve_live_conversation(Some("  "), "stored-s"), "stored-s");
        assert_eq!(resolve_live_conversation(None, "  stored-s "), "stored-s");
        assert_eq!(resolve_live_conversation(None, "  "), "");
    }
}
