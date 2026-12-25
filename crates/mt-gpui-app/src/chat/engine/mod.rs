//! Pure chat session state machine, protocol event mapping, approval routing,
//! queue controls and view-sync planning.
//!
//! This module has no GPUI or process dependencies: it can be unit-tested on a
//! plain cargo test run without a window or GPU. The GPUI controller in
//! [`super::controller`] executes the [`Effect`]s this module produces.

use std::collections::{HashMap, HashSet, VecDeque};

use mt_gpui_chat::model::approval::TuiPermissionPrompt;
use mt_gpui_chat::model::capabilities::ChatCapabilities;
use mt_gpui_chat::model::mcp_panel::McpPanelState;
use mt_gpui_chat::model::protocol::{ControlTracker, RewindFilesResult};
use mt_gpui_chat::model::reply::ChatReplyRef;
use mt_gpui_chat::model::resources::{LoadedResources, PiUpdates};
use mt_gpui_chat::model::rpc::ForkMessage;
use mt_gpui_chat::model::session::{ChatDrafts, PromptHistory};
use mt_gpui_chat::model::task_dock::TaskDockState;
use mt_gpui_chat::model::timeline::ChatToolState;
use mt_gpui_chat::model::types::{
    ChatBackgroundTask, ChatCommand, ChatImage, ChatPermission, ChatRowModel, ChatUsage, ModelChoice,
};
use mt_gpui_chat::view::state::{ChatMessage, MessageStatus, Role};
use mt_gpui_chat::view::subagent::{
    finish_subagent, is_subagent_tool, subagent_run_from_args, subagent_tokens,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

mod approval;
mod commands;
mod helpers;
mod protocol;
mod queue;
mod responses;
mod view_sync;
mod hot_state;
#[cfg(test)]
mod engine_tests;
#[cfg(test)]
mod engine_regression_tests;

pub use approval::{abort_line, MCP_STATUS_REQUEST_ID};
pub(crate) use commands::preserve_turn_metadata;
pub use commands::{
    compact_start_notice, fork_target_spec, load_conversation_history_messages,
    load_history_before_watermark, parse_own_command, resolve_fork_point, strip_for_edit,
    DeliveryStatus, LoadedHistory, OwnCommand,
};
pub use helpers::extract_text;
pub use view_sync::{
    apply_snapshot, common_message_prefix, plan_view_diff, plan_view_diff_for_state,
    prompt_payload, validate_send_text, ChatSnapshot, MessageDiff, ViewDiff,
};

use helpers::{
    legacy_tool_line, result_images, structured_details, truncate,
};

pub use super::session_rules::{fresh_spec, side_spec, side_tab_id, AgentKind};

/// One message waiting in the local GPUI queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueEntry {
    pub id: String,
    pub text: String,
    pub images: Vec<ChatImage>,
}

/// One parsed interactive clarifying question (Claude `AskUserQuestion` or Codex `requestUserInput`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserQuestionItem {
    pub id: String,
    pub question: String,
    pub header: Option<String>,
    pub options: Vec<String>,
    pub multi_select: bool,
}

/// Which backend request an approval prompt is answering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ApprovalKind {
    /// Pi's `extension_ui_request` (select/confirm/input/editor).
    PiExtension { request_id: String, method: String },
    /// Claude's control-channel `can_use_tool` request.
    ClaudePermission {
        request_id: String,
        tool: String,
        input: Value,
    },
    /// Claude's `AskUserQuestion` interactive multi-question prompt.
    ClaudeQuestion {
        request_id: String,
        input: Value,
        questions: Vec<UserQuestionItem>,
        index: usize,
        answers: serde_json::Map<String, Value>,
    },
    /// Codex app-server JSON-RPC server request.
    CodexServer {
        rpc_id: Value,
        method: String,
        params: Value,
    },
    /// Codex's `item/tool/requestUserInput` interactive multi-question prompt.
    CodexUserInput {
        rpc_id: Value,
        questions: Vec<UserQuestionItem>,
        index: usize,
        answers: serde_json::Map<String, Value>,
    },
}

/// The active approval prompt plus the backend context needed to answer it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingApproval {
    pub kind: ApprovalKind,
    pub prompt: TuiPermissionPrompt,
    pub title: String,
}

/// Backend work produced by a pure state transition. The controller executes
/// these off the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Send a user prompt using the agent's wire protocol.
    SendPrompt { agent: AgentKind, text: String },
    /// Send a user prompt carrying one or more base64 images.
    SendPromptImages {
        agent: AgentKind,
        text: String,
        images: Vec<ChatImage>,
    },
    /// Send one raw JSON line to the process.
    SendLine(String),
    /// Ask the process to abort the current turn (None means close the process).
    Abort { line: Option<String> },
    /// Close the session's process.
    Close { reason: String },
}

/// A prompt captured before Codex has confirmed its thread id.
#[derive(Debug, Clone)]
pub struct PendingCodexTurn {
    pub text: String,
    pub images: Vec<ChatImage>,
    pub send_id: String,
}
/// An optimistically echoed user prompt awaiting wire confirmation so normal sends
/// are not duplicated while mid-turn steers render at the exact wire boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EchoedUser {
    pub text: String,
    pub images: Vec<ChatImage>,
    pub queued: bool,
}

