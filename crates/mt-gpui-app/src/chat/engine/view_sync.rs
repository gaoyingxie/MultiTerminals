//! Snapshot construction, message diff planning and view-state synchronization.

use mt_gpui_chat::model::approval::TuiPermissionPrompt;
use mt_gpui_chat::model::task_dock::TaskSnapshot;
use mt_gpui_chat::model::types::ChatBackgroundTask;
use mt_gpui_chat::view::state::{ChatMessage, ChatState, MessageStatus, Role};

use crate::chat::build_send_payload;

use super::{AgentKind, ChatSessionState};

// ------------------------------------------------------------- view syncing

/// A snapshot of what the GPUI `ChatView` should show for one session.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatSnapshot {
    pub messages: Vec<ChatMessage>,
    pub busy: bool,
    pub approval: Option<TuiPermissionPrompt>,
    pub background_tasks: Vec<ChatBackgroundTask>,
    pub task_dock: Option<TaskSnapshot>,
}

impl ChatSessionState {
    pub fn snapshot(&self) -> ChatSnapshot {
        ChatSnapshot {
            messages: self.messages.clone(),
            busy: self.busy,
            approval: self.approval.as_ref().map(|a| a.prompt.clone()),
            background_tasks: self.background_tasks.clone(),
            task_dock: self.task_dock.current(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum MessageDiff {
    Same,
    /// Only the trailing assistant text grew; use `push_text`.
    Append(String),
    Replace,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ViewDiff {
    pub messages: MessageDiff,
    pub busy_changed: Option<bool>,
    pub approval_changed: bool,
    pub background_tasks_changed: bool,
    pub task_dock_changed: bool,
}

impl ViewDiff {
    pub fn is_noop(&self) -> bool {
        self.messages == MessageDiff::Same
            && self.busy_changed.is_none()
            && !self.approval_changed
            && !self.background_tasks_changed
            && !self.task_dock_changed
    }
}

pub fn plan_view_diff(prev: &ChatSnapshot, next: &ChatSnapshot) -> ViewDiff {
    let background_tasks_changed = prev.background_tasks != next.background_tasks;
    let task_dock_changed = prev.task_dock != next.task_dock;
    let messages = if prev.messages == next.messages {
        MessageDiff::Same
    } else if prev.messages.len() == next.messages.len() && !prev.messages.is_empty() {
        let (Some(prev_last), Some(next_last)) =
            (prev.messages.last(), next.messages.last())
        else {
            return ViewDiff {
                messages: MessageDiff::Replace,
                busy_changed: None,
                approval_changed: false,
                background_tasks_changed,
                task_dock_changed,
            };
        };
        if prev_last.role == Role::Assistant
            && next_last.role == Role::Assistant
            && next_last.status == MessageStatus::Streaming
            && prev_last.text.len() < next_last.text.len()
            && next_last.text.starts_with(&prev_last.text) && prev_last.model == next_last.model
        {
            MessageDiff::Append(next_last.text[prev_last.text.len()..].to_string())
        } else {
            MessageDiff::Replace
        }
    } else {
        MessageDiff::Replace
    };
    ViewDiff {
        messages,
        busy_changed: if prev.busy != next.busy {
            Some(next.busy)
        } else {
            None
        },
        approval_changed: prev.approval != next.approval,
        background_tasks_changed,
        task_dock_changed,
    }
}


/// Plan the diff between the previous `ChatSnapshot` and live `ChatSessionState`
/// by reference, avoiding cloning the full message list when nothing changed or
/// only streaming text/metadata updated.
pub fn plan_view_diff_for_state(prev: &ChatSnapshot, state: &ChatSessionState) -> ViewDiff {
    let next_approval = state.approval.as_ref().map(|a| &a.prompt);
    let approval_changed = prev.approval.as_ref() != next_approval;
    let background_tasks_changed = prev.background_tasks != state.background_tasks;
    let next_dock = state.task_dock.current();
    let task_dock_changed = prev.task_dock != next_dock;
    let messages = diff_messages(&prev.messages, &state.messages);
    ViewDiff {
        messages,
        busy_changed: if prev.busy != state.busy {
            Some(state.busy)
        } else {
            None
        },
        approval_changed,
        background_tasks_changed,
        task_dock_changed,
    }
}

fn diff_messages(prev: &[ChatMessage], next: &[ChatMessage]) -> MessageDiff {
    if prev == next {
        return MessageDiff::Same;
    }
    if prev.len() == next.len() && !prev.is_empty() {
        let last_ix = prev.len() - 1;
        let prev_last = &prev[last_ix];
        let next_last = &next[last_ix];
        if prev[..last_ix] == next[..last_ix]
            && prev_last.role == Role::Assistant
            && next_last.role == Role::Assistant
            && next_last.status == MessageStatus::Streaming
            && prev_last.text.len() < next_last.text.len()
            && next_last.text.starts_with(&prev_last.text)
            && prev_last.model == next_last.model && prev_last.id == next_last.id
            && prev_last.images == next_last.images
            && prev_last.subagent == next_last.subagent
            && prev_last.tool == next_last.tool
        {
            return MessageDiff::Append(next_last.text[prev_last.text.len()..].to_string());
        }
    }
    MessageDiff::Replace
}

/// Number of leading messages identical between `prev` and `next`, so tail
/// additions/updates on large transcripts only clone and splice the suffix.
pub fn common_message_prefix(prev: &[ChatMessage], next: &[ChatMessage]) -> usize {
    prev.iter()
        .zip(next.iter())
        .take_while(|(a, b)| a == b)
        .count()
}
/// Apply a snapshot diff to the pure `ChatState` (used by tests and mirrors
/// what the GPUI controller does on `ChatView`).
pub fn apply_snapshot(state: &mut ChatState, snapshot: &ChatSnapshot, diff: &ViewDiff) {
    match &diff.messages {
        MessageDiff::Same => {}
        MessageDiff::Append(delta) => {
            state.push_text(delta);
        }
        MessageDiff::Replace => state.set_messages(snapshot.messages.clone()),
    }
    if let Some(busy) = diff.busy_changed {
        state.set_busy(busy);
    }
    if diff.approval_changed {
        state.set_approval(snapshot.approval.clone());
    }
    if diff.background_tasks_changed {
        state.set_background_tasks(snapshot.background_tasks.clone());
    }
    if diff.task_dock_changed {
        state.set_task_dock(snapshot.task_dock.clone());
    }
}



/// Parse live `mcpServers` rows if the record carries a control response.
pub fn validate_send_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        // `/side` / `/btw` are handled by the shell before sending; everything
        // else goes to the agent. Keep the raw trimmed text for the wire.
        Some(trimmed.to_string())
    }
}

/// Build a JSON payload for a prompt if the agent's protocol takes one here.
pub fn prompt_payload(agent: AgentKind, text: &str) -> Option<String> {
    // Claude/Pi can be written with a JSON line; Codex needs `send_prompt`
    // because its turn request names the thread id the manager tracks.
    match agent {
        AgentKind::Codex => None,
        _ => Some(build_send_payload(agent, text)),
    }
}

