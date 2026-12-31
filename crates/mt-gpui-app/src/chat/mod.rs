//! GPUI chat workspace: controller, backend bridge and panels.
//!
//! The pure protocol/state machine lives in [`engine`]; this module wires it to
//! `mt-core::chat_process` off the UI thread and renders the embedded
//! `mt_gpui_chat::view::ChatView` plus the session toolbar, queue strip, MCP
//! capabilities popup, side chats and the Plan B visual preview window.

pub mod engine;
mod capabilities_popover;
pub mod parity;
pub mod session_rules;
mod resume;
pub(crate) mod hot_checkpoint;
mod session_liveness;
mod workspace_actions;
pub(crate) use workspace_actions::load_agent_models_cached;
mod workspace_events;
mod workspace_render;
pub(crate) mod workspace_sessions;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod delivery_events_tests;
#[cfg(test)]
mod hot_recovery_tests;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};

use gpui::prelude::*;
use gpui::{
    anchored, deferred, div, point, px, Anchor, AnyElement, ClickEvent, Context, Entity, FontWeight,
    Hsla, IntoElement, Render, SharedString, Subscription, Window,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::tooltip::Tooltip;
use gpui_component::{Icon, Sizable};
use gpui_kit::assets::IconName;
use mt_core::agent_host::{
    ChatBackend, ChatBackendRouter, HostSnapshot, HotAttachInfo,
};
use mt_core::chat_process::{
    ChatEventSink, ChatProcessInfo, ChatProcessSpec, ChatRpcEvent,
};
use mt_core::events::EventSink;
use mt_core::orchestration::{OrchEvent, OrchEventSink};
use mt_core::state::{App, ShellBridge, WindowMetrics};
use mt_gpui_chat::model::types::{ChatBackgroundTask, ChatImage, SubagentRun, SubagentStatus};
use mt_gpui_chat::model::task_dock::task_snapshot;
use mt_gpui_chat::view::state::{
    ApprovalAction, ChatMessage, ChatViewEvent, ComposerPickerKind, MessageStatus, Role,
};
use mt_gpui_chat::view::{ChatPersona, ChatView, ComposerControls};
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_bots::{BotHistoryEntry, BotsView};
use mt_gpui_visual::{VisualPreviewRequest, VisualTheme};
use serde_json::json;
use mt_gpui_shell::notifications::NotifyKind;
pub use session_rules::AgentKind;
use engine::{
    common_message_prefix, plan_view_diff_for_state, ChatSessionState, ChatSnapshot, Effect,
    MessageDiff, ViewDiff,
};
use session_rules::{
    new_session_id, parse_permission, resumable_conversation,
    side_spec,
};
use mt_gpui_chat::model::fork::ForkTarget;
use mt_gpui_chat::model::mcp_panel::{McpAction, RowAction};
use mt_gpui_chat::model::persist::PersistedChatSession;
use mt_gpui_chat::model::rpc::ForkMessage;
use mt_gpui_chat::model::types::{ChatPermission, ModelChoice};
use mt_gpui_chat::model::continuation::{ContinuationDialog, ContinuationMode};
use mt_gpui_chat::model::startup::build_startup_card;
use mt_gpui_chat::model::fork::{RewindFileChoice};
use mt_gpui_chat::model::journal::JournalRead;
use mt_gpui_chat::model::rewind::{invalid_choice_note as rewind_invalid_choice_note, restore_files_note, RewindDialog, RewindOutcome};
use parity::{fork_target_spec, parse_own_command, resolve_fork_point, OwnCommand};

// ----------------------------------------------------------------- backend init
static BACKEND_INIT: Once = Once::new();
/// Single effective backend decision for this process: the actual result of
/// `init_backend` (true only when remote orchestration and host SPI are bound
/// to the agent host). `ChatWorkspace`, `host_spi` hooks and `AppView` all read
/// this value so they can never disagree.
static EFFECTIVE_HOST_ACTIVE: AtomicBool = AtomicBool::new(false);
static SHARED_CHAT_BACKEND: OnceLock<Arc<dyn ChatBackend>> = OnceLock::new();

/// Shared backend handle for process-level callers that are not one specific
/// `ChatWorkspace` (workflow step sessions, stateless liveness probes).
pub(crate) fn shared_chat_backend() -> Arc<dyn ChatBackend> {
    SHARED_CHAT_BACKEND
        .get_or_init(|| Arc::new(ChatBackendRouter::new(mt_core::agent_host::launch_active())))
        .clone()
}

pub(crate) fn effective_host_active() -> bool {
    EFFECTIVE_HOST_ACTIVE.load(Ordering::SeqCst)
}

/// Single launch decision used by the UI shell: when `mode_is_live`, run
/// `init_host_backend` (`init_backend`) once and return ONLY its effective
/// result. Both `ChatWorkspace` and `AppView.agent_host_active` must be
/// constructed from this one boolean. Pure with respect to globals besides
/// the injected `init_host_backend` call.
pub(crate) fn resolve_effective_host(
    requested: bool,
    mode_is_live: bool,
    init_host_backend: impl FnOnce(bool) -> bool,
) -> bool {
    if mode_is_live {
        init_host_backend(requested)
    } else {
        false
    }
}

/// Initialize the process-wide `mt-core` services the chat workspace needs and
/// return the *effective* agent-host flag (`true` only when the remote
/// orchestration service and all `host_spi` hooks are bound to the host).
/// Subsequent calls ignore their argument and return the recorded decision.
pub fn init_backend(agent_host_active: bool) -> bool {
    BACKEND_INIT.call_once(|| {
        let data_dir = mt_core::paths::user_data_dir();
        mt_core::paste::prune();
        mt_core::chat::cleanup_stale();
        mt_core::chat_delivery::cleanup_stale();
        mt_core::chat_visuals::cleanup_stale();
        let app = Arc::new(App::load_with(Arc::new(GpuiShellBridge)));
        let effective_host = mt_core::orchestration::init_with_agent_host(
            app.clone(),
            Arc::new(GpuiOrchEvents),
            &data_dir,
            agent_host_active,
        );
        if !effective_host {
            mt_core::log::log("gpui", "agent host backend unavailable; using in-process fallback", None);
        }
        mt_core::agent_host::set_launch_active(effective_host);
        EFFECTIVE_HOST_ACTIVE.store(effective_host, Ordering::SeqCst);
        let _ = SHARED_CHAT_BACKEND.set(Arc::new(ChatBackendRouter::new(effective_host)));
        let agent_host_active = effective_host;
        mt_core::chat_process::init_host_spi();
        let close_dir = data_dir.clone();
        mt_core::host_spi::register_close_chat_session(move |session_id, reason| {
            if agent_host_active {
                if let Some(result) =
                    mt_core::agent_host::remote_close_session(&close_dir, session_id, reason)
                {
                    return result;
                }
            }
            mt_core::chat_process::close_and_wait(session_id, reason)
        });
        let state_dir = data_dir.clone();
        mt_core::host_spi::register_parent_session_state(move |session_id| {
            if agent_host_active {
                if let Some(state) =
                    mt_core::agent_host::remote_parent_session_state(&state_dir, session_id)
                {
                    return match state {
                        mt_core::orchestration::ParentSessionState::RpcIdle { tab_id, agent } => {
                            mt_core::host_spi::HostSessionState::RpcIdle { tab_id, agent }
                        }
                        mt_core::orchestration::ParentSessionState::RpcBusy { tab_id, agent } => {
                            mt_core::host_spi::HostSessionState::RpcBusy { tab_id, agent }
                        }
                        mt_core::orchestration::ParentSessionState::TerminalOrOffline => {
                            mt_core::host_spi::HostSessionState::TerminalOrOffline
                        }
                    };
                }
            }
            match mt_core::chat_process::parent_session_state(session_id) {
                mt_core::orchestration::ParentSessionState::RpcIdle { tab_id, agent } => {
                    mt_core::host_spi::HostSessionState::RpcIdle { tab_id, agent }
                }
                mt_core::orchestration::ParentSessionState::RpcBusy { tab_id, agent } => {
                    mt_core::host_spi::HostSessionState::RpcBusy { tab_id, agent }
                }
                mt_core::orchestration::ParentSessionState::TerminalOrOffline => {
                    mt_core::host_spi::HostSessionState::TerminalOrOffline
                }
            }
        });
        let send_dir = data_dir.clone();
        mt_core::host_spi::register_send_prompt(move |tab_id, agent, text| {
            if agent_host_active {
                if let Some(result) =
                    mt_core::agent_host::remote_send_prompt(&send_dir, tab_id, agent, text)
                {
                    return result;
                }
            }
            mt_core::chat_process::send_prompt(tab_id, agent, text)
        });
        let live_dir = data_dir.clone();
        mt_core::host_spi::register_live_work_provider(move || {
            if agent_host_active {
                mt_core::agent_host::live_work(&live_dir)
            } else {
                mt_core::host_spi::HostLiveWork::default()
            }
        });
        mt_core::host_spi::register_worker_host(Arc::new(GpuiWorkerHost));
        mt_core::host_spi::register_step_session_host(Arc::new(GpuiStepSessionHost { app }));
        mt_core::log::log("gpui", "chat backend initialized", None);
    });
    effective_host_active()
}

struct GpuiShellBridge;

impl EventSink for GpuiShellBridge {
    fn emit(&self, event: mt_core::events::HostEvent) {
        crate::host_events::emit(event);
    }
}

impl ShellBridge for GpuiShellBridge {
    fn send_pty_data(&self, _payload: mt_core::types::PtyDataEvent) -> bool {
        false
    }
    fn window_metrics(&self) -> Option<WindowMetrics> {
        None
    }
    fn set_window_background(&self, _hex: &str) {}
}

struct GpuiOrchEvents;

impl OrchEventSink for GpuiOrchEvents {
    fn emit(&self, event: OrchEvent) {
        use mt_core::events::{
            CircuitBreakerPayload, HostEvent, OrchWorkerChange, ParentNoticePayload,
            TasksChangedPayload,
        };
        let host = match event {
            OrchEvent::WorkerSpawned { worker } => Some(HostEvent::OrchWorkerChanged {
                change: OrchWorkerChange::WorkerSpawned,
                worker: serde_json::to_value(&worker).unwrap_or(serde_json::Value::Null),
            }),
            OrchEvent::WorkerUpdated { worker } => Some(HostEvent::OrchWorkerChanged {
                change: OrchWorkerChange::WorkerUpdated,
                worker: serde_json::to_value(&worker).unwrap_or(serde_json::Value::Null),
            }),
            OrchEvent::WorkerAsked { worker } => Some(HostEvent::OrchWorkerChanged {
                change: OrchWorkerChange::WorkerAsked,
                worker: serde_json::to_value(&worker).unwrap_or(serde_json::Value::Null),
            }),
            OrchEvent::WorkerDone { worker } => Some(HostEvent::OrchWorkerChanged {
                change: OrchWorkerChange::WorkerDone,
                worker: serde_json::to_value(&worker).unwrap_or(serde_json::Value::Null),
            }),
            OrchEvent::WorkerStopped { worker } => Some(HostEvent::OrchWorkerChanged {
                change: OrchWorkerChange::WorkerStopped,
                worker: serde_json::to_value(&worker).unwrap_or(serde_json::Value::Null),
            }),
            OrchEvent::ParentNotice {
                parent_session_id,
                items,
                formatted_prompt,
            } => Some(HostEvent::OrchParentNotice(ParentNoticePayload {
                parent_session_id,
                items: items
                    .iter()
                    .map(|item| serde_json::to_value(item).unwrap_or(serde_json::Value::Null))
                    .collect(),
                formatted_prompt,
            })),
            OrchEvent::CircuitBreakerChanged {
                parent_session_id,
                failures,
                open,
            } => Some(HostEvent::OrchCircuitBreaker(CircuitBreakerPayload {
                parent_session_id,
                failures,
                open,
            })),
            OrchEvent::TasksChanged {
                parent_session_id,
                run_id,
            } => Some(HostEvent::OrchTasksChanged(TasksChangedPayload {
                parent_session_id,
                run_id,
            })),
            OrchEvent::ParentWoken { .. } => None,
        };
        if let Some(host) = host {
            crate::host_events::emit(host);
        } else {
            mt_core::log::log("orch", "gpui parent woken", None);
        }
    }
}

struct GpuiWorkerHost;

impl mt_core::host_spi::WorkerHost for GpuiWorkerHost {
    fn list_workers(
        &self,
        parent_session_id: Option<&str>,
    ) -> Vec<mt_core::host_spi::HostWorkerRecord> {
        mt_core::orchestration::list_workers(parent_session_id)
            .into_iter()
            .map(|w| mt_core::host_spi::HostWorkerRecord {
                id: w.id,
                title: w.title,
                status: match w.status {
                    mt_core::orchestration::WorkerStatus::Running => {
                        mt_core::host_spi::HostWorkerStatus::Running
                    }
                    mt_core::orchestration::WorkerStatus::WaitingAnswer => {
                        mt_core::host_spi::HostWorkerStatus::WaitingAnswer
                    }
                    mt_core::orchestration::WorkerStatus::Completed => {
                        mt_core::host_spi::HostWorkerStatus::Completed
                    }
                    mt_core::orchestration::WorkerStatus::Failed => {
                        mt_core::host_spi::HostWorkerStatus::Failed
                    }
                    mt_core::orchestration::WorkerStatus::Cancelled => {
                        mt_core::host_spi::HostWorkerStatus::Cancelled
                    }
                    mt_core::orchestration::WorkerStatus::Interrupted => {
                        mt_core::host_spi::HostWorkerStatus::Interrupted
                    }
                },
                parent_session_id: w.parent_session_id,
                bot_item_id: w.bot_item_id,
            })
            .collect()
    }

    fn resume_worker(&self, worker_id: &str, message: Option<&str>) -> Result<(), String> {
        mt_core::orchestration::resume_worker(worker_id, message).map(|_| ())
    }
}

struct GpuiStepSessionHost {
    app: Arc<App>,
}

impl mt_core::host_spi::StepSessionHost for GpuiStepSessionHost {
    fn launch_step_session(
        &self,
        launch: &mt_core::host_spi::StepSessionLaunch,
    ) -> Result<(), String> {
        let worker_launch = mt_core::orchestration::WorkerLaunch {
            worker_id: launch.tab_id.clone(),
            parent_session_id: String::new(),
            tab_id: launch.tab_id.clone(),
            session_id: launch.session_id.clone(),
            agent: launch.agent.clone(),
            cwd: launch.cwd.clone(),
            provider: launch.provider.clone(),
            model: launch.model.clone(),
            effort: launch.effort.clone(),
            permission: launch.permission.clone(),
            resume: launch.resume,
        };
        let spec = mt_core::orchestration::build_worker_spec(&worker_launch)?;
        if effective_host_active() {
            // Host mode: launch the step session inside the agent host rather
            // than leaking a local child process into the UI process.
            let backend = shared_chat_backend();
            return backend
                .open(spec.into_spec(), Arc::new(|_| {}))
                .map(|_| ());
        }
        mt_core::chat_process::open_workflow_step_validated(spec).map(|_| ())
    }

    fn send_step_prompt(&self, tab_id: &str, agent: &str, text: &str) -> Result<(), String> {
        if effective_host_active() {
            return mt_core::host_spi::send_prompt(tab_id, agent, text);
        }
        mt_core::chat_process::send_prompt(tab_id, agent, text)
    }

    fn stop_step_session(&self, tab_id: &str, reason: &str) -> Result<(), String> {
        if effective_host_active() {
            return shared_chat_backend().close(tab_id, reason);
        }
        mt_core::chat_process::close_and_wait(tab_id, reason)
    }

    fn list_models(&self, agent: Option<&str>) -> serde_json::Value {
        mt_core::orchestration::discover_models(agent)
    }

    fn list_projects(&self) -> Vec<mt_core::host_spi::HostProjectSummary> {
        self.app.read(|state| {
            state
                .projects
                .iter()
                .map(|p| mt_core::host_spi::HostProjectSummary {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    path: p.path.clone(),
                })
                .collect()
        })
    }
}

/// Carry the user's chosen model / permission / effort flags from session state
/// Build a raw JSON prompt line for Pi/Claude. Codex uses `send_prompt` because
/// its turn request names the thread id tracked by the process manager.
pub fn build_send_payload(agent: AgentKind, text: &str) -> String {
    build_send_payload_with_images(agent, text, &[])
}

/// Build a raw prompt line carrying optional base64 images.
///
/// - Pi adds `images: [{type:"image", data, mimeType}]` (its `ImageContent` shape).
/// - Claude uses a content-block array with `image` blocks (`source.type = base64`)
///   and an optional text block first.
/// - Codex keeps the text-only shape here; the shell sends Codex images through
///   `mt_core::chat_process::send_prompt_with_images`.
pub fn build_send_payload_with_images(
    agent: AgentKind,
    text: &str,
    images: &[ChatImage],
) -> String {
    match agent {
        AgentKind::Pi => {
            let mut payload = json!({
                "id": mt_core::state::mint_id("ui"),
                "type": "prompt",
                "message": text,
                "streamingBehavior": "followUp"
            });
            if !images.is_empty() {
                let blocks: Vec<serde_json::Value> = images
                    .iter()
                    .map(|image| {
                        json!({
                            "type": "image",
                            "data": image.data,
                            "mimeType": image.mime_type,
                        })
                    })
                    .collect();
                payload["images"] = serde_json::Value::Array(blocks);
            }
            payload.to_string()
        }
        AgentKind::Claude => {
            let content = if images.is_empty() {
                json!(text)
            } else {
                let mut blocks = Vec::new();
                if !text.is_empty() {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                for image in images {
                    blocks.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": image.mime_type,
                            "data": image.data,
                        },
                    }));
                }
                serde_json::Value::Array(blocks)
            };
            json!({
                "type": "user",
                "uuid": mt_core::state::mint_id("ui"),
                "message": { "role": "user", "content": content },
                "parent_tool_use_id": serde_json::Value::Null
            })
            .to_string()
        }
        AgentKind::Codex => json!({
            "type": "prompt",
            "message": text
        })
        .to_string(),
    }
}

