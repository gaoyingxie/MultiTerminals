//! Core UI-agnostic chat message types shared between persistence/protocol
//! models and the GPUI chat view layer.

use serde::{Deserialize, Serialize};

use crate::model::timeline::ChatToolState;
use crate::model::types::{ChatImage, ChatRowModel, SubagentRun};

/// Who produced a timeline message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Role {
    User,
    Assistant,
    Reasoning,
    System,
    Tool,
}

impl Role {
    pub fn label(self) -> &'static str {
        match self {
            Role::User => "You",
            Role::Assistant => "Assistant",
            Role::Reasoning => "Reasoning",
            Role::System => "System",
            Role::Tool => "Tool",
        }
    }

    /// Assistant bodies render markdown; everything else is plain text.
    pub fn is_markdown(self) -> bool {
        matches!(self, Role::Assistant)
    }

    /// Tool output and system notices read as monospace.
    pub fn is_monospace(self) -> bool {
        matches!(self, Role::Tool | Role::System)
    }

    pub fn is_reasoning(self) -> bool {
        self == Role::Reasoning
    }
}

/// Streaming / lifecycle state shown next to the role label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MessageStatus {
    Complete,
    Streaming,
    Error,
    Pending,
}

impl MessageStatus {
    pub fn label(self) -> &'static str {
        match self {
            MessageStatus::Complete => "",
            MessageStatus::Streaming => "streaming",
            MessageStatus::Error => "error",
            MessageStatus::Pending => "queued",
        }
    }
}

/// One chat message as handed to the view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: Option<String>,
    pub role: Role,
    pub text: String,
    pub timestamp_ms: Option<i64>,
    pub status: MessageStatus,
    /// Image attachments that came with this message (user rows echo them).
    pub images: Vec<ChatImage>,
    /// Subagent metadata when this row is a `Task`/`Agent` tool call.
    pub subagent: Option<SubagentRun>,
    /// Structured tool state for `Role::Tool` rows (full output kept here).
    pub tool: Option<ChatToolState>,
    /// Which model wrote an assistant reply; absent until known.
    pub model: Option<ChatRowModel>,
    /// Agent-reported duration of the turn opened by this user message.
    #[serde(default)]
    pub duration_ms: Option<i64>,
    /// True for a mid-turn steer user message: it belongs to the turn opened by
    /// the preceding non-steer user row and never starts a turn of its own.
    #[serde(default)]
    pub steer: bool,
}

impl ChatMessage {
    pub fn new(role: Role, text: impl Into<String>) -> Self {
        Self { id: None, role, text: text.into(), timestamp_ms: None, status: MessageStatus::Complete, images: Vec::new(), subagent: None, tool: None, model: None, duration_ms: None, steer: false }
    }
    pub fn with_id(mut self, id: impl Into<String>) -> Self { self.id = Some(id.into()); self }
    pub fn with_images(mut self, images: Vec<ChatImage>) -> Self { self.images = images; self }
    pub fn with_image(mut self, image: ChatImage) -> Self { self.images.push(image); self }
    pub fn with_timestamp_ms(mut self, timestamp_ms: i64) -> Self { self.timestamp_ms = Some(timestamp_ms); self }
    pub fn with_status(mut self, status: MessageStatus) -> Self { self.status = status; self }
    pub fn with_subagent(mut self, subagent: SubagentRun) -> Self { self.subagent = Some(subagent); self }
    pub fn with_tool(mut self, tool: ChatToolState) -> Self { self.tool = Some(tool); self }
    pub fn with_model(mut self, model: ChatRowModel) -> Self { self.model = Some(model); self }
    pub fn with_duration_ms(mut self, duration_ms: i64) -> Self { self.duration_ms = Some(duration_ms); self }
    pub fn with_steer(mut self, steer: bool) -> Self { self.steer = steer; self }
    pub fn is_steer(&self) -> bool { self.role == Role::User && self.steer }
    pub fn has_subagent(&self) -> bool { self.subagent.is_some() }
    pub fn has_images(&self) -> bool { !self.images.is_empty() }
    pub fn timestamp_label(&self) -> Option<String> { self.timestamp_ms.map(format_timestamp) }
}

/// `HH:MM` from epoch milliseconds (UTC; transcripts use ISO stamps with `Z`).
pub fn format_timestamp(ms: i64) -> String {
    let minutes = ms.div_euclid(60_000).rem_euclid(24 * 60);
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_message_reads_old_checkpoint_json_without_duration() {
        let legacy: ChatMessage = serde_json::from_value(serde_json::json!({
            "id": null,
            "role": "User",
            "text": "hi",
            "timestamp_ms": null,
            "status": "Complete",
            "images": [],
            "subagent": null,
            "tool": null,
            "model": null
        }))
        .unwrap();
        assert_eq!(legacy.duration_ms, None);
        assert!(!legacy.steer);
        let round = serde_json::to_value(ChatMessage::new(Role::User, "hi").with_duration_ms(1_500)).unwrap();
        assert_eq!(round["duration_ms"], 1_500);
    }

    #[test]
    fn steer_flag_survives_serde_round_trip_and_defaults_to_false() {
        let steer = ChatMessage::new(Role::User, "插话").with_steer(true);
        assert!(steer.is_steer());
        let encoded = serde_json::to_value(&steer).unwrap();
        assert_eq!(encoded["steer"], true);
        let decoded: ChatMessage = serde_json::from_value(encoded).unwrap();
        assert!(decoded.is_steer());
        assert!(!ChatMessage::new(Role::Assistant, "steer").with_steer(true).is_steer());
    }
}
