//! Host event classification and broadcast into the GPUI shell.
//!
//! `GpuiShellBridge` in `src/chat/mod.rs` forwards every `mt_core::events::HostEvent`
//! through `emit`; this module keeps the channel and the pure mapping onto
//! UI-observable notices. `AppView` subscribes and handles every notice below,
//! including concrete plugin, workflow and bot refresh events.

use std::sync::{Arc, OnceLock};

use mt_core::events::{HostEvent, OrchWorkerChange, PluginEventPayload};
use tokio::sync::broadcast;

/// UI-level summary of a host event (PartialEq so it can ride `AppMessage`).
#[derive(Debug, Clone, PartialEq)]
pub enum HostNotice {
    /// `state:error`: `Some` is a persistent warning, `None` clears it.
    StateError(Option<String>),
    /// `pty:exit`: a daemon session exited; the per-pane status follows it.
    PtyExit { session_id: String, exit_code: i32 },
    /// `projects:gitProject`: a project's git meta changed; refresh.
    GitProject { project_id: String },
    /// `notify:activated`: a toast was clicked.
    NotifyActivated(String),
    /// `plugin:event`: plugin-specific refresh (bots/groups/workflows UI hooks).
    PluginEvent {
        plugin_id: String,
        event: String,
        payload: serde_json::Value,
    },
    /// `orch:*`: workers/tasks changed; refresh plugin/orch surfaces.
    OrchRefresh { wire: &'static str },
    /// `app:close-requested`.
    CloseRequested,
}

/// Map a typed host event onto what the shell can observe today.
pub fn classify(event: &HostEvent) -> HostNotice {
    match event {
        HostEvent::PtyExit(exit) => HostNotice::PtyExit {
            session_id: exit.id.clone(),
            exit_code: exit.exit_code,
        },
        HostEvent::StateError(message) => HostNotice::StateError(message.clone()),
        HostEvent::GitProject(project) => HostNotice::GitProject {
            project_id: project.record.id.clone(),
        },
        HostEvent::NotifyActivated(key) => HostNotice::NotifyActivated(key.clone()),
        HostEvent::OrchWorkerChanged { change, worker: _ } => HostNotice::OrchRefresh {
            wire: match change {
                OrchWorkerChange::WorkerSpawned
                | OrchWorkerChange::WorkerUpdated
                | OrchWorkerChange::WorkerAsked
                | OrchWorkerChange::WorkerDone
                | OrchWorkerChange::WorkerStopped => "orch:workerChanged",
            },
        },
        HostEvent::OrchParentNotice(_) => HostNotice::OrchRefresh {
            wire: "orch:parentNotice",
        },
        HostEvent::OrchCircuitBreaker(_) => HostNotice::OrchRefresh {
            wire: "orch:circuitBreaker",
        },
        HostEvent::OrchTasksChanged(_) => HostNotice::OrchRefresh {
            wire: "orch:tasksChanged",
        },
        HostEvent::PluginEvent(payload) => HostNotice::PluginEvent {
            plugin_id: payload.plugin_id.clone(),
            event: payload.event.clone(),
            payload: payload.payload.clone(),
        },
        HostEvent::CloseRequested => HostNotice::CloseRequested,
    }
}

/// Process-wide event channel. A receiver is only present once the shell
/// subscribes; sending without receivers is fine.
static CHANNEL: OnceLock<broadcast::Sender<HostEvent>> = OnceLock::new();

fn sender() -> &'static broadcast::Sender<HostEvent> {
    CHANNEL.get_or_init(|| broadcast::channel(256).0)
}

/// Publish one host event to the shell subscriber (called from the chat
/// worker's `GpuiShellBridge::emit` after merge).
pub fn emit(event: HostEvent) {
    let _ = sender().send(event);
}


/// Plugins emit through the host SPI (`emit_plugin_event`); the GPUI shell
/// forwards those onto the same broadcast channel as every other host event.
struct GpuiPluginEventEmitter;

impl mt_core::host_spi::PluginEventEmitter for GpuiPluginEventEmitter {
    fn emit(&self, plugin_id: &str, event: &str, payload: serde_json::Value) {
        emit(HostEvent::PluginEvent(PluginEventPayload {
            plugin_id: plugin_id.to_string(),
            event: event.to_string(),
            payload,
        }));
    }
}

/// Register the process-wide plugin event emitter. Idempotent enough to call
/// on every window construction (tests build several views in one process).
pub fn install_plugin_event_emitter() {
    mt_core::host_spi::register_plugin_event_emitter(Arc::new(GpuiPluginEventEmitter));
}
/// Subscribe the GPUI shell to host events.
pub fn subscribe() -> broadcast::Receiver<HostEvent> {
    sender().subscribe()
}