// ------------------------------------------------------------- backend messages

/// Messages background tasks send to the GPUI chat workspace.
#[derive(Debug)]
enum BackendMessage {
    Rpc {
        tab_id: String,
        event: ChatRpcEvent,
    },
    SendFailed {
        tab_id: String,
        error: String,
    },
    SettleTimeout {
        tab_id: String,
        send_id: String,
    },
    PiReadyTimeout {
        tab_id: String,
    },
    Opened {
        tab_id: String,
        result: Result<ChatProcessInfo, String>,
    },
    HotAttached {
        tab_id: String,
        result: Result<HotAttachInfo, String>,
    },
    Closed {
        tab_id: String,
        result: Result<(), String>,
    },
    Models {
        agent: String,
        models: Vec<ModelChoice>,
    },
    AgentStatus {
        command: String,
        result: mt_core::agents::AgentStatus,
    },
    AtRest {
        cwd: String,
        result: Result<Vec<serde_json::Value>, String>,
    },
    Resources {
        cwd: String,
        result: Result<serde_json::Value, String>,
    },
    Updates {
        cwd: String,
        result: Result<serde_json::Value, String>,
    },
    Journal {
        tab_id: String,
        read: Result<mt_core::chat::ChatRead, String>,
    },
    Transcript {
        tab_id: String,
        conversation_id: String,
        signature: mt_gpui_chat::model::transcript_follow::FileSignature,
        content: Option<String>,
    },
    HistoryLoaded {
        tab_id: String,
        conversation_id: String,
        generation: u64,
        loaded: parity::LoadedHistory,
    },
    FileIndex {
        cwd: String,
        files: Vec<String>,
    },
}

