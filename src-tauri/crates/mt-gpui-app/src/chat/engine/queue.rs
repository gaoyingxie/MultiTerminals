//! Public prompt send, queue editing/draining, abort, approval resolution and process lifecycle hooks.

use mt_gpui_chat::model::protocol::{
    claude_interrupt_request, codex_request_line, codex_turn_interrupt_params,
    codex_turn_steer_params, pi_prompt_line,
};
use mt_gpui_chat::model::types::ChatImage;
use mt_gpui_chat::view::state::{ApprovalAction, MessageStatus};
use serde_json::Value;

use crate::chat::build_send_payload;

use super::approval::{abort_line, answer_for};
use super::helpers::truncate;
use super::{AgentKind, ChatSessionState, Effect, QueueEntry};

impl ChatSessionState {
    // ------------------------------------------------------------ public ops

    /// User pressed send. Idle sessions start immediately; busy sessions queue.
    pub fn send(&mut self, text: &str) -> Vec<Effect> {
        self.send_with_images(text, &[])
    }

    /// User pressed send with image attachments. Images are preserved whether
    /// sent immediately (idle) or queued while busy.
    pub fn send_with_images(&mut self, text: &str, images: &[ChatImage]) -> Vec<Effect> {
        let typed = text.trim();
        if typed.is_empty() && images.is_empty() && self.reply_target.is_none() {
            return Vec::new();
        }
        if self.exited.is_some() {
            self.add_system("This session has exited; start a new chat.");
            return Vec::new();
        }
        let text = self.prepare_outgoing(typed);
        if self.busy || self.approval.is_some() {
            let id = self.mint_queue_id();
            self.queue.push(QueueEntry { id, text, images: images.to_vec() });
            self.sync_delivery_mirror();
            return Vec::new();
        }
        if images.is_empty() {
            self.start_prompt(&text)
        } else {
            self.start_prompt_with_images(&text, images)
        }
    }

    /// Steer the currently running turn with an immediate mid-turn instruction (P1-14).
    pub fn steer(&mut self, text: &str) -> Vec<Effect> {
        let typed = text.trim();
        if typed.is_empty() || self.exited.is_some() {
            return Vec::new();
        }
        let text = self.prepare_outgoing(typed);
        if !self.busy && self.approval.is_none() {
            return self.start_prompt(&text);
        }
        match self.agent {
            AgentKind::Pi => {
                let req_id = self.next_id("steer");
                self.pi_server_queue_active = true;
                vec![Effect::SendLine(pi_prompt_line(&req_id, &text, &[], Some("steer")))]
            }
            AgentKind::Claude => {
                let control_id = self.next_id("steer");
                let (interrupt_line, purpose) = claude_interrupt_request(&control_id, true);
                self.controls.track_with_id(control_id, purpose, Self::now_ms() as u64);
                let user_line = build_send_payload(AgentKind::Claude, &text);
                vec![Effect::SendLine(interrupt_line), Effect::SendLine(user_line)]
            }
            AgentKind::Codex => {
                if let (Some(thread_id), Some(turn_id)) =
                    (self.codex_thread_id.clone(), self.current_codex_turn_id.clone())
                {
                    let req_id = self.next_codex_request("turn/steer");
                    let input = Self::codex_input_items(&text, &[]);
                    vec![Effect::SendLine(codex_request_line(
                        req_id,
                        "turn/steer",
                        codex_turn_steer_params(&thread_id, &turn_id, input),
                    ))]
                } else {
                    let id = self.mint_queue_id();
                    self.queue.push(QueueEntry { id, text, images: Vec::new() });
                    self.sync_delivery_mirror();
                    Vec::new()
                }
            }
        }
    }

    fn mint_queue_id(&mut self) -> String {
        let id = format!("q-{}", self.next_queue_id);
        self.next_queue_id += 1;
        id
    }

    pub fn pause_queue(&mut self) {
        self.queue_paused = true;
    }

    pub fn resume_queue(&mut self) -> Vec<Effect> {
        self.queue_paused = false;
        self.maybe_drain_queue()
    }

    pub fn maybe_drain_queue(&mut self) -> Vec<Effect> {
        if self.busy || self.approval.is_some() {
            return Vec::new();
        }
        self.drain_after_turn()
    }

    pub fn cancel_queued(&mut self, index: usize) -> bool {
        if index >= self.queue.len() {
            return false;
        }
        self.queue.remove(index);
        self.sync_delivery_mirror();
        true
    }

    pub fn edit_queued(&mut self, index: usize, text: &str) -> bool {
        let text = text.trim();
        if index >= self.queue.len() || text.is_empty() {
            return false;
        }
        self.queue[index].text = text.to_string();
        self.sync_delivery_mirror();
        true
    }