/// Build a persistent warning line for a `state:error` payload.
pub fn state_warning_text(message: &str) -> String {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        "Could not save workspace state".to_string()
    } else {
        format!("Workspace state error: {trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::events::{
        CircuitBreakerPayload, ParentNoticePayload, PluginEventPayload, TasksChangedPayload,
    };
    use mt_core::types::{Project, PtyExitEvent};

    fn exit(id: &str, code: i32) -> HostEvent {
        HostEvent::PtyExit(PtyExitEvent {
            id: id.into(),
            exit_code: code,
        })
    }

    #[test]
    fn state_error_maps_some_and_none() {
        assert_eq!(
            classify(&HostEvent::StateError(Some("disk full".into()))),
            HostNotice::StateError(Some("disk full".into()))
        );
        assert_eq!(
            classify(&HostEvent::StateError(None)),
            HostNotice::StateError(None)
        );
    }

    #[test]
    fn pty_exit_carries_session_and_code() {
        assert_eq!(
            classify(&exit("gpui-main-1", 3)),
            HostNotice::PtyExit {
                session_id: "gpui-main-1".into(),
                exit_code: 3
            }
        );
    }

    #[test]
    fn notify_activated_and_close_requested_map() {
        assert_eq!(
            classify(&HostEvent::NotifyActivated("session:s1".into())),
            HostNotice::NotifyActivated("session:s1".into())
        );
        assert_eq!(classify(&HostEvent::CloseRequested), HostNotice::CloseRequested);
    }

    #[test]
    fn plugin_event_preserves_plugin_and_event_name() {
        let event = HostEvent::PluginEvent(PluginEventPayload {
            plugin_id: "bots".into(),
            event: "changed".into(),
            payload: serde_json::json!({"reason": "thread"}),
        });
        assert_eq!(
            classify(&event),
            HostNotice::PluginEvent {
                plugin_id: "bots".into(),
                event: "changed".into(),
                payload: serde_json::json!({"reason": "thread"})
            }
        );
    }

    #[test]
    fn orch_events_map_to_generic_refresh_notices() {
        assert_eq!(
            classify(&HostEvent::OrchWorkerChanged {
                change: OrchWorkerChange::WorkerDone,
                worker: serde_json::json!({}),
            }),
            HostNotice::OrchRefresh {
                wire: "orch:workerChanged"
            }
        );
        assert_eq!(
            classify(&HostEvent::OrchParentNotice(ParentNoticePayload {
                parent_session_id: "p".into(),
                items: vec![],
                formatted_prompt: String::new(),
            })),
            HostNotice::OrchRefresh {
                wire: "orch:parentNotice"
            }
        );
        assert_eq!(
            classify(&HostEvent::OrchCircuitBreaker(CircuitBreakerPayload {
                parent_session_id: "p".into(),
                failures: 3,
                open: true,
            })),
            HostNotice::OrchRefresh {
                wire: "orch:circuitBreaker"
            }
        );
        assert_eq!(
            classify(&HostEvent::OrchTasksChanged(TasksChangedPayload {
                parent_session_id: "p".into(),
                run_id: "r".into(),
            })),
            HostNotice::OrchRefresh {
                wire: "orch:tasksChanged"
            }
        );
    }

    #[test]
    fn git_project_maps_to_project_id() {
        let project = Project {
            record: mt_core::types::ProjectRecord {
                id: "p1".into(),
                name: "Demo".into(),
                path: "C:\\demo".into(),
                workspace_id: None,
                collapsed: false,
            },
            git_pending: false,
            exists: true,
            git_ok: true,
            git_error: None,
            worktrees: vec![],
        };
        assert_eq!(
            classify(&HostEvent::GitProject(project)),
            HostNotice::GitProject {
                project_id: "p1".into()
            }
        );
    }

    #[test]
    fn broadcast_channel_delivers_classified_notices() {
        let mut rx = subscribe();
        emit(exit("s42", 0));
        let event = rx.try_recv().expect("event delivered");
        assert_eq!(
            classify(&event),
            HostNotice::PtyExit {
                session_id: "s42".into(),
                exit_code: 0
            }
        );
    }

    #[test]
    fn state_warning_text_is_readable_and_english() {
        assert_eq!(
            state_warning_text("access denied"),
            "Workspace state error: access denied"
        );
        assert_eq!(
            state_warning_text("   "),
            "Could not save workspace state"
        );
    }
}
