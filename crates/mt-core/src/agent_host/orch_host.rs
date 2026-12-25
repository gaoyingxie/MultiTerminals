//! Orchestration control-plane runtime hosted inside `--agent-host`.
//!
//! Workers spawn through the host's in-process `chat_process` registry, so they
//! (and their `MT_ORCH_URL`) survive UI restarts. Active worker ids are mirrored
//! into `HostShared` for the watchdog and for `recovery.rs` via `live_work()`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use serde_json::Value;

use crate::chat_process;
use crate::orchestration::{
    discover_models, CircuitBreakerSnapshot, LaunchContext, OrchEvent, OrchRuntime,
    OrchestrationService, ParentSessionState, WorkerLaunch, WorkerRecord,
};
use crate::state_file::load_state_from;

use super::server::HostShared;

pub(super) struct HostOrchRuntime {
    data_dir: PathBuf,
    shared: Weak<HostShared>,
}

impl HostOrchRuntime {
    fn workspace_state(&self) -> crate::types::PersistedState {
        load_state_from(&self.data_dir.join("workspace.json")).state
    }

    fn update_live_worker(&self, worker: &WorkerRecord) {
        let Some(shared) = self.shared.upgrade() else {
            return;
        };
        if worker.status.is_active() {
            shared.register_live_worker(&worker.id, &worker.tab_id);
        } else {
            shared.unregister_worker_tab(&worker.tab_id);
        }
    }
}

impl OrchRuntime for HostOrchRuntime {
    fn allowed_project_roots(&self) -> Vec<PathBuf> {
        self.workspace_state()
            .projects
            .into_iter()
            .filter(|project| !project.path.trim().is_empty())
            .map(|project| PathBuf::from(project.path))
            .collect()
    }

    fn default_cwd_for_session(&self, session_id: &str) -> Option<PathBuf> {
        if let Some(cwd) = chat_process::cwd_for_session(session_id) {
            return Some(PathBuf::from(cwd));
        }
        self.workspace_state()
            .sessions
            .into_iter()
            .find(|session| {
                session.id == session_id || session.conversation_id.as_deref() == Some(session_id)
            })
            .filter(|session| !session.cwd.trim().is_empty())
            .map(|session| PathBuf::from(session.cwd))
    }

    fn default_agent_for_session(&self, session_id: &str) -> Option<String> {
        chat_process::agent_for_session(session_id)
    }

    fn parent_session_state(&self, parent_session_id: &str) -> ParentSessionState {
        chat_process::parent_session_state(parent_session_id)
    }

    fn spawn_worker_process(&self, launch: &WorkerLaunch) -> Result<(), String> {
        let spec = crate::orchestration::build_worker_spec(launch)?;
        let shared = self.shared.upgrade();
        let _open_work = shared.as_ref().map(|s| s.open_work_guard());
        chat_process::open_headless_validated(
            spec,
            LaunchContext::worker(&launch.session_id, &launch.worker_id),
        )?;
        if let Some(shared) = shared {
            shared.register_live_worker(&launch.worker_id, &launch.tab_id);
        }
        Ok(())
    }

    fn send_prompt(&self, tab_id: &str, agent: &str, text: &str) -> Result<(), String> {
        chat_process::send_prompt(tab_id, agent, text)
    }

    fn stop_worker_process(&self, tab_id: &str, reason: &str) {
        if let Err(error) = chat_process::close_and_wait(tab_id, reason) {
            crate::log::log(
                "orch",
                "failed to close worker process",
                Some(&format!("tab={tab_id} err={error}")),
            );
        }
        if let Some(shared) = self.shared.upgrade() {
            shared.unregister_worker_tab(tab_id);
        }
    }

    fn list_models(&self, agent: Option<&str>) -> Value {
        discover_models(agent)
    }

    fn emit_event(&self, event: OrchEvent) {
        match &event {
            OrchEvent::WorkerSpawned { worker }
            | OrchEvent::WorkerUpdated { worker }
            | OrchEvent::WorkerAsked { worker }
            | OrchEvent::WorkerDone { worker }
            | OrchEvent::WorkerStopped { worker } => self.update_live_worker(worker),
            OrchEvent::CircuitBreakerChanged { .. } | OrchEvent::TasksChanged { .. } => {}
            OrchEvent::ParentWoken { .. } | OrchEvent::ParentNotice { .. } => {}
        }
        let label = match &event {
            OrchEvent::WorkerSpawned { worker } => format!("spawned {}", worker.id),
            OrchEvent::WorkerUpdated { worker } => format!("updated {}", worker.id),
            OrchEvent::WorkerAsked { worker } => format!("asked {}", worker.id),
            OrchEvent::WorkerDone { worker } => format!("done {}", worker.id),
            OrchEvent::WorkerStopped { worker } => format!("stopped {}", worker.id),
            OrchEvent::ParentWoken { parent_session_id, item_count } => {
                format!("woke parent={parent_session_id} items={item_count}")
            }
            OrchEvent::ParentNotice { parent_session_id, items, .. } => {
                format!("parent notice parent={parent_session_id} items={}", items.len())
            }
            OrchEvent::CircuitBreakerChanged { parent_session_id, failures, open } => {
                format!("circuit breaker parent={parent_session_id} failures={failures} open={open}")
            }
            OrchEvent::TasksChanged { parent_session_id, run_id } => {
                format!("tasks changed parent={parent_session_id} run={run_id}")
            }
        };
        crate::log::log("orch", &label, None);
        crate::orchestration_bot_sync::sync_event(&event);
        if !matches!(&event, OrchEvent::ParentWoken { .. }) {
            if let Some(shared) = self.shared.upgrade() {
                shared.broadcast_orch_event(&event);
            }
        }
    }
}

/// Start the host-owned orchestration service for `shared.data_dir`.
pub(super) fn start_for_host(shared: &Arc<HostShared>) -> Result<Arc<OrchestrationService>, String> {
    let runtime = Arc::new(HostOrchRuntime {
        data_dir: shared.data_dir.clone(),
        shared: Arc::downgrade(shared),
    });
    OrchestrationService::start(&shared.data_dir, runtime)
}

pub(super) fn _unused_worker_path_bridge(_: &Path, _: &CircuitBreakerSnapshot) {}