// --------------------------------------------------------------- workspace

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidePanel {
    Queue,
    Resources,
    Side,
}

/// A continuation request the shell opens as a new session (drained with
/// `take_continuation_requests()`; no new `ChatWorkspaceEvent` variant).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContinuationRequest {
    pub title: String,
    pub source_agent: Option<String>,
    pub prompt: String,
    pub target_agent: AgentKind,
    /// Working directory of the session being continued; the new session must
    /// start in the same directory rather than the shell's selected project.
    pub cwd: String,
    /// Bot that owned the source thread, when continuing from a bot chat.
    pub bot_id: Option<String>,
}

#[derive(Debug, Clone)]
struct PendingRewind {
    tab_id: String,
    message_index: usize,
    dialog: RewindDialog,
    prompt_text: String,
    user_texts: Vec<String>,
    user_pos: usize,
    row_id: String,
    entry_uuid: Option<String>,
}

/// Claude `rewind_files` dry-run in flight before the dialog is shown.
#[derive(Debug, Clone)]
struct PendingClaudeProbe {
    tab_id: String,
    message_index: usize,
    prompt_text: String,
    dropped_count: usize,
    user_texts: Vec<String>,
    user_pos: usize,
    row_id: String,
    entry_uuid: String,
}

/// One composer submission typed into the terminal a chat face is following.
/// The shell drains these with `take_follow_sends()` and writes `text` to the
/// terminal session identified by `tab_id` (the bytes already end in `\r`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowSend {
    pub tab_id: String,
    pub text: String,
}

#[derive(Debug, Clone)]
struct PendingClaudeRewind {
    tab_id: String,
    message_index: usize,
    prompt_text: String,
    user_texts: Vec<String>,
    user_pos: usize,
    row_id: String,
    new_id: String,
    cwd: String,
    conv: String,
}

#[derive(Clone)]
struct ResumePicker {
    tab_id: String,
    agent: AgentKind,
    sessions: Vec<mt_core::chat::ChatSessionSummary>,
    current_id: Option<String>,
    bot_id: Option<String>,
}

struct SessionSlot {
    state: ChatSessionState,
    /// True only when this slot is the bot's active Main Coordinator thread.
    bot_is_main: bool,
    view: Entity<ChatView>,
    snapshot: ChatSnapshot,
    pending_prompt: Option<String>,
    pending_images: Vec<ChatImage>,
    pending_compact: Option<Option<String>>,
    /// One-shot guard for the pi sign-in attention notice.
    login_notified: bool,
    /// Last bot thread activity reported (working, attention).
    last_bot_activity: Option<(bool, bool)>,
    /// Ephemeral orchestration-worker viewer session (never persisted).
    worker_id: Option<String>,
    /// Workflow step transcript viewer (never persisted).
    workflow_step: bool,
    /// A resumed/attached workflow step process: closing the viewer detaches and leaves it running.
    workflow_step_live: bool,
    _subscription: Subscription,
    /// A process open is in flight; a prompt sent now waits for its Opened event.
    opening: bool,
    /// Last observed child process PID, so `spawn_close` never locks `chat_process::registry()` on UI thread.
    pid: Option<u32>,
    /// Monotonic counter guarding async `HistoryLoaded` responses against stale overwrites.
    history_generation: u64,
    loading_history: bool,
    /// Last `cwd` whose file index was pushed into this slot's `ChatView`.
    file_index_cwd: Option<String>,
    /// Restored from workspace.json but not yet started; only focus may lazily start it.
    deferred_restore: bool,
    /// Last host event `seq` applied to this slot's state machine.
    last_applied_seq: u64,
    /// Background host epoch the `instance_id`/`last_applied_seq` belong to.
    host_epoch: u64,
    instance_id: Option<String>,
    /// True when this slot is attached to a live remote agent-host session.
    hot_live: bool,
    last_persisted_ledger: Option<serde_json::Value>,
    last_synced_title: (String, Option<bool>),
}

