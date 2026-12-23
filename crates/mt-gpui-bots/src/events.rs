//! Events crossing the Bots view boundary.
//!
//! [`BotsViewEvent`] is emitted by the UI for app-owned capabilities (opening a
//! bot chat in the host chat surface, continuing a run in chat, taking over a
//! project, revealing paths, notifications). [`BotsExternalEvent`] is pushed
//! into the view from the host plugin-event bridge (changed / wake /
//! automation-progress / workspaces_updated) so the view can refresh itself and
//! treat wake deliveries as a pending queue.
//!
//! The crate never imports the chat engine: the host wires these events after
//! the chat crates merge.

use serde_json::Value;

use mt_plugin_bots::types::{
    BotAccentColor, BotAgent, BotAutomationProgressEvent, BotAutomationProgressPhase, BotWakeEvent,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotThreadContext {
    pub bot_id: String,
    pub bot_name: String,
    pub bot_role: String,
    pub avatar: String,
    pub home_path: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: String,
    pub agent: String,
    pub thread_id: String,
    pub conversation_id: String,
    pub title: String,
    pub title_auto: Option<bool>,
    /// True only for the bot's active Main Coordinator thread.
    pub is_main: bool,
    /// Effective working directory for this thread (worker worktree/project cwd for Task threads,
    /// bot home path for normal/Main threads).
    pub cwd: String,
    /// Orchestration worker id when this thread mirrors a background Task worker.
    pub worker_id: Option<String>,
}

/// Bot identity handed to the host Chat view for the header and empty state
/// (old `buildPersona` / `botPersona` in 0.9.9 `index.ts`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotChatPersona {
    pub bot_id: String,
    pub name: String,
    pub role: String,
    pub avatar: String,
    pub accent_color: BotAccentColor,
    /// First prose paragraph of SOUL.md, truncated to 180 chars
    /// (`extractSoulDescription`), or `None` when SOUL.md has no body prose.
    pub subtitle: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotsViewEvent {
    /// Bring the host's Bots surface to the front from the shared sidebar.
    OpenBotsTab,
    /// Open the host chat surface on a bot thread.
    OpenBotChat { bot_id: String, session_id: String },
    /// Close the host chat session for a deleted bot thread.
    CloseBotChat { session_id: String },
    /// Continue an automation run in a (possibly new) chat thread.
    ContinueInChat {
        bot_id: String,
        session_id: String,
        run_id: String,
        text: Option<String>,
    },
    /// Hand a project to a bot (project menu / takeover modal).
    Takeover {
        bot_id: String,
        project_path: String,
        goal: String,
        fresh: bool,
    },
    /// Reveal a folder or file path (bot home, note, attachment).
    OpenPath(String),
    /// Open an external URL (PR status, attachment links).
    OpenUrl(String),
    /// Show a host-level toast or status message.
    Toast { message: String, error: bool },
    /// A new `needs_you` task appeared; host may raise attention/notification.
    AttentionNeedsYou { bot_id: String, item_id: String, title: String },
    /// Thread working state changed; host may track `bot:<id>` attention keys.
    ThreadActivity { bot_id: String, session_id: String, working: bool },
    /// Ask the host orchestration surface to run a worker action (diff / merge / clean / stop).
    WorkerAction { item_id: String, worker_id: String, action: String },
    /// Open the host orchestration worker overlay for this worker id.
    OpenWorker { worker_id: String },
    /// A snapshot refresh landed; host can resume work waiting on refreshed data.
    SnapshotUpdated,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThreadActivity {
    pub working: bool,
    pub attention: bool,
}

/// Attention transition kind raised by a bot chat thread (keyed by `bot:<bot_id>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotThreadNoticeKind {
    NeedsInput,
    Done,
}

/// Notification transition emitted by [`crate::state::BotsUiState::set_thread_activity`]
/// matching 0.9.9 `src/plugins/bots/index.ts:124-166`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotThreadNotice {
    pub bot_id: String,
    pub session_id: String,
    pub kind: BotThreadNoticeKind,
    pub body: &'static str,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BotsExternalEvent {
    Changed { reason: String },
    Wake(BotWakeEvent),
    AutomationProgress(BotAutomationProgressEvent),
    WorkspacesUpdated,
    ThreadActivity {
        bot_id: String,
        session_id: String,
        working: bool,
        attention: bool,
        announce: bool,
    },
    ModelCatalog { agent: BotAgent, models: Vec<mt_gpui_chat::model::types::ModelChoice> },
}

impl BotsExternalEvent {
    /// Parse a plugin event emitted by `mt-plugin-bots` (`host_spi::emit_plugin_event`).
    pub fn from_plugin_event(event: &str, payload: &Value) -> Option<Self> {
        match event {
            "changed" => {
                let reason = payload
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("changed")
                    .to_string();
                if reason == "workspaces_updated" {
                    return Some(Self::WorkspacesUpdated);
                }
                Some(Self::Changed { reason })
            }
            "workspaces_updated" | "workspaces-updated" => Some(Self::WorkspacesUpdated),
            "wake" => serde_json::from_value::<BotWakeEvent>(payload.clone())
                .ok()
                .map(Self::Wake),
            "automation-progress" | "automation_progress" => {
                serde_json::from_value::<BotAutomationProgressEvent>(payload.clone())
                    .ok()
                    .map(Self::AutomationProgress)
            }
            _ => None,
        }
    }

    pub fn is_terminal_progress(event: &BotAutomationProgressEvent) -> bool {
        matches!(
            event.phase,
            BotAutomationProgressPhase::Finished | BotAutomationProgressPhase::Failed
        )
    }
}

/// Clonable sender the host app keeps to push plugin events into a live view.
#[derive(Debug, Clone)]
pub struct BotsEventHandle {
    tx: flume::Sender<BotsExternalEvent>,
}

impl BotsEventHandle {
    pub fn new() -> (Self, flume::Receiver<BotsExternalEvent>) {
        let (tx, rx) = flume::unbounded();
        (Self { tx }, rx)
    }

    pub fn channel() -> (Self, flume::Receiver<BotsExternalEvent>) {
        Self::new()
    }

    pub fn from_sender(tx: flume::Sender<BotsExternalEvent>) -> Self {
        Self { tx }
    }

    pub fn sender(&self) -> flume::Sender<BotsExternalEvent> {
        self.tx.clone()
    }

    pub fn send(&self, event: BotsExternalEvent) -> bool {
        self.tx.send(event).is_ok()
    }
}