/// An in-flight Codex `turn/steer` request awaiting its wire `userMessage` item or RPC ack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PendingCodexSteer {
    pub req_id: u64,
    pub text: String,
    pub images: Vec<ChatImage>,
    pub accepted: bool,
}
/// One live chat session's pure state.
#[derive(Debug, Clone)]
pub struct ChatSessionState {
    pub tab_id: String,
    pub bot_id: Option<String>,
    pub title: String,
    pub agent: AgentKind,
    pub cwd: String,
    pub messages: Vec<ChatMessage>,
    pub busy: bool,
    pub status: String,
    pub error: Option<String>,
    pub exited: Option<Option<i32>>,
    pub approval: Option<PendingApproval>,
    pub queue: Vec<QueueEntry>,
    pub queue_paused: bool,
    pub pending_send_now: Option<QueueEntry>,
    /// Pi's `message_update` `messageId` is implicit; this tracks the open
    /// assistant stream for Claude's `streamed_text` de-duplication.
    pub streamed_text: String,
    pub stream_model: Option<ChatRowModel>,
    /// Current reasoning row key (Pi/Claude); reset on each assistant message.
    pub current_reasoning_key: String,
    /// True when thinking deltas already opened a reasoning row for this message.
    pub reasoning_streamed: bool,
    /// Codex reasoning rows already streamed by item/block key.
    pub streamed_reasoning: HashSet<String>,
    pub reasoning_seq: u64,
    pub next_tool_id: u64,
    pub tool_names: HashMap<String, String>,
    pub mcp_note: String,
    pub mcp_rows: Vec<String>,
    pub side: bool,
    pub side_ordinal: usize,
    /// Side-chat parent tab id (one side chat per parent is kept open).
    pub side_parent: Option<String>,
    pub started: bool,
    /// Archived transcript opened read-only (no live or resumable session).
    pub archived: bool,
    /// Live background tasks published by Pi (`mt-subagents`) / Claude.
    pub background_tasks: Vec<ChatBackgroundTask>,
    /// Claude `task_id` -> `resolvedModel` learned from Agent tool results; survives roster refreshes.
    pub background_task_models: HashMap<String, String>,
    /// Task Dock snapshots (open goal or latest todo list) from tool results.
    pub task_dock: TaskDockState,
    // ------------------------------------------------ parity state (0.9.9)
    /// The model id the picker last chose (Claude alias/id, Codex id, Pi id).
    pub model: Option<String>,
    /// Pi-only provider for the selected model.
    pub provider: Option<String>,
    /// Claude/Codex reasoning effort, or Pi's thinking level mirrored here.
    pub effort: Option<String>,
    /// Permission mode applied for Claude/Codex (none for Pi).
    pub permission: ChatPermission,
    /// Pi's reported thinking level and the model's ladder.
    pub thinking_level: Option<String>,
    pub thinking_levels: Vec<String>,
    /// Effort ladder for Claude/Codex (per selected model when known).
    pub effort_levels: Vec<String>,
    /// Model catalog for the picker.
    pub models: Vec<ModelChoice>,
    /// Slash command catalog the agent reported (`get_commands` etc).
    pub reported_commands: Vec<ChatCommand>,
    /// Capabilities (MCP servers + skills) merged across sources.
    pub capabilities: ChatCapabilities,
    /// `/mcp` panel state machine.
    pub mcp_panel: McpPanelState,
    /// Pending Claude control requests (correlation + timeouts).
    pub controls: ControlTracker,
    /// Session/conversation id (Claude uuid, Pi session id, Codex thread id).
    pub conversation_id: Option<String>,
    pub session_file: Option<String>,
    /// Launch flags carried across restarts (Claude `--effort`, Pi `--thinking`).
    pub extra_args: Vec<String>,
    /// `titleAuto`: None = unnamed, Some(true) = auto, Some(false) = hand rename.
    pub title_auto: Option<bool>,
    /// Draft tabs for this session.
    pub drafts: ChatDrafts,
    /// Reply strip target (the next prompt answers this message).
    pub reply_target: Option<ChatReplyRef>,
    /// Prompt recall history.
    pub history: PromptHistory,
    /// One-shot composer text the workspace should push into the view.
    pub pending_composer: Option<String>,
    /// Last mirrored composer text (for draft persistence).
    pub composer_text: String,
    /// Result of the last Claude `rewind_files` control answer.
    pub last_rewind_files: Option<RewindFilesResult>,
    /// True when `last_rewind_files` answered a dry-run probe (not an actual revert).
    pub last_rewind_files_probe: bool,
    /// True when the control request itself failed (success=false); the old
    /// `rewindFiles` promise rejected and the rewind path says "Restoring files failed".
    pub last_rewind_files_failed: bool,
    /// Pi's `get_fork_messages` answer, kept between the request and the cut.
    pub fork_messages: Vec<ForkMessage>,
    /// A fork target the host should open in a new tab (consumed by workspace).
    pub pending_fork: Option<mt_gpui_chat::model::fork::ForkTarget>,
    /// Text the pending Codex fork should carry into the new tab's draft.
    pub pending_fork_text: String,
    /// Codex thread id (mirrors `conversation_id` when known from the stream).
    pub codex_thread_id: Option<String>,
    /// Codex developer instructions returned by ChatProcessInfo, needed for
    /// thread/start and thread/resume params.
    pub codex_developer_instructions: Option<String>,
    /// Pending Codex rewind bookkeeping (request id -> fallback drop count).
    pub pending_codex_rewind: Option<(u64, usize)>,
    /// Turn waiting for thread/start or thread/resume to confirm the thread id.
    pub pending_codex_turn: Option<PendingCodexTurn>,
    /// Pending Codex fork request id (answer carries the new thread id).
    pub pending_codex_fork: Option<u64>,
    /// Address of a GitHub/extension style link the panel asked to open.
    pub pending_open_url: Option<String>,
    /// Last sent prompt text (for retry).
    pub last_sent_text: Option<String>,
    /// Pending Codex JSON-RPC requests (id -> method) awaiting answers.
    pub codex_requests: Vec<(u64, String)>,
    /// Optimistic picks kept so a refused control request can revert them.
    pub pending_model_revert: Option<Option<String>>,
    pub pending_permission_revert: Option<ChatPermission>,
    pub pending_effort_revert: Option<Option<String>>,
    pub pending_effort_extra_args_revert: Option<Vec<String>>,
    next_queue_id: u64,
    pub(crate) next_command_id: u64,
    // ------------------------------------------------ 0.9.9 remaining parity
    /// The durable delivery ledger (send attempts, held rows, queue pause).
    pub delivery: mt_gpui_chat::model::delivery::DeliveryStore,
    /// One-ask-per-directory guard for the at-rest `/` probe.
    pub at_rest: mt_gpui_chat::model::at_rest::AtRestCatalog,
    pub at_rest_commands: Vec<ChatCommand>,
    pub at_rest_notice: String,
    /// Latest provider usage report (measured context ring).
    pub usage: Option<ChatUsage>,
    /// Last measured output speed, kept even before usage exists or across stats refreshes.
    pub pending_tps: Option<f64>,
    /// Streaming speed clock: first delta, last delta, message start (epoch ms).
    pub speed_started_ms: Option<u64>,
    pub speed_first_ms: Option<u64>,
    /// Claude turn generation time banked across API messages (matches 0.9.9's `apiGenerationMs`).
    pub speed_banked_ms: f64,
    pub speed_last_ms: Option<u64>,
    /// Start of the live turn in progress (reuses the user row stamp); taken on settle.
    pub live_turn_started_ms: Option<i64>,
    /// Last `/context` report lines.
    pub context_report: Vec<String>,
    /// pi's system-message sections and tool declarations for `/context`.
    pub context_sections: Vec<(String, String)>,
    pub context_tools: Vec<Value>,
    /// Credential refusal notice (pi login facts).
    pub signin_notice: Option<String>,
    /// Loaded Pi resources and update boxes (`/skills`, update card).
    pub resources: Option<LoadedResources>,
    pub updates: Option<PiUpdates>,
    pub resources_note: String,
    pub updates_note: String,
    /// CLI version/account facts from `agent_status` (`--version`).
    pub agent_status: Option<mt_core::agents::AgentStatus>,
    /// One-shot guard for the per-tab CLI status probe.
    pub agent_status_probed: bool,
    /// Directory the startup resource/update probes were last fired for.
    pub resources_probed_cwd: String,
    pub updates_probed_cwd: String,
    /// Read-only terminal Pi journal follower.
    pub follow: mt_gpui_chat::model::journal::FollowState,
    /// Read-only terminal Claude/Codex transcript follower.
    pub transcript_follow: mt_gpui_chat::model::transcript_follow::TranscriptFollow,
    /// Two-hop Pi fork waiting for its process to boot.
    pub boot_fork: Option<mt_gpui_chat::model::fork::BootFork>,
    /// Codex turn ids in start order (`turn/started`), for the rewind/fork
    /// position fallback when a row carries no turn id.
    pub codex_turns: Vec<String>,
    pub(crate) pending_send: Option<String>,
    pub(crate) next_send_seq: u64,
    /// Dismissible composer hint bar (Pi credential refusal / Claude permission denied).
    pub hint_bar: Option<mt_gpui_chat::view::ChatHintBar>,
    /// Claude tools the user granted "Allow always" for this session.
    pub claude_allow_always: HashSet<String>,
    /// True once Claude's `generate_session_title` has been requested for the first prompt.
    pub claude_title_requested: bool,
    /// Active Codex turn id (`turn/started`), cleared on `turn/completed`.
    pub current_codex_turn_id: Option<String>,
    /// True when stop was requested on Codex before `turn/started` named the turn id.
    pub codex_interrupt_requested: bool,
    /// Last non-retry Codex `error` message seen during a turn (drawn once on `turn/completed(failed)`).
    pub codex_last_error: Option<String>,
    /// True when Pi `turn_end` reported `stopReason == "error"` for the active turn.
    pub pi_turn_failed: bool,
    /// True while Pi queue draining is held (`hold_queue` / `release_queue`).
    pub pi_queue_held: bool,
    /// In-flight Pi `clear_queue` request id initiated to drain after `agent_settled`.
    pub pi_drain_clear_id: Option<String>,
    /// True when an in-flight Pi `new_session` was initiated by `rewind_pi` (not `/new`).
    pub pi_new_session_is_rewind: bool,
    pub pending_pi_resume: Option<(String, String)>, // in-flight Pi /resume target (id, path)
    /// Set after rewind completes so workspace triggers transcript replay.
    pub pending_history_replay: bool,
    /// Set when a Pi turn settles so workspace polls `get_session_stats`.
    pub needs_pi_stats_refresh: bool,
    /// True once Pi answered `get_state` (readiness guard).
    pub pi_ready: bool,
    /// True when a hot reattach deferred non-essential startup probes until the turn settles.
    pub(super) handshake_deferred: bool,
    /// True while a manual or automatic context compaction is running.
    pub compacting: bool,
    /// True once the current compaction's outcome (summary or error) has been reported.
    pub(super) compact_reported: bool,
    /// True when an in-flight Pi compaction was triggered manually via `/compact`.
    pub(super) pi_manual_compacting: bool,
    /// True when `/compact` was requested on Codex before `codex_thread_id` arrived.
    pub(super) pending_codex_compact: bool,
    /// True when Codex emitted `thread/tokenUsage/updated` during the active compaction.
    pub(super) codex_compaction_usage_updated: bool,
    /// Optimistically echoed Pi/Codex prompts awaiting wire user-message confirmation.
    pub(super) echoed_users: VecDeque<EchoedUser>,
    /// In-flight Pi `prompt` request ids sent with `streamingBehavior: "steer"`.
    pub(super) pi_steer_request_ids: HashSet<String>,
    /// Codex `userMessage` item ids already processed across `item/started` / `item/completed`.
    pub(super) seen_codex_user_items: HashSet<String>,
    /// In-flight Codex `turn/steer` requests awaiting `userMessage` or next assistant boundary.
    pub(super) pending_codex_steers: VecDeque<PendingCodexSteer>,
}