/// Events the chat workspace surfaces to the shell for OS actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatWorkspaceEvent {
    /// Open an `http(s)` / `mailto` URL in the default browser.
    OpenLink(String),
    /// Open a local file (already resolved to an absolute path) with its line/column.
    OpenFile {
        path: String,
        line: Option<i64>,
        column: Option<i64>,
    },
    /// A local file link was clicked: show the old file link panel, or open
    /// directly on Ctrl/Shift+Ctrl click.
    OpenFileMenu {
        path: String,
        line: Option<i64>,
        column: Option<i64>,
        x: i32,
        y: i32,
        ctrl: bool,
        shift: bool,
    },
    /// A session crossed an attention edge (busy->idle done, or needs-input).
    Attention {
        tab_id: String,
        kind: NotifyKind,
        title: String,
        body: String,
    },
    /// The selected chat session changed; clears its unread mark.
    ActiveSessionChanged(String),
    /// A chat session's title metadata changed and must be mirrored into the
    /// shell's session list + persisted workspace state now.
    SessionsChanged,
    /// A bot-bound session is leaving the workspace; persist its last known
    /// conversation id and title before the slot is dropped or reset.
    PersistBotBinding {
        bot_id: String,
        thread_id: String,
        conversation_id: Option<String>,
        title: String,
        title_auto: Option<bool>,
    },
    /// Per-tab switch: return the active chat tab to its terminal view.
    SwitchToTerminal {
        tab_id: String,
        following: bool,
    },
    /// Right-click on a chat title-bar tab chip: open the shell context menu.
    TabContextMenu {
        tab_id: String,
        x: i32,
        y: i32,
    },
    /// Inline chat-header Reset shortcut on a Bot Main thread.
    ResetBotMain { bot_id: String },
    /// Open/focus another thread of the same Bot from the History picker.
    OpenBotThread { bot_id: String, thread_id: String },
    /// Open the shared code review surface for the active project chat session.
    OpenReview { tab_id: String, cwd: String },
    /// Open the Presentation Reviewer file picker from the chat toolbar.
    OpenPptxReviewer,
}

/// The terminal-side handoff payload for a regular chat session switched back
/// to the Terminal surface (0.9.9 chat → tui).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatTerminalTarget {
    pub tab_id: String,
    pub title: String,
    pub command: String,
    pub cwd: String,
    pub conversation_id: Option<String>,
    pub pid: Option<u32>,
    pub was_started: bool,
}

impl gpui::EventEmitter<ChatWorkspaceEvent> for ChatWorkspace {}

/// The Chat tab's workspace embedded in the app shell.
/// A fork the shell should open in a new chat tab. The shell drains these with
/// `take_fork_requests()`; `fork_target_spec` builds the new tab's launch spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatForkRequest {
    pub target: ForkTarget,
    pub title: String,
}

#[derive(Debug, Clone)]
struct ForkParentSettings {
    cwd: String,
    permission: Option<String>,
    model: Option<String>,
    provider: Option<String>,
    extra_args: Vec<String>,
    effort: Option<String>,
    thinking_level: Option<String>,
}

impl ForkParentSettings {
    fn from_state(state: &ChatSessionState) -> Self {
        Self {
            cwd: state.cwd.clone(),
            permission: (state.agent != AgentKind::Pi)
                .then(|| state.permission.as_str().to_string()),
            model: session_rules::clean_model(state.model.as_deref()),
            provider: session_rules::clean_provider(
                state.agent,
                state.model.as_deref(),
                state.provider.as_deref(),
            ),
            extra_args: state.extra_args.clone(),
            effort: state.effort.clone(),
            thinking_level: state.thinking_level.clone(),
        }
    }
}

/// Host-owned launch details for a bot chat thread.
#[derive(Debug, Clone)]
pub struct BotChatLaunch {
    pub bot_id: String,
    pub bot_name: String,
    pub agent: String,
    pub cwd: String,
    pub title: String,
    pub title_auto: Option<bool>,
    pub thread_id: String,
    pub conversation_id: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: String,
    pub initial_prompt: Option<String>,
    pub persona: Option<ChatPersona>,
    pub worker_id: Option<String>,
    /// True only for the bot's active Main Coordinator thread.
    pub is_main: bool,
}

/// One bot-bound chat thread's working/attention transition, drained by the
/// shell and mapped to `BotsExternalEvent::ThreadActivity`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotThreadActivityEvent {
    pub bot_id: String,
    pub session_id: String,
    pub working: bool,
    pub attention: bool,
    /// False for toolbar/session disposal so closing a busy thread never
    /// raises a spurious "Finished its turn." notification.
    pub announce: bool,
}

/// One archived transcript line for a workflow step chat.
pub type WorkflowTranscriptLine = mt_gpui_workflows::StepTranscriptLine;

/// Everything the Workflows surface hands the host to mount/resume a step chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowStepChatOpen {
    pub run_id: String,
    pub step_id: String,
    pub project_id: String,
    pub title: String,
    pub session_id: Option<String>,
    pub agent: String,
    pub cwd: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: String,
    pub resume: bool,
    pub transcript: Vec<WorkflowTranscriptLine>,
    /// Live host chat tab id when one already exists for this workflow step.
    pub active_tab_id: Option<String>,
}

/// Pure bot thread activity transition: only emit when (working, attention)
/// actually changes for a bot-bound session.
fn bot_activity_transition(
    bot_id: Option<&str>,
    session_id: &str,
    last: Option<(bool, bool)>,
    busy: bool,
    approval: bool,
) -> (Option<BotThreadActivityEvent>, Option<(bool, bool)>) {
    let Some(bot_id) = bot_id else {
        return (None, None);
    };
    let activity = (busy || approval, approval);
    if last == Some(activity) {
        return (None, Some(activity));
    }
    (
        Some(BotThreadActivityEvent {
            bot_id: bot_id.to_string(),
            session_id: session_id.to_string(),
            working: activity.0,
            attention: activity.1,
            announce: true,
        }),
        Some(activity),
    )
}

fn side_parent_from_tab_id(tab_id: &str) -> Option<String> {
    tab_id
        .rsplit_once("-side-")
        .map(|(parent, _)| parent.to_string())
}

fn lazy_start_allowed(
    deferred_restore: bool,
    started: bool,
    opening: bool,
    archived: bool,
    following: bool,
) -> bool {
    deferred_restore && !started && !opening && !archived && !following
}

fn workflow_step_live_tab(request: &WorkflowStepChatOpen) -> bool {
    request
        .active_tab_id
        .as_deref()
        .map(str::trim)
        .filter(|tab| !tab.is_empty())
        .is_some_and(session_liveness::shared_backend_tab_running)
}

pub(crate) fn workflow_resume_spec(
    tab_id: &str,
    _agent: AgentKind,
    cwd: &str,
    session_id: &str,
    state: &ChatSessionState,
) -> ChatProcessSpec {
    let mut input = session_rules::state_launch_input(
        state,
        tab_id,
        Some(session_id.to_string()),
        None,
        None,
        Some(false),
    );
    input.cwd = cwd.to_string();
    match mt_core::chat_process::normalize_launch_spec(input) {
        Ok(spec) => spec,
        Err(_) => unreachable!("AgentKind always maps to a canonical agent name"),
    }
}

/// Build the pure state and optional resume spec for one workflow step chat.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn workflow_step_launch(
    request: &WorkflowStepChatOpen,
) -> (String, AgentKind, ChatSessionState, Option<ChatProcessSpec>) {
    workflow_step_launch_with_live(request, workflow_step_live_tab(request))
}

