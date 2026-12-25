//! `HotCheckpointV1`: per-tab lightweight UI state snapshot for hot reconnects.
//!
//! Stored atomically at `<user_data_dir>/chat-hot/<tab_id>.json` through
//! `mt_host::fs_atomic` (re-exported by `mt_core::fs_atomic`). It is written
//! only while the opt-in `--agent-host` backend has a live remote session.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use mt_core::agent_host::LiveSessionSummary;
use mt_gpui_chat::model::protocol::ControlTracker;
use mt_gpui_chat::model::types::{ChatRowModel, ChatUsage};
use mt_gpui_chat::view::state::ChatMessage;

use super::engine::{
    AgentKind, ChatSessionState, EchoedUser, PendingApproval, PendingCodexSteer, QueueEntry,
};

pub(crate) const HOT_CHECKPOINT_VERSION: u32 = 1;
pub(crate) const HOT_DIR: &str = "chat-hot";
pub(crate) const MAX_CHECKPOINT_BYTES: u64 = 4 * 1024 * 1024;
const TOOL_OUTPUT_SAVED_CHARS: usize = 8_000;

/// Serialized per-tab hot state. Unknown versions or malformed files are
/// ignored silently and degrade to Level 3a full replay.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HotCheckpointV1 {
    pub version: u32,
    pub host_epoch: u64,
    pub tab_id: String,
    pub instance_id: String,
    pub last_applied_seq: u64,
    pub messages: Vec<ChatMessage>,
    pub busy: bool,
    pub status: String,
    pub compacting: bool,
    pub compact_reported: bool,
    pub pi_manual_compacting: bool,
    pub pending_codex_compact: bool,
    pub streamed_text: String,
    pub stream_model: Option<ChatRowModel>,
    pub current_reasoning_key: String,
    pub reasoning_streamed: bool,
    pub reasoning_seq: u64,
    pub streamed_reasoning: HashSet<String>,
    pub tool_names: HashMap<String, String>,
    pub next_tool_id: u64,
    pub codex_thread_id: Option<String>,
    pub current_codex_turn_id: Option<String>,
    pub pending_codex_steers: VecDeque<PendingCodexSteer>,
    pub pi_steer_request_ids: HashSet<String>,
    pub queue: Vec<QueueEntry>,
    pub controls: ControlTracker,
    pub usage: Option<ChatUsage>,
    pub claude_allow_always: HashSet<String>,
    pub approval: Option<PendingApproval>,
    pub echoed_users: VecDeque<EchoedUser>,
    pub pending_send: Option<String>,
    pub seen_codex_user_items: HashSet<String>,
    pub pi_turn_failed: bool,
    pub pi_ready: bool,
    pub handshake_deferred: bool,
    pub error: Option<String>,
    pub exited: Option<Option<i32>>,
}

impl HotCheckpointV1 {
    pub(crate) fn capture(
        host_epoch: u64,
        instance_id: String,
        last_applied_seq: u64,
        state: &ChatSessionState,
    ) -> Self {
        state.capture_hot_checkpoint(host_epoch, instance_id, last_applied_seq)
    }

    pub(crate) fn apply_to(&self, state: &mut ChatSessionState) {
        state.apply_hot_checkpoint(self);
    }

    /// Strip base64 image payloads and huge tool traces so checkpoints stay small.
    fn strip_large_payloads(&mut self) {
        for message in &mut self.messages {
            message.images.clear();
            if let Some(tool) = message.tool.as_mut() {
                tool.images.clear();
                tool.trace.clear();
                tool.diff.clear();
                truncate_chars(&mut tool.output, TOOL_OUTPUT_SAVED_CHARS);
            }
        }
        for entry in &mut self.queue {
            entry.images.clear();
        }
        for steer in &mut self.pending_codex_steers {
            steer.images.clear();
        }
        for echoed in &mut self.echoed_users {
            echoed.images.clear();
        }
    }

