//! `ChatSessionState` capture/restore for `HotCheckpointV1`.

use serde_json::Value;

use super::{AgentKind, ChatSessionState, Effect};
use crate::chat::hot_checkpoint::HotCheckpointV1;
use mt_gpui_chat::model::protocol::claude_get_settings_request;

impl ChatSessionState {
    pub(crate) fn capture_hot_checkpoint(
        &self,
        host_epoch: u64,
        instance_id: String,
        last_applied_seq: u64,
    ) -> HotCheckpointV1 {
        HotCheckpointV1 {
            version: crate::chat::hot_checkpoint::HOT_CHECKPOINT_VERSION,
            host_epoch,
            tab_id: self.tab_id.clone(),
            instance_id,
            last_applied_seq,
            messages: self.messages.clone(),
            busy: self.busy,
            status: self.status.clone(),
            compacting: self.compacting,
            compact_reported: self.compact_reported,
            pi_manual_compacting: self.pi_manual_compacting,
            pending_codex_compact: self.pending_codex_compact,
            streamed_text: self.streamed_text.clone(),
            stream_model: self.stream_model.clone(),
            current_reasoning_key: self.current_reasoning_key.clone(),
            reasoning_streamed: self.reasoning_streamed,
            reasoning_seq: self.reasoning_seq,
            streamed_reasoning: self.streamed_reasoning.clone(),
            tool_names: self.tool_names.clone(),
            next_tool_id: self.next_tool_id,
            codex_thread_id: self.codex_thread_id.clone(),
            current_codex_turn_id: self.current_codex_turn_id.clone(),
            pending_codex_steers: self.pending_codex_steers.clone(),
            pi_steer_request_ids: self.pi_steer_request_ids.clone(),
            queue: self.queue.clone(),
            controls: self.controls.clone(),
            usage: self.usage.clone(),
            claude_allow_always: self.claude_allow_always.clone(),
            approval: self.approval.clone(),
            echoed_users: self.echoed_users.clone(),
            pending_send: self.pending_send.clone(),
            seen_codex_user_items: self.seen_codex_user_items.clone(),
            pi_turn_failed: self.pi_turn_failed,
            pi_ready: self.pi_ready,
            handshake_deferred: self.handshake_deferred,
            error: self.error.clone(),
            exited: self.exited.clone(),
        }
    }

    pub(crate) fn apply_hot_checkpoint(&mut self, checkpoint: &HotCheckpointV1) {
        let mut restored = checkpoint.messages.clone();
        super::commands::preserve_turn_metadata(&mut restored, &self.messages);
        self.messages = restored;
        self.busy = checkpoint.busy;
        self.status = checkpoint.status.clone();
        self.compacting = checkpoint.compacting;
        self.compact_reported = checkpoint.compact_reported;
        self.pi_manual_compacting = checkpoint.pi_manual_compacting;
        self.pending_codex_compact = checkpoint.pending_codex_compact;
        self.streamed_text = checkpoint.streamed_text.clone();
        self.stream_model = checkpoint.stream_model.clone();
        self.current_reasoning_key = checkpoint.current_reasoning_key.clone();
        self.reasoning_streamed = checkpoint.reasoning_streamed;
        self.reasoning_seq = checkpoint.reasoning_seq;
        self.streamed_reasoning = checkpoint.streamed_reasoning.clone();
        self.tool_names = checkpoint.tool_names.clone();
        self.next_tool_id = checkpoint.next_tool_id;
        self.codex_thread_id = checkpoint.codex_thread_id.clone();
        if self.conversation_id.is_none() {
            self.conversation_id = checkpoint.codex_thread_id.clone();
        }
        self.current_codex_turn_id = checkpoint.current_codex_turn_id.clone();
        self.pending_codex_steers = checkpoint.pending_codex_steers.clone();
        self.pi_steer_request_ids = checkpoint.pi_steer_request_ids.clone();
        self.queue = checkpoint.queue.clone();
        self.controls = checkpoint.controls.clone();
        self.usage = checkpoint.usage.clone();
        self.claude_allow_always = checkpoint.claude_allow_always.clone();
        self.approval = checkpoint.approval.clone();
        self.echoed_users = checkpoint.echoed_users.clone();
        self.pending_send = checkpoint.pending_send.clone();
        self.seen_codex_user_items = checkpoint.seen_codex_user_items.clone();
        self.pi_turn_failed = checkpoint.pi_turn_failed;
        self.pi_ready = checkpoint.pi_ready;
        self.handshake_deferred = checkpoint.handshake_deferred;
        self.error = checkpoint.error.clone();
        self.exited = checkpoint.exited.clone();
        self.started = true;
    }

    /// Apply a `pendingApprovalRecord` from an overflow attach exactly once.
    pub(crate) fn apply_pending_approval_record(&mut self, record: &Value) -> Vec<Effect> {
        if self.approval.is_some() {
            return Vec::new();
        }
        self.apply_record(record)
    }

    /// Flush non-essential probe requests deferred during a live hot reattach.
    pub(crate) fn take_deferred_handshake_requests(&mut self) -> Vec<Effect> {
        if !std::mem::take(&mut self.handshake_deferred) || !self.is_live() {
            return Vec::new();
        }
        match self.agent {
            AgentKind::Claude => {
                let cid = self.next_id("control");
                let (line, purpose) = claude_get_settings_request(&cid);
                self.controls
                    .track_with_id(cid, purpose, Self::now_ms_u64());
                vec![Effect::SendLine(line)]
            }
            AgentKind::Pi => self.pi_handshake_requests(),
            AgentKind::Codex => self.codex_handshake_requests(),
        }
    }
}