pub(crate) fn workflow_step_launch_with_live(
    request: &WorkflowStepChatOpen,
    live: bool,
) -> (String, AgentKind, ChatSessionState, Option<ChatProcessSpec>) {
    let tab_id = request
        .active_tab_id
        .clone()
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| format!("wfview_{}_{}", request.run_id, request.step_id));
    let agent = AgentKind::from_command(&request.agent).unwrap_or(AgentKind::Pi);
    let cwd = request.cwd.clone();
    let (model, provider) = mt_core::agent_policy::clean_model_and_provider(
        agent.command(),
        request.model.as_deref(),
        request.provider.as_deref(),
        true,
    );
    let permission = parse_permission(&request.permission);
    let mut state = ChatSessionState::new(tab_id.clone(), agent, cwd.clone());
    state.title = if request.title.trim().is_empty() {
        format!("{} — {}", request.run_id, request.step_id)
    } else {
        request.title.clone()
    };
    state.title_auto = Some(false);
    state.status = "Idle".to_string();
    state.busy = false;
    state.provider = provider;
    state.model = model;
    state.effort = mt_core::chat_process::normalize_effort(agent.command(), request.effort.as_deref());
    if agent == AgentKind::Pi {
        state.thinking_level = state.effort.clone();
    }
    state.permission = permission;
    session_rules::normalize_session_model_provider(&mut state);
    for line in &request.transcript {
        if line.text.is_empty() {
            continue;
        }
        let role = if line.role.eq_ignore_ascii_case("user") {
            Role::User
        } else {
            Role::Assistant
        };
        state.messages.push(
            ChatMessage::new(role, line.text.clone()).with_status(MessageStatus::Complete),
        );
    }
    let live_tab = request
        .active_tab_id
        .as_deref()
        .map(str::trim)
        .filter(|tab| !tab.is_empty())
        .filter(|_| live)
        .map(str::to_string);
    let session_id = request
        .session_id
        .clone()
        .filter(|id| !id.trim().is_empty());
    let resumable_id = session_id.clone().filter(|id| {
        live_tab.is_some() || (request.resume && resumable_conversation(agent, &cwd, id))
    });
    let mut spec = None;
    if let Some(session_id) = resumable_id {
        state.conversation_id = Some(session_id.clone());
        if live_tab.is_some() || request.resume {
            state.session_file = Some(session_id.clone());
            spec = Some(workflow_resume_spec(&tab_id, agent, &cwd, &session_id, &state));
        } else {
            state.archived = true;
            state.started = false;
        }
    } else {
        if let Some(session_id) = session_id {
            // Read-only transcript view still replays the on-disk conversation.
            state.conversation_id = Some(session_id);
        }
        state.archived = true;
        state.started = false;
    }
    (tab_id, agent, state, spec)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerMenu {
    Model,
    Effort,
    Permission,
    Thinking,
}
struct TransientPopups<'a> {
    picker: &'a mut Option<PickerMenu>,
    picker_anchor: &'a mut Option<(i32, i32)>,
    picker_tab_id: &'a mut Option<String>,
    cap_open: &'a mut bool,
    cap_anchor: &'a mut Option<(i32, i32)>,
    cap_tab_id: &'a mut Option<String>,
    dismissed_picker: &'a mut Option<(PickerMenu, String)>,
    dismissed_cap: &'a mut Option<String>,
}

fn clear_transient_popups(popups: &mut TransientPopups<'_>) -> bool {
    let had_picker = popups.picker.take().is_some();
    if had_picker {
        *popups.picker_anchor = None;
        *popups.picker_tab_id = None;
    }
    *popups.dismissed_picker = None;
    let had_cap = std::mem::take(popups.cap_open);
    if had_cap {
        *popups.cap_anchor = None;
        *popups.cap_tab_id = None;
    }
    *popups.dismissed_cap = None;
    had_picker || had_cap
}

pub struct ChatWorkspace {
    theme: GraphiteTheme,
    base_theme: GraphiteTheme,
    zoom: f32,
    chat_width: Option<f32>,
    pptx_reviewer_enabled: bool,
    sessions: Vec<SessionSlot>,
    active: usize,
    selected_agent: AgentKind,
    selected_cwd: String,
    selected_project_name: Option<String>,
    panel: Option<SidePanel>,
    queue_edit_index: Option<usize>,
    runtime: Option<tokio::runtime::Handle>,
    tx: flume::Sender<BackendMessage>,
    smoke: bool,
    next_session: u64,
    picker: Option<PickerMenu>,
    picker_anchor: Option<(i32, i32)>,
    picker_tab_id: Option<String>,
    dismissed_picker: Option<(PickerMenu, String)>,
    cap_open: bool,
    cap_anchor: Option<(i32, i32)>,
    cap_tab_id: Option<String>,
    dismissed_cap: Option<String>,
    file_index_cache: HashMap<String, Vec<String>>,
    file_index_inflight: HashSet<String>,
    pending_forks: Vec<ChatForkRequest>,
    /// Chat session that was active before an ephemeral worker viewer opened.
    worker_return_active: Option<usize>,
    pending_side: Option<(String, Option<mt_gpui_chat::model::reply::ChatReplyRef>)>,
    cap_filter: Entity<InputState>,
    cap_query: String,
    _cap_filter_subscription: Subscription,
    pending_rewind: Option<PendingRewind>,
    pending_claude_probe: Option<PendingClaudeProbe>,
    pending_claude_rewind: Option<PendingClaudeRewind>,
    continuation: Option<ContinuationDialog>,
    continuation_target_agent: AgentKind,
    continuation_source_cwd: String,
    continuation_source_bot_id: Option<String>,
    resume_picker: Option<ResumePicker>,
    /// The `/resume` picker's filter field, its text, and the keyboard
    /// selection — the panel itself lives in [`resume`].
    resume_filter: Entity<InputState>,
    resume_query: String,
    resume_selected: usize,
    /// The tab the picker state above belongs to; a change resets it.
    resume_ui_tab: Option<String>,
    _resume_filter_subscription: Subscription,
    _resume_keys_subscription: Subscription,
    fork_parents: HashMap<String, ForkParentSettings>,
    pending_continuations: Vec<ContinuationRequest>,
    open_terminal_requests: Vec<String>,
    follow_sends: Vec<FollowSend>,
    follow_loops: Vec<String>,
    bot_thread_activities: Vec<BotThreadActivityEvent>,
    bots_view: Option<gpui::WeakEntity<BotsView>>,
    backend: Arc<dyn ChatBackend>,
    agent_host_enabled: bool,
    host_snapshot: HostSnapshot,
    host_snapshot_checked_at: Option<std::time::Instant>,
    hot_data_dir: std::path::PathBuf,
}

impl Drop for ChatWorkspace {
    fn drop(&mut self) {
        self.backend.disconnect();
    }
}

/// Tuple returned by `ChatWorkspace::bot_bindings`:
/// `(bot_id, tab_id, conversation_id, title, title_auto)`.
pub type BotBindingSnapshot = (String, String, Option<String>, String, Option<bool>);
fn attachment_file_picker() -> mt_gpui_chat::view::AttachmentPicker {
    Rc::new(|_window, _cx| {
        rfd::FileDialog::new()
            .set_title("Attach images or text files")
            .pick_files()
            .unwrap_or_default()
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    })
}

#[derive(Clone, Copy)]
enum QueueAction {
    Pause,
    Resume,
    Cancel(usize),
    SendNow(usize),
    MoveUp(usize),
    MoveDown(usize),
    StartEdit(usize),
}

/// Build the launch spec for a forked tab (for the app shell wiring).
pub fn fork_spec_for(
    target: &ForkTarget,
    tab_id: &str,
    cwd: &str,
    permission: Option<&str>,
    model: Option<&str>,
    provider: Option<&str>,
    extra_args: &[String],
) -> ChatProcessSpec {
    fork_target_spec(target, tab_id, cwd, permission, model, provider, extra_args)
}