impl ChatSessionState {
    pub fn new(tab_id: impl Into<String>, agent: AgentKind, cwd: impl Into<String>) -> Self {
        let mut state = Self {
            tab_id: tab_id.into(),
            bot_id: None,
            title: "New chat".to_string(),
            agent,
            cwd: cwd.into(),
            messages: Vec::new(),
            busy: false,
            status: "Starting…".to_string(),
            error: None,
            exited: None,
            approval: None,
            queue: Vec::new(),
            queue_paused: false,
            pending_send_now: None,
            streamed_text: String::new(),
            stream_model: None,
            current_reasoning_key: String::new(),
            reasoning_streamed: false,
            streamed_reasoning: HashSet::new(),
            reasoning_seq: 0,
            next_tool_id: 0,
            tool_names: HashMap::new(),
            mcp_note: String::new(),
            mcp_rows: Vec::new(),
            side: false,
            side_ordinal: 0,
            side_parent: None,
            started: false,
            archived: false,
            background_tasks: Vec::new(),
            background_task_models: HashMap::new(),
            task_dock: TaskDockState::default(),
            model: None,
            provider: None,
            effort: None,
            permission: agent
                .default_permission()
                .and_then(ChatPermission::parse)
                .unwrap_or(ChatPermission::AcceptEdits),
            thinking_level: None,
            thinking_levels: Vec::new(),
            effort_levels: Vec::new(),
            models: Vec::new(),
            reported_commands: Vec::new(),
            capabilities: ChatCapabilities::default(),
            mcp_panel: McpPanelState::new(),
            controls: ControlTracker::new(),
            conversation_id: None,
            session_file: None,
            extra_args: Vec::new(),
            title_auto: None,
            drafts: ChatDrafts::new(),
            reply_target: None,
            history: PromptHistory::new(),
            pending_composer: None,
            composer_text: String::new(),
            last_rewind_files: None,
            last_rewind_files_probe: false,
            last_rewind_files_failed: false,
            fork_messages: Vec::new(),
            pending_fork: None,
            pending_fork_text: String::new(),
            codex_thread_id: None,
            codex_developer_instructions: None,
            pending_codex_rewind: None,
            pending_codex_turn: None,
            pending_codex_fork: None,
            pending_open_url: None,
            last_sent_text: None,
            codex_requests: Vec::new(),
            pending_model_revert: None,
            pending_permission_revert: None,
            pending_effort_revert: None,
            pending_effort_extra_args_revert: None,
            next_queue_id: 1,
            next_command_id: 1,
            delivery: mt_gpui_chat::model::delivery::DeliveryStore::new(
                String::new(),
                agent.command(),
                None,
            ),
            at_rest: mt_gpui_chat::model::at_rest::AtRestCatalog::new(),
            at_rest_commands: Vec::new(),
            at_rest_notice: String::new(),
            usage: None,
            pending_tps: None,
            speed_started_ms: None,
            speed_first_ms: None,
            speed_banked_ms: 0.0,
            speed_last_ms: None,
            live_turn_started_ms: None,
            context_report: Vec::new(),
            context_sections: Vec::new(),
            context_tools: Vec::new(),
            signin_notice: None,
            resources: None,
            updates: None,
            resources_note: String::new(),
            updates_note: String::new(),
            agent_status: None,
            agent_status_probed: false,
            resources_probed_cwd: String::new(),
            updates_probed_cwd: String::new(),
            follow: mt_gpui_chat::model::journal::FollowState::new(),
            transcript_follow: mt_gpui_chat::model::transcript_follow::TranscriptFollow::new(),
            boot_fork: None,
            codex_turns: Vec::new(),
            pending_send: None,
            next_send_seq: 0,
            hint_bar: None,
            claude_allow_always: HashSet::new(),
            claude_title_requested: false,
            current_codex_turn_id: None,
            codex_interrupt_requested: false,
            codex_last_error: None,
            pi_turn_failed: false,
            pi_queue_held: false,
            pi_drain_clear_id: None,
            pi_new_session_is_rewind: false, pending_pi_resume: None,
            pending_history_replay: false,
            needs_pi_stats_refresh: false,
            pi_ready: false,
            handshake_deferred: false,
            compacting: false,
            compact_reported: false,
            pi_manual_compacting: false,
            pending_codex_compact: false,
            codex_compaction_usage_updated: false,
            echoed_users: VecDeque::new(),
            pi_steer_request_ids: HashSet::new(),
            seen_codex_user_items: HashSet::new(),
            pending_codex_steers: VecDeque::new(),
        };
        // The ledger's tab id is the session's own tab id; the field is set here
        // because `tab_id` was moved into the struct literal above.
        state.delivery = mt_gpui_chat::model::delivery::DeliveryStore::new(
            state.tab_id.clone(),
            agent.command(),
            None,
        );
        state
    }