    fn truncate_to_fit(&mut self) {
        for message in &mut self.messages {
            message.images.clear();
            if let Some(tool) = message.tool.as_mut() {
                tool.images.clear();
                tool.trace.clear();
                tool.diff.clear();
                tool.output.clear();
                tool.args = None;
            }
            if let Some(subagent) = message.subagent.as_mut() {
                subagent.steps.clear();
                subagent.reply.clear();
                subagent.prompt.clear();
            }
        }
        for entry in &mut self.queue {
            entry.images.clear();
        }
        for steer in &mut self.pending_codex_steers {
            steer.images.clear();
        }
        for echoed in &mut self.echoed_users {
            echoed.images.clear();
        }
    }
}

fn truncate_chars(text: &mut String, limit: usize) {
    if text.len() > limit {
        let end = text.floor_char_boundary(limit);
        text.truncate(end);
    }
}

pub(crate) fn checkpoint_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(HOT_DIR)
}

pub(crate) fn checkpoint_path_in(data_dir: &Path, tab_id: &str) -> Option<PathBuf> {
    if !mt_core::chat_delivery::is_tab_id(tab_id) {
        return None;
    }
    Some(checkpoint_dir(data_dir).join(format!("{tab_id}.json")))
}

pub(crate) fn save_to(path: &Path, checkpoint: &HotCheckpointV1) -> Result<(), String> {
    let mut clean = checkpoint.clone();
    clean.version = HOT_CHECKPOINT_VERSION;
    clean.strip_large_payloads();
    let mut bytes = serde_json::to_vec(&clean).map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_CHECKPOINT_BYTES {
        clean.truncate_to_fit();
        bytes = serde_json::to_vec(&clean).map_err(|error| error.to_string())?;
    }
    if bytes.len() as u64 > MAX_CHECKPOINT_BYTES {
        return Err(format!(
            "hot checkpoint for {} exceeds {MAX_CHECKPOINT_BYTES} bytes",
            checkpoint.tab_id
        ));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    mt_core::fs_atomic::atomic_write(path, &bytes)
}

pub(crate) fn load_from(path: &Path) -> Option<HotCheckpointV1> {
    let len = std::fs::metadata(path).ok()?.len();
    if len > MAX_CHECKPOINT_BYTES {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let checkpoint: HotCheckpointV1 = serde_json::from_str(&raw).ok()?;
    (checkpoint.version == HOT_CHECKPOINT_VERSION).then_some(checkpoint)
}

pub(crate) fn save(data_dir: &Path, checkpoint: &HotCheckpointV1) -> Result<(), String> {
    let path = checkpoint_path_in(data_dir, &checkpoint.tab_id)
        .ok_or_else(|| "that is not a chat tab id".to_string())?;
    save_to(&path, checkpoint)
}

pub(crate) fn load(data_dir: &Path, tab_id: &str) -> Option<HotCheckpointV1> {
    let path = checkpoint_path_in(data_dir, tab_id)?;
    load_from(&path)
}

pub(crate) fn remove(data_dir: &Path, tab_id: &str) {
    if let Some(path) = checkpoint_path_in(data_dir, tab_id) {
        let _ = std::fs::remove_file(path);
    }
}

pub(crate) fn default_data_dir() -> PathBuf {
    mt_core::paths::user_data_dir()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HotRecoveryLevel {
    /// Same host epoch, checkpoint already at the latest host seq.
    Level1Delta,
    /// Warm checkpoint plus delta replay from `cp.last_applied_seq + 1`.
    Level2Checkpoint,
    /// No valid checkpoint; host retained `seq = 1..N` (ring or spill).
    Level3aFullReplay,
    /// No valid checkpoint and the host overflowed; attach reports overflow +
    /// pending approval record for an idempotent fallback.
    Level3bOverflow,
    /// Not live in the background host: keep the existing cold restore path.
    Level4Cold,
}

#[derive(Debug, Clone)]
pub(crate) struct HotRecoveryPlan {
    pub level: HotRecoveryLevel,
    pub host_epoch: u64,
    pub summary: LiveSessionSummary,
    pub checkpoint: Option<HotCheckpointV1>,
    pub attach_after_seq: u64,
}

/// Decide Level 1/2/3a/3b for a tab known to be live in `list_sessions`.
/// Returns a Level 4 plan for a non-live summary.
pub(crate) fn plan_recovery(
    data_dir: &Path,
    host_epoch: u64,
    summary: &LiveSessionSummary,
) -> HotRecoveryPlan {
    if !summary.live {
        return HotRecoveryPlan {
            level: HotRecoveryLevel::Level4Cold,
            host_epoch,
            summary: summary.clone(),
            checkpoint: None,
            attach_after_seq: 0,
        };
    }
    let checkpoint = load(data_dir, &summary.tab_id).filter(|cp| {
        checkpoint_matches(cp, host_epoch, summary)
            && cp.last_applied_seq <= summary.latest_seq
            && cp.last_applied_seq.saturating_add(1) >= summary.oldest_available_seq
    });
    if let Some(checkpoint) = checkpoint {
        let level = if checkpoint.last_applied_seq >= summary.latest_seq {
            HotRecoveryLevel::Level1Delta
        } else {
            HotRecoveryLevel::Level2Checkpoint
        };
        let after = checkpoint.last_applied_seq;
        return HotRecoveryPlan {
            level,
            host_epoch,
            summary: summary.clone(),
            checkpoint: Some(checkpoint),
            attach_after_seq: after,
        };
    }
    let level = if summary.oldest_available_seq <= 1 {
        HotRecoveryLevel::Level3aFullReplay
    } else {
        HotRecoveryLevel::Level3bOverflow
    };
    HotRecoveryPlan {
        level,
        host_epoch,
        summary: summary.clone(),
        checkpoint: None,
        attach_after_seq: 0,
    }
}

/// Convenience for callers that only need to know whether a checkpoint is
/// compatible with this host epoch/instance before trying to apply it.
pub(crate) fn checkpoint_matches(
    checkpoint: &HotCheckpointV1,
    host_epoch: u64,
    summary: &LiveSessionSummary,
) -> bool {
    checkpoint.version == HOT_CHECKPOINT_VERSION
        && checkpoint.host_epoch == host_epoch
        && checkpoint.tab_id == summary.tab_id
        && (summary.instance_id.is_empty() || checkpoint.instance_id == summary.instance_id)
}

/// Restore a hot-recovered session's base state according to its plan.
pub(crate) fn apply_base_state(
    state: &mut ChatSessionState,
    agent: AgentKind,
    plan: &HotRecoveryPlan,
    conversation_id: Option<&str>,
) {
    match plan.level {
        HotRecoveryLevel::Level1Delta | HotRecoveryLevel::Level2Checkpoint => {
            if let Some(checkpoint) = &plan.checkpoint {
                checkpoint.apply_to(state);
            }
            state.started = true;
        }
        HotRecoveryLevel::Level3aFullReplay => {
            // Base history lands before seq `1..=latest_seq` replay events and
            // before `busy` is set, so loading cannot overwrite live replay rows
            // and `settle_running` inside loading only touches stored history.
            if let Some(watermark) = plan.summary.pre_spawn_watermark.as_ref() {
                let loaded = super::engine::load_history_before_watermark(
                    agent,
                    conversation_id.unwrap_or_default(),
                    Some(watermark),
                );
                let _ = state.apply_loaded_history_data(loaded);
            }
            state.started = true;
            if plan.summary.working {
                state.busy = true;
                state.status = "Working…".into();
            }
        }
        HotRecoveryLevel::Level3bOverflow => {
            if let Some(conversation) = conversation_id.filter(|id| !id.trim().is_empty()) {
                let _ = state.restore_conversation_history(conversation, &mt_core::paths::home_dir());
            }
            state.started = true;
            if plan.summary.working {
                state.busy = true;
                state.status = "Working…".into();
            }
            state.add_system("Reconnected after crash; intermediate output summarized.");
        }
        HotRecoveryLevel::Level4Cold => {}
    }
}