/// Returns true only when a persisted delivery ledger has unresolved `open`
/// send attempts that actually require scanning the transcript for proof.
fn ledger_has_open_sends(raw: &serde_json::Value) -> bool {
    raw.get("sends")
        .or_else(|| raw.get("open"))
        .and_then(|v| v.as_array())
        .is_some_and(|open| !open.is_empty())
}

#[derive(Debug, PartialEq, Eq)]
enum LazyStartPlan {
    Resume(String),
    Fresh,
}

fn lazy_start_plan(agent: AgentKind, cwd: &str, conversation_id: Option<&str>) -> LazyStartPlan {
    match conversation_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(id) if resumable_conversation(agent, cwd, id) => {
            LazyStartPlan::Resume(id.to_string())
        }
        _ => LazyStartPlan::Fresh,
    }
}

fn composer_controls_for(state: &ChatSessionState) -> ComposerControls {
    let model_label = state
        .model_display_name()
        .unwrap_or_else(|| "Default model".to_string());
    let thinking_label = if state.agent == AgentKind::Pi && state.thinking_levels.len() > 1 {
        let level = state.thinking_level.clone().unwrap_or_default();
        Some(format!(
            "Thinking: {}",
            if level.is_empty() {
                "default"
            } else {
                level.as_str()
            }
        ))
    } else {
        None
    };
    let effort_label = if state.agent != AgentKind::Pi {
        Some(format!("Effort: {}", state.current_effort()))
    } else {
        None
    };
    let permission_label = if state.agent != AgentKind::Pi {
        Some(
            match state.permission {
                ChatPermission::Manual => "Manual",
                ChatPermission::AcceptEdits => "Accept edits",
                ChatPermission::Auto => "Auto",
                ChatPermission::BypassPermissions => "Full access",
                ChatPermission::Plan => "Plan",
                ChatPermission::DontAsk => "Don't ask",
            }
            .to_string(),
        )
    } else {
        None
    };
    ComposerControls {
        model_label: Some(model_label),
        thinking_label,
        effort_label,
        permission_label,
        model_catalog: state.models.clone(),
    }
}

fn startup_card_for_session(
    state: &ChatSessionState,
) -> Option<mt_gpui_chat::model::startup::StartupCard> {
    if !state.started
        || state.following_terminal()
        || state.archived
        || state.error.is_some()
    {
        return None;
    }
    let is_pi = state.agent == AgentKind::Pi;
    Some(build_startup_card(
        state.agent.label(),
        state
            .agent_status
            .as_ref()
            .map(|status| status.version.clone())
            .unwrap_or_default(),
        state.model_display_name(),
        state.cwd.clone(),
        is_pi,
        state.resources.as_ref(),
        &state.reported_commands,
        state.updates.as_ref(),
    ))
}

fn e2e_chat_echo_enabled() -> bool {
    std::env::var("MT_GPUI_E2E_CHAT_ECHO")
        .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true"))
        .unwrap_or(false)
}