    pub fn move_queued(&mut self, from: usize, to: usize) -> bool {
        if from >= self.queue.len() || to >= self.queue.len() || from == to {
            return false;
        }
        let moved = self.queue.remove(from);
        self.queue.insert(to, moved);
        self.sync_delivery_mirror();
        true
    }

    /// "Send now" on a queued card. If a turn is running, abort it and send the
    /// chosen row as soon as the turn settles; otherwise send immediately.
    pub fn send_queued_now(&mut self, index: usize) -> Vec<Effect> {
        if index >= self.queue.len() {
            return Vec::new();
        }
        let entry = self.queue.remove(index);
        self.sync_delivery_mirror();
        if self.busy || self.approval.is_some() {
            self.approval = None;
            self.pending_send_now = Some(entry);
            return self.abort_effects();
        }
        self.start_prompt_with_images(&entry.text, &entry.images)
    }

    fn abort_effects(&mut self) -> Vec<Effect> {
        if self.agent == AgentKind::Codex {
            if let Some(thread_id) = self.codex_thread_id.clone() {
                if let Some(turn_id) = self.current_codex_turn_id.clone() {
                    let req_id = self.next_codex_request("turn/interrupt");
                    return vec![Effect::SendLine(codex_request_line(
                        req_id,
                        "turn/interrupt",
                        codex_turn_interrupt_params(&thread_id, &turn_id),
                    ))];
                }
                self.codex_interrupt_requested = true;
                return Vec::new();
            }
        }
        vec![Effect::Abort { line: abort_line(self.agent, &self.tab_id) }]
    }

    /// Abort the current turn (sends `turn/interrupt` for Codex instead of killing the process).
    pub fn abort(&mut self) -> Vec<Effect> {
        if self.exited.is_some() {
            return Vec::new();
        }
        self.queue_paused = false;
        self.abort_effects()
    }

    /// Replace the local queue with the backend's list, preserving local ids and images
    /// where the texts still match (best-effort send reconciliation).
    pub fn reconcile_queue_texts(&mut self, texts: &[String]) {
        let mut old = std::mem::take(&mut self.queue);
        let mut next = Vec::with_capacity(texts.len());
        for text in texts {
            if let Some(idx) = old.iter().position(|e| &e.text == text) {
                next.push(old.remove(idx));
            } else {
                let id = self.mint_queue_id();
                next.push(QueueEntry { id, text: text.clone(), images: Vec::new() });
            }
        }
        self.queue = next;
    }

    /// Answer the active approval prompt. Produces the wire response.
    pub fn resolve_approval(&mut self, action: &ApprovalAction) -> Result<Vec<Effect>, String> {
        let Some(pending) = self.approval.take() else {
            return Err("No pending approval".to_string());
        };
        let result = answer_for(self, &pending, action);
        match &result {
            Ok(_) if self.status == "Waiting for approval" => {
                self.status = if self.busy { "Working…" } else { "Idle" }.to_string();
            }
            Ok(_) => {}
            Err(_) => self.approval = Some(pending),
        }
        result
    }

    pub fn apply_batch(&mut self, records: &[Value]) -> Vec<Effect> {
        let mut effects = Vec::new();
        for record in records {
            effects.extend(self.apply_record(record));
        }
        effects
    }

    pub fn on_stderr(&mut self, line: &str) {
        if self.agent == AgentKind::Codex {
            return;
        }
        if !line.trim().is_empty() && self.error.is_none() && self.exited.is_none() {
            self.status = truncate(line.trim(), 120);
        }
    }

    pub fn on_bad(&mut self, _line: &str, error: &str) {
        self.add_system(format!("Unreadable agent output: {error}"));
    }

    pub fn on_send_failed(&mut self, error: &str) {
        self.note_busy(false);
        self.refuse_pending_send(error);
        self.add_error(format!("Sending failed: {error}"));
    }

    pub fn on_exit(&mut self, code: Option<i32>) {
        self.busy = false;
        self.approval = None;
        self.finish_streaming(MessageStatus::Complete);
        self.exited = Some(code);
        self.background_tasks.clear();
        self.pending_send_now = None;
        self.pending_codex_turn = None;
        self.current_codex_turn_id = None;
        self.codex_interrupt_requested = false;
        self.hold_queue_on_exit("The agent process exited; queued messages were held.");
        self.expire_pending_send(true);
        let text = match code {
            Some(code) => format!("The {} process exited (code {code}).", self.agent.command()),
            None => format!("The {} process exited.", self.agent.command()),
        };
        if code != Some(0) {
            self.add_system(text);
        } else {
            self.status = "Exited".to_string();
        }
    }

    pub fn on_open_error(&mut self, error: &str) {
        self.started = false;
        self.busy = false;
        self.background_tasks.clear();
        self.pending_send = None;
        self.pending_codex_turn = None;
        self.note_open_failure(error);
        self.add_error(error);
        self.status = format!("Failed to start: {error}");
    }
}