    pub fn header_title(&self) -> String {
        if self.title.trim().is_empty() { "Chat".into() } else { self.title.clone() }
    }

    pub fn status_label(&self) -> String {
        if self.approval.is_some() { return "Waiting for approval".into(); }
        if let Some(e) = &self.error { return format!("Error: {e}"); }
        if let Some(code) = self.exited {
            return code.map_or_else(|| "Exited".into(), |c| format!("Exited (code {c})"));
        }
        if self.busy { return if self.compacting { "Compacting…".into() } else { "Working…".into() }; }
        if !self.status.trim().is_empty() { return self.status.clone(); }
        "Idle".into()
    }

    pub fn header_line(&self) -> String { format!("{} · {} · {}", self.header_title(), self.agent.label(), self.status_label()) }
    pub fn cwd_label(&self) -> String { if self.cwd.trim().is_empty() { "no working directory".into() } else { self.cwd.clone() } }
    pub fn model_display_name(&self) -> Option<String> {
        let id = self.model.as_deref()?;
        Some(self.current_model_choice().map(|m| m.name.clone()).unwrap_or_else(|| id.into()))
    }
    pub fn is_running(&self) -> bool { self.started && self.exited.is_none() }
    pub fn tps(&self) -> Option<f64> { self.usage.as_ref().and_then(|u| u.tps).or(self.pending_tps) }
    pub(super) fn reset_conversation_state(&mut self) {
        self.usage = None; self.pending_tps = None; self.live_turn_started_ms = None;
        self.speed_banked_ms = 0.0;
        self.messages.clear();
        self.task_dock = Default::default();
        self.compacting = false; self.compact_reported = false; self.pi_manual_compacting = false; self.codex_compaction_usage_updated = false;
        self.pending_codex_compact = false;
        self.clear_user_echo_tracking();
    }

    fn add_message(&mut self, role: Role, text: impl Into<String>, status: MessageStatus) {
        self.messages.push(ChatMessage::new(role, text).with_status(status).with_timestamp_ms(Self::now_ms_u64() as i64));
    }