fn append_e2e_trace(line: &str) {
    use std::io::Write as _;
    let Ok(path) = std::env::var("MT_GPUI_E2E_TRACE") else {
        return;
    };
    let path = std::path::Path::new(&path);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

/// Build the Plan B preview request for a chat tab's `OpenVisual` event.
/// `mt-gpui-visual` resolves the file relative to its scope and falls back to
/// sibling/legacy scopes when a session was resumed in a fresh tab.
pub fn build_visual_preview_request(
    tab_id: &str,
    file: &str,
    title: &str,
    theme: VisualTheme,
) -> VisualPreviewRequest {
    let trimmed = title.trim();
    let display_title = if trimmed.is_empty() { file } else { trimmed };
    VisualPreviewRequest::new(tab_id, file, display_title).with_theme(theme)
}

impl ChatWorkspace {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        smoke: bool,
        runtime: Option<tokio::runtime::Handle>,
        initial_cwd: String,
        project_name: Option<String>,
        agent_host_enabled: bool,
    ) -> Self {
        let backend: Arc<dyn ChatBackend> = Arc::new(ChatBackendRouter::new(agent_host_enabled));
        let (tx, rx) = flume::unbounded::<BackendMessage>();
        let cap_filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Filter MCP servers and skills")
        });
        let cap_filter_subscription = cx.subscribe_in(
            &cap_filter,
            window,
            |this: &mut ChatWorkspace, input, event: &InputEvent, _window, cx| {
                if let InputEvent::Change = event {
                    this.cap_query = input.read(cx).value().to_string();
                    cx.notify();
                }
            },
        );
        let resume_filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Filter sessions by title or path")
        });
        let resume_filter_subscription = cx.subscribe_in(
            &resume_filter,
            window,
            |this: &mut ChatWorkspace, input, event: &InputEvent, _window, cx| {
                if let InputEvent::Change = event {
                    this.resume_query = input.read(cx).value().to_string();
                    this.resume_selected = 0;
                    cx.notify();
                }
            },
        );
        // The filter field swallows arrows/Enter/Esc as its own actions, so the
        // picker's keyboard navigation listens after key resolution instead.
        let resume_keys_subscription = cx.observe_keystrokes(
            |this: &mut ChatWorkspace, event: &gpui::KeystrokeEvent, _window, cx| {
                this.resume_picker_keystroke(event, cx);
            },
        );
        let mut workspace = Self {
            theme: GraphiteTheme::dark(),
            base_theme: GraphiteTheme::dark(),
            zoom: 1.0,
            chat_width: None,
            pptx_reviewer_enabled: false,
            sessions: Vec::new(),
            active: 0,
            selected_agent: AgentKind::Pi,
            selected_cwd: initial_cwd,
            selected_project_name: project_name,
            panel: None,
            queue_edit_index: None,
            runtime,
            tx,
            smoke,
            next_session: 1,
            picker: None,
            picker_anchor: None,
            picker_tab_id: None,
            dismissed_picker: None,
            cap_open: false,
            cap_anchor: None,
            cap_tab_id: None,
            dismissed_cap: None,
            file_index_cache: HashMap::new(),
            file_index_inflight: HashSet::new(),
            pending_forks: Vec::new(),
            worker_return_active: None,
            pending_side: None,
            cap_filter,
            cap_query: String::new(),
            _cap_filter_subscription: cap_filter_subscription,
            pending_rewind: None,
            pending_claude_probe: None,
            pending_claude_rewind: None,
            continuation: None,
            continuation_target_agent: AgentKind::Pi,
            continuation_source_cwd: String::new(),
            continuation_source_bot_id: None,
            resume_picker: None,
            resume_filter,
            resume_query: String::new(),
            resume_selected: 0,
            resume_ui_tab: None,
            _resume_filter_subscription: resume_filter_subscription,
            _resume_keys_subscription: resume_keys_subscription,
            fork_parents: HashMap::new(),
            pending_continuations: Vec::new(),
            open_terminal_requests: Vec::new(),
            follow_sends: Vec::new(),
            follow_loops: Vec::new(),
            bot_thread_activities: Vec::new(),
            bots_view: None,
            backend,
            agent_host_enabled,
            host_snapshot: HostSnapshot::default(),
            host_snapshot_checked_at: None,
            hot_data_dir: hot_checkpoint::default_data_dir(),
        };
        workspace.add_session(window, cx, false, 0);

        // Background wake pump: all process/worker events land on the UI thread
        // through this entity task, so GPUI repaints on every update.
        cx.spawn(async move |this, cx| {
            while let Ok(message) = rx.recv_async().await {
                let alive = this
                    .update(cx, |workspace, cx| workspace.handle_backend(message, cx))
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
        workspace
    }

    pub fn set_bots_view(&mut self, bots: gpui::WeakEntity<BotsView>, cx: &mut Context<Self>) {
        self.bots_view = Some(bots);
        cx.notify();
    }

    fn bot_history_entries(&self, bot_id: &str, cx: &mut Context<Self>) -> Option<Vec<BotHistoryEntry>> {
        let view = self.bots_view.as_ref()?.upgrade()?;
        Some(view.read(cx).bot_history_entries(bot_id, mt_plugin_bots::now_ms()))
    }

    pub fn set_theme(&mut self, theme: GraphiteTheme, cx: &mut Context<Self>) {
        self.base_theme = theme;
        self.apply_chat_theme(cx);
    }

    fn apply_chat_theme(&mut self, cx: &mut Context<Self>) {
        let mut theme = self.base_theme;
        let scale = self.zoom.clamp(0.6, 2.5);
        let base = theme.type_scale;
        theme.type_scale = mt_gpui_theme::TypeScale {
            micro: base.micro * scale,
            small: base.small * scale,
            base_sm: base.base_sm * scale,
            base_md: base.base_md * scale,
            base_lg: base.base_lg * scale,
            body: base.body * scale,
            dialog: base.dialog * scale,
            dialog_title: base.dialog_title * scale,
        };
        self.theme = theme;
        for slot in &mut self.sessions {
            slot.view.update(cx, |view, cx| {
                view.set_theme(theme, cx);
                view.set_zoom(scale, cx);
            });
        }
        mt_gpui_visual::set_theme(cx, VisualTheme::from_color_scheme(theme.scheme));
        cx.notify();
    }

    /// Scale chat typography from the shared font-size setting.
    pub fn set_font_zoom(&mut self, scale: f32, cx: &mut Context<Self>) {
        if !scale.is_finite() || scale <= 0.0 || (self.zoom - scale).abs() < 0.001 {
            return;
        }
        self.zoom = scale;
        self.apply_chat_theme(cx);
    }

    /// Cap only the reading column, header, task dock and composer inside the
    /// chat surface, leaving the outer workspace and side panels full-width.
    pub fn set_chat_width(&mut self, width: Option<f32>, cx: &mut Context<Self>) {
        let normalized = width.filter(|w| w.is_finite() && *w > 0.0);
        if self.chat_width == normalized {
            return;
        }
        self.chat_width = normalized;
        for slot in &mut self.sessions {
            slot.view
                .update(cx, |view, cx| view.set_chat_width(normalized, cx));
        }
        cx.notify();
    }

    /// Show or hide the Presentation Reviewer shortcut in the chat toolbar.
    pub fn set_pptx_reviewer_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.pptx_reviewer_enabled == enabled {
            return;
        }
        self.pptx_reviewer_enabled = enabled;
        cx.notify();
    }

    pub fn chat_width(&self) -> Option<f32> {
        self.chat_width
    }

    /// Update the working directory new sessions pick up from the selected project.
    pub fn set_project_context(
        &mut self,
        cwd: String,
        project_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.selected_cwd = cwd.clone();
        self.selected_project_name = project_name;
        let home = mt_core::paths::home_dir();
        if let Some(slot) = self.sessions.get_mut(self.active) {
            if !slot.state.started && !slot.state.side {
                slot.state.cwd = cwd;
                let cwd = slot.state.cwd.clone();
                slot.view.update(cx, |view, cx| {
                    view.set_cwd(cwd, cx);
                    view.set_home(Some(home), cx);
                });
            }
        }
        cx.notify();
    }

    /// Called by the shell when a visual preview event arrives. Opens or
    /// updates the single Plan B preview window owned by `mt-gpui-visual`.
    pub fn open_visual_preview(&mut self, file: &str, title: &str, cx: &mut Context<Self>) {
        let tab_id = self
            .active_slot()
            .map(|s| s.state.tab_id.clone())
            .unwrap_or_default();
        let theme = VisualTheme::from_color_scheme(self.theme.scheme);
        let request = build_visual_preview_request(&tab_id, file, title, theme);
        mt_gpui_visual::open_or_update(cx, request, theme);
        cx.notify();
    }

    pub fn close_visual_preview(&mut self, cx: &mut Context<Self>) {
        mt_gpui_visual::close(cx);
        cx.notify();
    }

    /// Dev-only E2E screenshot hook: seed a rich representative transcript on
    /// the active session (markdown, code, visual summary card, subagent row
    /// and one live background task). Only called when the shell sees the
    /// explicit `MT_GPUI_E2E_CHAT_DEMO=1` hook.
    pub fn seed_e2e_demo(&mut self, open_sheet: bool, cx: &mut Context<Self>) {
        let index = self.active;
        let Some(slot) = self.sessions.get_mut(index) else {
            return;
        };
        slot.state.set_started();
        slot.state.title = "Release readiness review".to_string();
        slot.state.background_tasks = vec![ChatBackgroundTask {
            id: "bg-audit".to_string(),
            description: "Audit chat scroll profile".to_string(),
            kind: "agent".to_string(),
            model: None,
            started_at: 1_797_000_000_000.0,
        }];
        if let Some(dock) = task_snapshot(
            "update_goal",
            None,
            Some(&json!({
                "goal": {
                    "objective": "Finish the GPUI 1.0.0 parity audit",
                    "status": "active",
                    "usage": { "tokensUsed": 128400, "activeSeconds": 3720 },
                    "taskList": { "tasks": [
                        { "id": "a", "title": "Restore the Task Dock above the composer", "status": "in_progress", "activeForm": "Restoring the Task Dock" },
                        { "id": "b", "title": "Verify the real-window screenshot", "status": "pending" },
                        { "id": "c", "title": "Run full workspace tests", "status": "pending" }
                    ] }
                }
            })),
        ) {
            slot.state.task_dock.observe(dock);
        }
        let mut subagent = SubagentRun::new(
            "Explore",
            "Scan the chat timeline for render regressions",
            SubagentStatus::Done,
        );
        subagent.tokens = Some(18_420);
        subagent.set_reply(
            "Checked the virtualized list, markdown cache and image decoder: no blocking render paths found.",
            false,
        );
        slot.state.messages = vec![
            ChatMessage::new(
                Role::User,
                "Summarize the latency numbers and open the full chart.",
            )
            .with_status(MessageStatus::Complete),
            ChatMessage::new(
                Role::Assistant,
                "## Latency review\n\n- **p50** dropped to 42 ms across regions\n- **p95** is 118 ms in `ap-east`\n- One visual report was generated for the release review.\n\n::visual{file=\"latency-report.html\" title=\"Latency by region\"}\n\nOpen the card above for the full interactive breakdown.",
            )
            .with_status(MessageStatus::Complete),
            ChatMessage::new(Role::Tool, "Tool: agent")
                .with_subagent(subagent)
                .with_status(MessageStatus::Complete),
            ChatMessage::new(
                Role::Assistant,
                "```rust\nlet budget = Duration::from_millis(16);\nassert!(frame_time <= budget);\n```\n\nEverything is ready for the 1.0.0 release checklist.",
            )
            .with_status(MessageStatus::Complete),
        ];
        self.sync_session(index, cx);
        self.sessions[index].view.update(cx, |view, cx| {
            view.toggle_task_dock(cx);
            if open_sheet {
                view.open_subagent_message(2, cx);
            }
        });
        cx.notify();
    }

    /// Tab id of the currently selected chat session (attention key target).
    pub fn active_tab_id(&self) -> Option<String> {
        self.active_slot().map(|slot| slot.state.tab_id.clone())
    }
    /// Agent backing a chat tab, including slots not yet merged into workspace state.
    pub fn tab_agent(&self, tab_id: &str) -> Option<AgentKind> {
        self.sessions.iter().find(|s| s.state.tab_id == tab_id).map(|s| s.state.agent)
    }

    pub fn tab_busy(&self, tab_id: &str) -> bool {
        self.sessions.iter().any(|s| s.state.tab_id == tab_id && s.state.busy && s.state.exited.is_none())
    }

    /// Whether the active chat session is bound to a Bot thread (for the
    /// embedded Bots-center chat surface).
    /// Bot id of the active chat session, when it is bound to a bot thread.
    pub fn active_bot_id(&self) -> Option<String> {
        self.active_slot().and_then(|slot| slot.state.bot_id.clone())
    }

    pub fn active_is_bot(&self) -> bool {
        self.active_slot().is_some_and(|slot| slot.state.bot_id.is_some())
    }

    /// Open and focus the active chat session's Ctrl+F find bar.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(slot) = self.sessions.get(self.active) {
            let view = slot.view.clone();
            view.update(cx, |view, cx| view.open_find(window, cx));
        }
        cx.notify();
    }

    /// Attach dropped paths to the active chat's composer (images as image
    /// blocks, small text files embedded as attachments, others as paths).
    pub fn attach_paths(
        &mut self,
        paths: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = self.active;
        let Some(slot) = self.sessions.get(index) else {
            return;
        };
        let view = slot.view.clone();
        view.update(cx, |view, cx| view.paste_file_paths(paths, window, cx));
        self.sync_session(index, cx);
        cx.notify();
    }

    /// Attach a browser Design Mode element PNG and formatted Markdown context
    /// directly to the active chat's composer and focus it.
    pub fn attach_browser_element(
        &mut self,
        name: &str,
        png_bytes: &[u8],
        markdown: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let index = self.active;
        let Some(slot) = self.sessions.get(index) else {
            return Err("No active chat session.".to_string());
        };
        let view = slot.view.clone();
        if !png_bytes.is_empty() {
            let attach_result = view.update(cx, |view, cx| {
                view.attach_image_bytes(name, Some("image/png"), png_bytes, cx)
            });
            if let Err(err) = attach_result {
                return Err(err.message().to_string());
            }
        }
        view.update(cx, |view, cx| {
            view.append_composer_block(markdown, window, cx);
            view.focus_composer(window, cx);
        });
        self.sync_session(index, cx);
        cx.notify();
        Ok(())
    }

    fn active_slot(&self) -> Option<&SessionSlot> {
        self.sessions.get(self.active)
    }

    fn session_index(&self, tab_id: &str) -> Option<usize> {
        self.sessions.iter().position(|s| s.state.tab_id == tab_id)
    }

    fn emit_active_session(&self, cx: &mut Context<Self>) {
        if let Some(slot) = self.sessions.get(self.active) {
            cx.emit(ChatWorkspaceEvent::ActiveSessionChanged(
                slot.state.tab_id.clone(),
            ));
        }
    }

    /// Drain "Open terminal" requests (terminal-follow bar); the shell opens the
    /// terminal tab for each tab id.
    pub fn take_open_terminal_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.open_terminal_requests)
    }

    /// Drain composer submissions typed while the chat face follows a terminal
    /// (shell wiring for `take_follow_sends()`): write `text` to the pty of
    /// `tab_id`. No RPC process is started for these sends.
    pub fn take_follow_sends(&mut self) -> Vec<FollowSend> {
        std::mem::take(&mut self.follow_sends)
    }

    /// Drain bot thread activity transitions since the last call. The shell
    /// maps each to `BotsExternalEvent::ThreadActivity { bot_id, session_id,
    /// working, attention }` and pushes it into the Bots view.
    pub fn take_bot_thread_activities(&mut self) -> Vec<BotThreadActivityEvent> {
        std::mem::take(&mut self.bot_thread_activities)
    }

    /// Drain continuation requests the shell opens as new sessions.
    pub fn take_continuation_requests(&mut self) -> Vec<ContinuationRequest> {
        std::mem::take(&mut self.pending_continuations)
    }

    /// Insert plain text into the active session's composer (file drops, etc.).
    pub fn insert_composer_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(slot) = self.sessions.get_mut(self.active) {
            slot.view
                .update(cx, |view, cx| view.insert_composer_text(text, window, cx));
        }
        cx.notify();
    }

    /// Quote a terminal selection into the active session's composer.
    pub fn quote_selection(
        &mut self,
        text: &str,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(slot) = self.sessions.get_mut(self.active) {
            slot.view
                .update(cx, |view, cx| view.quote_selection(text, label, window, cx));
        }
        cx.notify();
    }

    /// Number of chat sessions currently generating an answer (Shell P0-1 close guard).
    /// Tab ids of chat sessions currently generating an answer.
    pub fn working_answer_tab_ids(&self) -> Vec<String> {
        self.sessions
            .iter()
            .filter(|slot| slot.state.busy && slot.state.exited.is_none())
            .map(|slot| slot.state.tab_id.clone())
            .collect()
    }

    /// Number of chat sessions currently generating an answer (Shell P0-1 close guard).
    pub fn working_answer_count(&self) -> usize {
        self.working_answer_tab_ids().len()
    }

    /// Snapshot bot-bound sessions so the shell can persist conversation ids
    /// and titles back into the Bots plugin's thread records.
    pub fn bot_bindings(&self) -> Vec<BotBindingSnapshot> {
        self.sessions
            .iter()
            .filter_map(|slot| {
                slot.state.bot_id.as_ref().map(|bot_id| {
                    (
                        bot_id.clone(),
                        slot.state.tab_id.clone(),
                        slot.state
                            .conversation_id
                            .clone()
                            .filter(|id| !id.trim().is_empty()),
                        slot.state.title.clone(),
                        slot.state.title_auto,
                    )
                })
            })
            .collect()
    }

    /// Cheap metadata fingerprint used to keep workspace.json in sync.
    pub fn session_meta(&self) -> Vec<(String, String, Option<bool>, Option<String>)> {
        self.sessions
            .iter()
            .filter(|slot| slot.state.bot_id.is_none() && slot.worker_id.is_none() && !slot.workflow_step)
            .map(|slot| {
                (
                    slot.state.tab_id.clone(),
                    slot.state.title.clone(),
                    slot.state.title_auto,
                    slot.state.conversation_id.clone(),
                )
            })
            .collect()
    }


    /// Project chat slots as `(tab_id, title)`: every hydrated chat that is not
    /// a bot thread, worker viewer, workflow step or side chat. The shell's
    /// title-bar strip appends the ones it has not merged into
    /// `workspace.state.sessions` yet, so a `+`-created chat is visible the
    /// moment it exists instead of waiting for the next merge.
    pub fn project_chat_slots(&self) -> Vec<(String, String)> {
        self.sessions
            .iter()
            .filter(|slot| {
                slot.state.bot_id.is_none()
                    && slot.worker_id.is_none()
                    && !slot.workflow_step
                    && !slot.state.side
            })
            .map(|slot| (slot.state.tab_id.clone(), slot.state.header_title()))
            .collect()
    }
    /// Drain fork requests the shell should open in new chat tabs.
    pub fn take_fork_requests(&mut self) -> Vec<ChatForkRequest> {
        std::mem::take(&mut self.pending_forks)
    }

    pub fn dismiss_transient_popups(&mut self, cx: &mut Context<Self>) -> bool {
        let closed = clear_transient_popups(&mut TransientPopups {
            picker: &mut self.picker,
            picker_anchor: &mut self.picker_anchor,
            picker_tab_id: &mut self.picker_tab_id,
            cap_open: &mut self.cap_open,
            cap_anchor: &mut self.cap_anchor,
            cap_tab_id: &mut self.cap_tab_id,
            dismissed_picker: &mut self.dismissed_picker,
            dismissed_cap: &mut self.dismissed_cap,
        });
        let resume_closed = self.resume_picker.take().is_some();
        let preview_closed = self.sessions.iter().fold(false, |done, slot| {
            slot.view.update(cx, |view, cx| view.close_image_preview(cx)) || done
        });
        closed || resume_closed || preview_closed
    }

    /// Clear stale popup-dismissal flags after the current event's effects flush.
    pub(super) fn defer_clear_dismissed_popups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dismissed_picker.is_none() && self.dismissed_cap.is_none() {
            return;
        }
        cx.defer_in(window, |this, _window, cx| {
            let cleared = workspace_render::clear_dismissed_popup_flags(&mut this.dismissed_picker, &mut this.dismissed_cap);
            if cleared {
                cx.notify();
            }
        });
    }
}
