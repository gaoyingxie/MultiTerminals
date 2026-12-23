//! Strongly typed host events and the sink abstraction replacing `tauri::AppHandle::emit`.
//!
//! The Tauri shell installs a `TauriEventSink` that forwards each variant to
//! `app.emit(<wire name>, payload)`; the GPUI shell installs a sink that wakes
//! the entity owning the affected surface. The wire names and payload shapes
//! below match what the renderer received from the Tauri shell.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::{Project, PtyExitEvent};

/// Payload for `plugin:event`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginEventPayload {
    pub plugin_id: String,
    pub event: String,
    pub payload: Value,
}

/// Payload for `orch:parentNotice`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParentNoticePayload {
    pub parent_session_id: String,
    /// `WakeItem` records, kept as JSON until orchestration itself is extracted.
    pub items: Vec<Value>,
    pub formatted_prompt: String,
}

/// Payload for `orch:circuitBreaker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CircuitBreakerPayload {
    pub parent_session_id: String,
    pub failures: u32,
    pub open: bool,
}

/// Payload for `orch:tasksChanged`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TasksChangedPayload {
    pub parent_session_id: String,
    pub run_id: String,
}

/// Which state transition an `orch:workerChanged` payload describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OrchWorkerChange {
    WorkerSpawned,
    WorkerUpdated,
    WorkerAsked,
    WorkerDone,
    WorkerStopped,
}

/// The ten host events the Tauri shell emits (spec §3.2).
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "name", rename_all = "camelCase")]
pub enum HostEvent {
    PtyExit(PtyExitEvent),
    /// `None` means a previous save failure has recovered.
    StateError(Option<String>),
    GitProject(Project),
    NotifyActivated(String),
    OrchWorkerChanged {
        change: OrchWorkerChange,
        /// Serialized `WorkerRecord`.
        worker: Value,
    },
    OrchParentNotice(ParentNoticePayload),
    OrchCircuitBreaker(CircuitBreakerPayload),
    OrchTasksChanged(TasksChangedPayload),
    PluginEvent(PluginEventPayload),
    CloseRequested,
}

impl HostEvent {
    /// The Tauri event name this variant corresponds to (`<domain>:<action>`).
    pub fn wire_name(&self) -> &'static str {
        match self {
            HostEvent::PtyExit(_) => "pty:exit",
            HostEvent::StateError(_) => "state:error",
            HostEvent::GitProject(_) => "projects:gitProject",
            HostEvent::NotifyActivated(_) => "notify:activated",
            HostEvent::OrchWorkerChanged { .. } => "orch:workerChanged",
            HostEvent::OrchParentNotice(_) => "orch:parentNotice",
            HostEvent::OrchCircuitBreaker(_) => "orch:circuitBreaker",
            HostEvent::OrchTasksChanged(_) => "orch:tasksChanged",
            HostEvent::PluginEvent(_) => "plugin:event",
            HostEvent::CloseRequested => "app:close-requested",
        }
    }
}

/// Side-effect boundary for host event delivery.
pub trait EventSink: Send + Sync + 'static {
    fn emit(&self, event: HostEvent);
}

/// Sink that drops every event (tests and headless runs).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopEventSink;

impl EventSink for NoopEventSink {
    fn emit(&self, _event: HostEvent) {}
}

/// Fan-out sink built on `tokio::sync::broadcast`.
///
/// A sender with no receivers is not an error: events are best-effort UI
/// notifications, and a shell that has not subscribed yet must not break the
/// producer.
#[derive(Debug, Clone)]
pub struct BroadcastEventSink {
    sender: tokio::sync::broadcast::Sender<HostEvent>,
}

impl BroadcastEventSink {
    pub fn new(capacity: usize) -> Self {
        let (sender, _) = tokio::sync::broadcast::channel(capacity.max(1));
        Self { sender }
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<HostEvent> {
        self.sender.subscribe()
    }

    pub fn sender(&self) -> tokio::sync::broadcast::Sender<HostEvent> {
        self.sender.clone()
    }
}

impl Default for BroadcastEventSink {
    fn default() -> Self {
        Self::new(256)
    }
}

impl EventSink for BroadcastEventSink {
    fn emit(&self, event: HostEvent) {
        let _ = self.sender.send(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_names_match_the_tauri_events() {
        assert_eq!(
            HostEvent::CloseRequested.wire_name(),
            "app:close-requested"
        );
        assert_eq!(
            HostEvent::NotifyActivated("s1".into()).wire_name(),
            "notify:activated"
        );
        assert_eq!(
            HostEvent::StateError(None).wire_name(),
            "state:error"
        );
    }

    #[test]
    fn broadcast_sink_fans_out_to_subscribers() {
        let sink = BroadcastEventSink::new(4);
        let mut rx = sink.subscribe();
        sink.emit(HostEvent::CloseRequested);
        let got = rx.try_recv().expect("event delivered");
        assert!(matches!(got, HostEvent::CloseRequested));
        // Emitting with no subscribers must not panic or fail.
        let orphan = BroadcastEventSink::new(1);
        orphan.emit(HostEvent::CloseRequested);
    }
}