    pub(crate) fn now_ms_u64() -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
    }
    fn now_ms() -> f64 { Self::now_ms_u64() as f64 }

    /// Locate the user row that opened the active timed turn, or `None` when no
    /// user turn is being timed (e.g. `/compact` or a late result). Never falls
    /// back to the last user row, which could belong to an earlier turn.
    fn turn_user_index(&self, started: Option<i64>) -> Option<usize> {
        let started = started?;
        self.messages.iter().rposition(|m| m.role == Role::User && !m.steer && m.timestamp_ms == Some(started))
    }

    /// The agent's own clock for the active turn; it wins over row timestamps.
    fn note_turn_duration(&mut self, ms: f64) {
        if !ms.is_finite() || ms <= 0.0 { return; }
        let Some(started) = self.live_turn_started_ms else { return; };
        let Some(index) = self.turn_user_index(Some(started)) else { return; };
        let value = ms.round() as i64;
        let user = &mut self.messages[index];
        user.duration_ms = Some(user.duration_ms.map_or(value, |old| old.max(value)));
    }

    /// Fallback when the agent reported no `turn_duration`: bound the turn from
    /// the user row's start stamp to the moment the turn settled.
    fn finish_turn_clock(&mut self) {
        let Some(started) = self.live_turn_started_ms.take() else { return; };
        let now = Self::now_ms_u64() as i64;
        let Some(index) = self.turn_user_index(Some(started)) else { return; };
        let user = &mut self.messages[index];
        if user.timestamp_ms.is_none() { user.timestamp_ms = Some(started); }
        let elapsed = now.saturating_sub(started).max(0);
        user.duration_ms = Some(user.duration_ms.map_or(elapsed, |old| old.max(elapsed)));
    }

    fn speed_clock_open(&mut self) {
        self.speed_started_ms = Some(Self::now_ms_u64());
        self.speed_first_ms = None;
        self.speed_last_ms = None;
    }
    fn speed_clock_delta(&mut self) {
        let now = Self::now_ms_u64();
        self.speed_started_ms.get_or_insert(now);
        self.speed_first_ms.get_or_insert(now);
        self.speed_last_ms = Some(now);
    }
    fn speed_clock_reset(&mut self) {
        self.speed_started_ms = None;
        self.speed_first_ms = None;
        self.speed_last_ms = None;
    }
    /// Bank the open API message's generation window into `speed_banked_ms` (Claude multi-request turns).
    pub(super) fn bank_speed_window(&mut self) {
        if let Some(ms) = self.speed_elapsed_ms(None) { self.speed_banked_ms += ms; }
        self.speed_clock_reset();
    }
    fn speed_elapsed_ms(&self, fallback: Option<f64>) -> Option<f64> {
        let begin = self.speed_first_ms.or(self.speed_started_ms)?;
        let window = match (self.speed_first_ms, self.speed_last_ms) {
            (Some(f), Some(l)) if l > f => (l - f) as f64,
            _ => 0.0,
        };
        let elapsed = if window > 100.0 { window }
            else if let Some(fb) = fallback { fb }
            else { Self::now_ms_u64().saturating_sub(begin) as f64 };
        (elapsed > 0.0).then_some(elapsed)
    }
    fn speed_apply(&mut self, output: f64, fallback_elapsed_ms: Option<f64>) -> Option<f64> {
        let tps = (output > 0.0).then(|| self.speed_elapsed_ms(fallback_elapsed_ms).map(|e| output / (e / 1000.0))).flatten();
        if let Some(v) = tps { self.apply_tps(v); }
        self.speed_clock_reset();
        tps
    }
    fn speed_apply_live(&mut self, output: f64) {
        if output > 0.0 {
            if let Some(e) = self.speed_elapsed_ms(None) { self.apply_tps(output / (e / 1000.0)); }
        }
    }
    fn apply_tps(&mut self, tps: f64) {
        self.pending_tps = Some(tps);
        if let Some(u) = self.usage.as_mut() { u.tps = Some(tps); }
    }
    fn set_usage(&mut self, mut parsed: ChatUsage) {
        if parsed.tps.is_none() { parsed.tps = self.usage.as_ref().and_then(|u| u.tps).or(self.pending_tps); }
        self.usage = Some(parsed);
    }
    pub(super) fn apply_compacted_tokens(&mut self, post_tokens: u64) {
        if post_tokens == 0 { return; }
        let known = self.usage.as_ref().map(|u| u.window as u64).filter(|w| *w > 0);
        let window = self.resolve_context_window(known) as f64;
        let context = post_tokens as f64;
        let percent = ((context / window.max(1.0)) * 100.0).round().min(100.0);
        let prev = self.usage.as_ref();
        self.set_usage(ChatUsage {
            context,
            window,
            percent,
            input: prev.map_or(context, |u| u.input),
            output: prev.map_or(0.0, |u| u.output),
            cache_read: prev.map_or(0.0, |u| u.cache_read),
            cache_write: prev.map_or(0.0, |u| u.cache_write),
            tps: prev.and_then(|u| u.tps),
            cache_hit_rate: prev.and_then(|u| u.cache_hit_rate),
            estimated: Some(false),
        });
    }

    pub(super) fn mark_codex_compacted_usage(&mut self, payload: Option<&Value>) {
        let updated = std::mem::take(&mut self.codex_compaction_usage_updated);
        let post = payload.map_or(0, |p| {
            ["postTokens", "post_tokens", "estimatedTokensAfter", "tokensAfter", "tokens_after"]
                .into_iter()
                .map(|k| responses::json_token_count(p.get(k)))
                .find(|&n| n > 0)
                .unwrap_or(0)
        });
        if post > 0 {
            self.apply_compacted_tokens(post);
        } else if !updated {
            if let Some(u) = self.usage.as_mut() {
                u.estimated = Some(true);
            }
        }
    }

    fn replace_background_tasks(&mut self, tasks: &Value) {
        let Some(items) = tasks.as_array() else { self.background_tasks.clear(); return; };
        let now = Self::now_ms();
        self.background_tasks = items.iter().filter_map(|item| {
            let o = item.as_object()?;
            let id = o.get("task_id").or_else(|| o.get("id")).and_then(Value::as_str).unwrap_or("").trim();
            if id.is_empty() { return None; }
            let description = o.get("description").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Background task").into();
            let kind = o.get("task_type").or_else(|| o.get("type")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("task").into();
            let model = self.background_task_models.get(id).cloned();
            let started_at = self.background_tasks.iter().find(|t| t.id == id).map_or(now, |t| t.started_at);
            Some(ChatBackgroundTask { id: id.into(), description, kind, model, started_at })
        }).collect();
    }

    pub fn add_system(&mut self, text: impl Into<String>) { self.add_message(Role::System, text, MessageStatus::Complete); }
    pub fn add_error(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.error = Some(text.clone());
        self.add_message(Role::System, format!("Error: {text}"), MessageStatus::Error);
    }

    fn current_row_model(&self) -> Option<ChatRowModel> { ChatRowModel::clean(match self.agent { AgentKind::Pi => self.provider.as_deref(), AgentKind::Claude => Some("claude"), AgentKind::Codex => Some("codex") }, self.model.as_deref()?) }
    pub fn fill_row_models(&mut self, rows: &mut [ChatMessage]) {
        let Some(model) = self.current_row_model() else { return; };
        for row in rows.iter_mut().filter(|m| m.role == Role::Assistant && m.model.is_none()) { row.model = Some(model.clone()); }
    }
    pub fn sync_streaming_assistant_model(&mut self) {
        if let (Some(model), Some(row)) = (self.stream_model.clone(), self.messages.iter_mut().rev().find(|m| m.role == Role::Assistant && m.status == MessageStatus::Streaming)) { row.model = Some(model); }
    }

    pub fn push_assistant_delta(&mut self, delta: &str) { self.push_assistant_delta_with_id(None, delta); }
    pub fn push_assistant_delta_with_id(&mut self, id: Option<&str>, delta: &str) {
        if delta.is_empty() { return; }
        let id = id.filter(|v| !v.is_empty());
        let now = Self::now_ms_u64() as i64;
        let matches_last = self.messages.last().is_some_and(|m| {
            m.role == Role::Assistant && m.status == MessageStatus::Streaming && (id.is_none() || m.id.is_none() || m.id.as_deref() == id)
        });
        if !matches_last {
            let mut row = ChatMessage::new(Role::Assistant, "").with_status(MessageStatus::Streaming).with_timestamp_ms(now);
            row.model = self.stream_model.clone().or_else(|| self.current_row_model());
            if let Some(id) = id { row = row.with_id(id); }
            self.messages.push(row);
        }
        if let Some(last) = self.messages.last_mut() {
            if last.id.is_none() { if let Some(id) = id { last.id = Some(id.into()); } }
            last.text.push_str(delta);
            last.status = MessageStatus::Streaming;
            last.timestamp_ms = Some(now);
        }
        self.busy = true;
    }

    pub fn finish_streaming(&mut self, status: MessageStatus) {
        if let Some(last) = self.messages.iter_mut().rev().find(|m| m.role == Role::Assistant && m.status == MessageStatus::Streaming) {
            last.status = status;
        }
    }

    fn begin_reasoning_message(&mut self) {
        self.reasoning_seq += 1;
        self.current_reasoning_key = format!("reasoning:{}", self.reasoning_seq);
        self.reasoning_streamed = false;
    }

    pub fn push_reasoning_key(&mut self, key: &str, delta: &str) {
        if delta.is_empty() { return; }
        let now = Self::now_ms_u64() as i64;
        if let Some(row) = self.messages.iter_mut().rev().find(|m| m.role == Role::Reasoning && m.id.as_deref() == Some(key)) {
            row.text.push_str(delta);
            row.status = MessageStatus::Streaming;
            row.timestamp_ms = Some(now);
        } else {
            self.messages.push(ChatMessage::new(Role::Reasoning, delta).with_id(key).with_status(MessageStatus::Streaming).with_timestamp_ms(now));
        }
        self.busy = true;
    }

    pub fn push_reasoning_delta(&mut self, delta: &str) {
        if delta.is_empty() { return; }
        if self.current_reasoning_key.is_empty() { self.begin_reasoning_message(); }
        let key = self.current_reasoning_key.clone();
        self.push_reasoning_key(&key, delta);
        self.reasoning_streamed = true;
    }

    pub fn push_reasoning_block(&mut self, key: &str, text: &str) {
        if text.is_empty() { return; }
        let now = Self::now_ms_u64() as i64;
        if let Some(row) = self.messages.iter_mut().find(|m| m.role == Role::Reasoning && m.id.as_deref() == Some(key)) {
            row.text = text.into();
            row.status = MessageStatus::Complete;
            row.timestamp_ms = Some(now);
        } else {
            self.messages.push(ChatMessage::new(Role::Reasoning, text).with_id(key).with_status(MessageStatus::Complete).with_timestamp_ms(now));
        }
    }

    pub fn finish_reasoning_key(&mut self, key: &str, text: &str) {
        if let Some(row) = self.messages.iter_mut().find(|m| m.role == Role::Reasoning && m.id.as_deref() == Some(key)) {
            if !text.is_empty() { row.text = text.into(); }
            row.status = MessageStatus::Complete;
        } else if !text.is_empty() {
            self.push_reasoning_block(key, text);
        }
    }

    pub fn finish_reasoning(&mut self, status: MessageStatus) {
        for row in self.messages.iter_mut().filter(|m| m.role == Role::Reasoning && m.status == MessageStatus::Streaming) {
            row.status = status;
        }
    }

    /// Settle every row that could still look active to a viewer: any row still
    /// in `Streaming` (assistant, reasoning, tool, or system) and any tool row
    /// whose structured state still says `running`. Only call when the whole
    /// turn or session has ended or when applying stored history — never on
    /// mid-turn message updates where parallel tools are still running.
    pub(super) fn settle_running(&mut self) {
        for row in &mut self.messages {
            if row.status == MessageStatus::Streaming {
                row.status = MessageStatus::Complete;
            }
            if let Some(tool) = row.tool.as_mut() {
                tool.running = false;
            }
        }
    }

    fn find_tool_index(&self, id: &str) -> Option<usize> {
        self.messages.iter().rposition(|m| {
            m.role == Role::Tool && m.tool.as_ref().is_some_and(|t| if id.is_empty() { t.running } else { t.id == id })
        })
    }

    fn tool_args_for(&self, id: &str) -> Option<Value> {
        self.messages.iter().rev().find_map(|m| {
            (m.role == Role::Tool).then(|| m.tool.as_ref().filter(|t| t.id == id).and_then(|t| t.args.clone())).flatten()
        })
    }

    pub fn start_tool(&mut self, id: Option<&str>, name: &str, args: Option<&Value>) -> usize {
        let tool_name = if name.trim().is_empty() { "tool" } else { name };
        let now = Self::now_ms_u64() as i64;
        let id = id.filter(|v| !v.trim().is_empty()).map(str::to_string).unwrap_or_else(|| {
            self.next_tool_id += 1;
            format!("tool:{}", self.next_tool_id)
        });
        self.tool_names.insert(id.clone(), tool_name.into());
        if let Some(index) = self.messages.iter().rposition(|m| m.role == Role::Tool && m.tool.as_ref().is_some_and(|t| t.id == id)) {
            let msg = &mut self.messages[index];
            if let Some(t) = msg.tool.as_mut() {
                if t.name.trim().is_empty() { t.name = tool_name.into(); }
                if let Some(a) = args { t.args = Some(a.clone()); }
                t.running = true;
            }
            msg.status = MessageStatus::Streaming;
            msg.timestamp_ms = Some(now);
            if msg.subagent.is_none() { msg.subagent = subagent_run_from_args(tool_name, args); }
            return index;
        }
        let mut tool = ChatToolState::new(id, tool_name);
        tool.args = args.cloned();
        let mut row = ChatMessage::new(Role::Tool, legacy_tool_line(tool_name, args)).with_status(MessageStatus::Streaming).with_tool(tool).with_timestamp_ms(now);
        if let Some(run) = subagent_run_from_args(tool_name, args) { row = row.with_subagent(run); }
        self.messages.push(row);
        self.messages.len() - 1
    }

    pub fn update_tool_partial(&mut self, id: &str, name: &str, output: &str) {
        let Some(index) = self.find_tool_index(id) else { return; };
        let msg = &mut self.messages[index];
        if let Some(t) = msg.tool.as_mut() {
            if t.name.trim().is_empty() && !name.trim().is_empty() { t.name = name.into(); }
            t.output = mt_gpui_chat::model::timeline::cap_tool_output(output);
        }
        msg.text = format!("Tool: {}", truncate(output, 400));
        if let Some(run) = msg.subagent.as_mut() {
            run.set_reply(output, false);
            if let Some(tok) = subagent_tokens(output) { run.tokens = Some(tok); }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_tool(&mut self, id: Option<&str>, name: &str, args: Option<&Value>, result: Option<&Value>, output: String, is_error: bool) {
        let tool_name = if name.trim().is_empty() {
            self.tool_names.get(id.unwrap_or("")).cloned().unwrap_or_else(|| "tool".into())
        } else { name.into() };
        let clean_id = id.filter(|v| !v.trim().is_empty());
        let index = self.find_tool_index(clean_id.unwrap_or("")).unwrap_or_else(|| self.start_tool(clean_id, &tool_name, args));
        let (diff, details, images) = (mt_gpui_chat::model::persist::journal_result_diff(result), structured_details(result), result_images(result));
        let msg = &mut self.messages[index];
        if let Some(t) = msg.tool.as_mut() {
            if t.name.trim().is_empty() { t.name = tool_name.clone(); }
            if t.args.is_none() { t.args = args.cloned(); }
            t.running = false; t.ended_at = Some(Self::now_ms_u64() as i64); t.is_error = is_error;
            if !output.is_empty() { t.output = mt_gpui_chat::model::timeline::cap_tool_output(&output); }
            if !diff.is_empty() { t.diff = diff; }
            if details.is_some() { t.details = details; }
            if !images.is_empty() { t.images = images; }
        }
        msg.timestamp_ms = Some(Self::now_ms_u64() as i64);
        msg.status = if is_error { MessageStatus::Error } else { MessageStatus::Complete };
        msg.text = if output.is_empty() { format!("Tool: {tool_name}") } else { format!("Tool: {tool_name} → {}", truncate(&output, 400)) };
        if msg.subagent.is_none() && is_subagent_tool(&tool_name) {
            msg.subagent = Some(args.and_then(|a| subagent_run_from_args(&tool_name, Some(a))).unwrap_or_else(|| {
                mt_gpui_chat::model::types::SubagentRun::new("general", "(no prompt provided)", mt_gpui_chat::model::types::SubagentStatus::Running)
            }));
        }
        if let Some(run) = msg.subagent.as_mut() { finish_subagent(run, &output, is_error); }
    }

    pub(super) fn clear_user_echo_tracking(&mut self) {
        self.echoed_users.clear();
        self.pi_steer_request_ids.clear();
        self.seen_codex_user_items.clear();
        self.pending_codex_steers.clear();
    }

    pub(super) fn push_user_message(&mut self, text: &str, images: &[ChatImage]) {
        self.push_user_row(text, images, false);
    }

    /// Push a mid-turn steer user row: marked `steer`, it neither restarts
    /// `live_turn_started_ms` nor opens a new turn segment in the view.
    pub(super) fn push_steer_user_message(&mut self, text: &str, images: &[ChatImage]) {
        self.push_user_row(text, images, true);
    }

    fn push_user_row(&mut self, text: &str, images: &[ChatImage], steer: bool) {
        let now = Self::now_ms_u64() as i64;
        let mut row = ChatMessage::new(Role::User, text)
            .with_images(images.to_vec())
            .with_status(MessageStatus::Complete)
            .with_steer(steer);
        if row.timestamp_ms.is_none() { row = row.with_timestamp_ms(now); }
        if steer {
            self.messages.push(row);
            return;
        }
        self.task_dock.note_user_prompt();
        self.hint_bar = None;
        if self.live_turn_started_ms.is_none() || !self.busy {
            self.live_turn_started_ms = Some(row.timestamp_ms.unwrap_or(now));
        }
        self.messages.push(row);
        if self.title_auto.is_none() {
            if !mt_gpui_chat::model::find::visible_row("user", text).text.trim().is_empty() { self.seed_title_from(text); }
            else if !images.is_empty() && self.title == "New chat" { self.title = "Image chat".into(); }
        }
    }

    pub fn echo_user(&mut self, text: &str) { self.echo_user_with_images(text, &[]); }
    pub fn echo_user_with_images(&mut self, text: &str, images: &[ChatImage]) {
        self.push_user_message(text, images);
        self.track_echoed_user(text, images);
    }

    /// Optimistic steer echo that keeps turn timing on the original opener.
    /// `track` keeps the row in `echoed_users` so a later wire `userMessage`
    /// confirmation is consumed instead of duplicated.
    pub(super) fn echo_steer_user_with_images(&mut self, text: &str, images: &[ChatImage]) {
        self.push_steer_user_message(text, images);
    }

    pub(super) fn echo_steer_user_tracked(&mut self, text: &str, images: &[ChatImage]) {
        self.push_steer_user_message(text, images);
        self.track_echoed_user(text, images);
    }

    fn track_echoed_user(&mut self, text: &str, images: &[ChatImage]) {
        if matches!(self.agent, AgentKind::Pi | AgentKind::Codex) {
            self.echoed_users.push_back(EchoedUser {
                text: text.to_string(),
                images: images.to_vec(),
                queued: false,
            });
        }
    }

    pub fn set_started(&mut self) {
        self.started = true; self.busy = false; self.exited = None; self.error = None; self.status = "Idle".into();
    }
    pub fn apply_record(&mut self, record: &Value) -> Vec<Effect> {
        if !record.is_object() { Vec::new() } else { self.apply_wire_record(record) }
    }
    pub(super) fn note_busy(&mut self, busy: bool) {
        let was_busy = self.busy;
        self.busy = busy;
        if !busy {
            self.compacting = false;
            self.finish_streaming(MessageStatus::Complete);
            self.finish_reasoning(MessageStatus::Complete);
            self.settle_running();
            self.finish_turn_clock();
            if self.hint_bar.as_ref().is_some_and(commands::is_busy_switch_hint) { self.hint_bar = None; }
            if was_busy || self.started { self.status = "Idle".into(); }
        }
    }

    fn drain_after_turn(&mut self) -> Vec<Effect> {
        if self.busy || self.exited.is_some() { return Vec::new(); }
        if self.pending_send.is_some() { self.expire_pending_send(false); }
        if let Some(next) = self.pending_send_now.take() { return self.start_prompt_with_images(&next.text, &next.images); }
        if self.queue_paused || self.pi_queue_held || self.queue.is_empty() { return Vec::new(); }
        let entry = self.queue.remove(0);
        self.sync_delivery_mirror();
        self.start_prompt_with_images(&entry.text, &entry.images)
    }

    fn codex_input_items(text: &str, images: &[ChatImage]) -> Vec<Value> {
        let mut input = Vec::new();
        if !text.is_empty() { input.push(json!({"type": "text", "text": text, "text_elements": []})); }
        for img in images { input.push(json!({"type": "image", "url": img.data_url()})); }
        input
    }

    fn build_send_effects(&mut self, text: &str, images: &[ChatImage], send_id: &str) -> Vec<Effect> {
        if self.agent == AgentKind::Codex {
            if let Some(thread_id) = self.codex_thread_id.clone() {
                let req_id = self.next_codex_request("turn/start");
                let params = mt_gpui_chat::model::protocol::codex_turn_start_params(
                    &thread_id, Some(send_id), Self::codex_input_items(text, images),
                    self.permission, self.model.as_deref(), self.effort.as_deref(),
                );
                return vec![Effect::SendLine(mt_gpui_chat::model::protocol::codex_request_line(req_id, "turn/start", params))];
            }
            if !text.is_empty() || !images.is_empty() {
                self.pending_codex_turn = Some(PendingCodexTurn { text: text.into(), images: images.to_vec(), send_id: send_id.into() });
                return Vec::new();
            }
        }
        let mut effects = vec![if images.is_empty() {
            Effect::SendPrompt { agent: self.agent, text: text.into() }
        } else {
            Effect::SendPromptImages { agent: self.agent, text: text.into(), images: images.to_vec() }
        }];
        if self.agent == AgentKind::Claude && !self.claude_title_requested && self.title_auto != Some(false)
            && !text.trim().is_empty() && !text.trim().starts_with('/') && self.started
        {
            self.claude_title_requested = true;
            let trimmed = text.trim().to_string();
            effects.push(self.send_claude_control(|cid| mt_gpui_chat::model::protocol::claude_generate_session_title_request(cid, &trimmed)));
        }
        effects
    }

    pub fn flush_pending_codex_turn(&mut self) -> Vec<Effect> {
        if self.pending_codex_compact {
            let Some(thread) = self.codex_thread_id.clone() else { return Vec::new(); };
            self.pending_codex_compact = false;
            return vec![self.send_codex_request("thread/compact/start", json!({"threadId": thread}))];
        }
        // Keep a queued user turn waiting while compaction is running; the
        // compaction completion handlers call back into this method to send it.
        if self.compacting { return Vec::new(); }
        let Some(p) = self.pending_codex_turn.take() else { return Vec::new(); };
        if self.codex_thread_id.is_none() { self.pending_codex_turn = Some(p); return Vec::new(); }
        self.build_send_effects(&p.text, &p.images, &p.send_id)
    }

    pub fn begin_prompt(&mut self, text: &str) -> Vec<Effect> { self.begin_prompt_with_images(text, &[]) }
    pub fn begin_prompt_with_images(&mut self, text: &str, images: &[ChatImage]) -> Vec<Effect> {
        self.busy = true;
        self.status = "Working…".into();
        let send_id = self.record_outbound(text);
        self.build_send_effects(text, images, &send_id)
    }
    fn start_prompt(&mut self, text: &str) -> Vec<Effect> { self.start_prompt_with_images(text, &[]) }
    fn start_prompt_with_images(&mut self, text: &str, images: &[ChatImage]) -> Vec<Effect> {
        self.echo_user_with_images(text, images);
        self.begin_prompt_with_images(text, images)
    }
}
