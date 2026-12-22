//! Fork / rewind targets and boot-fork payloads.

use serde::{Deserialize, Serialize};

use super::protocol;
use super::types::ChatPermission;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "agent", rename_all = "lowercase")]
pub enum ForkTarget {
    Pi {
        #[serde(rename = "sessionId")] session_id: String,
        text: String,
        #[serde(rename = "forkFrom", skip_serializing_if = "Option::is_none", default)] fork_from: Option<String>,
        #[serde(rename = "entryId", skip_serializing_if = "Option::is_none", default)] entry_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)] fresh: Option<bool>,
    },
    Claude { #[serde(rename = "sessionId")] session_id: String, text: String },
    Codex { #[serde(rename = "sessionId")] session_id: String, text: String },
}

impl ForkTarget {
    pub fn pi_branched(session_id: impl Into<String>, text: impl Into<String>, fresh: bool) -> Self {
        Self::Pi { session_id: session_id.into(), text: text.into(), fork_from: None, entry_id: None, fresh: fresh.then_some(true) }
    }
    pub fn pi_two_hop(session_id: impl Into<String>, fork_from: impl Into<String>, entry_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self::Pi { session_id: session_id.into(), text: text.into(), fork_from: Some(fork_from.into()), entry_id: Some(entry_id.into()), fresh: None }
    }
    pub fn claude(session_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self::Claude { session_id: session_id.into(), text: text.into() }
    }
    pub fn codex(session_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self::Codex { session_id: session_id.into(), text: text.into() }
    }
    pub fn agent(&self) -> &'static str {
        match self { Self::Pi { .. } => "pi", Self::Claude { .. } => "claude", Self::Codex { .. } => "codex" }
    }
    pub fn session_id(&self) -> &str {
        match self { Self::Pi { session_id, .. } | Self::Claude { session_id, .. } | Self::Codex { session_id, .. } => session_id }
    }
    pub fn text(&self) -> &str {
        match self { Self::Pi { text, .. } | Self::Claude { text, .. } | Self::Codex { text, .. } => text }
    }
    pub fn is_empty_fork(&self) -> bool { matches!(self, Self::Pi { fresh: Some(true), .. }) }
    pub fn fork_from(&self) -> Option<&str> { match self { Self::Pi { fork_from, .. } => fork_from.as_deref(), _ => None } }
    pub fn entry_id(&self) -> Option<&str> { match self { Self::Pi { entry_id, .. } => entry_id.as_deref(), _ => None } }
    pub fn boot_fork(&self) -> Option<BootFork> {
        match self {
            Self::Pi { fork_from: Some(from), entry_id: Some(entry_id), text, .. } => {
                Some(BootFork { from: from.clone(), entry_id: entry_id.clone(), text: text.clone() })
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewindFileChoice { Keep, Revert }

pub fn codex_fork_thread_id(response: &serde_json::Value) -> Option<String> {
    response.pointer("/result/thread/id").and_then(serde_json::Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
}

pub fn parse_model_argument(argument: &str) -> Option<(Option<String>, String)> {
    let trimmed = argument.trim();
    if trimmed.is_empty() { return None; }
    match trimmed.split_once('/') {
        Some((p, id)) if !p.is_empty() && !id.is_empty() => Some((Some(p.into()), id.into())),
        _ => Some((None, trimmed.into())),
    }
}

pub fn permission_options(agent: &str) -> Vec<ChatPermission> {
    if agent == "pi" { Vec::new() } else { ChatPermission::ALL.to_vec() }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkRequest { pub target: ForkTarget, pub title: String }
impl ForkRequest {
    pub fn new(source_title: &str, target: ForkTarget) -> Self { Self { title: format!("{source_title} fork"), target } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootFork { pub from: String, pub entry_id: String, pub text: String }

pub fn boot_fork_command(id: &str, boot: &BootFork) -> String {
    protocol::pi_fork_line(id, &boot.entry_id)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fork_target_serializes_like_old_fork_target() {
        let branched = ForkTarget::pi_branched("new-id", "question", false);
        assert_eq!(
            serde_json::to_value(&branched).unwrap(),
            json!({"agent": "pi", "sessionId": "new-id", "text": "question"})
        );
        let empty = ForkTarget::pi_branched("new-id", "q", true);
        assert_eq!(
            serde_json::to_value(&empty).unwrap(),
            json!({"agent": "pi", "sessionId": "new-id", "text": "q", "fresh": true})
        );
        assert!(empty.is_empty_fork());
        let two = ForkTarget::pi_two_hop("copy", "source", "entry-1", "hello");
        assert_eq!(
            serde_json::to_value(&two).unwrap(),
            json!({
                "agent": "pi", "sessionId": "copy", "text": "hello",
                "forkFrom": "source", "entryId": "entry-1"
            })
        );
        let claude = ForkTarget::claude("uuid", "x");
        assert_eq!(claude.agent(), "claude");
        assert_eq!(claude.session_id(), "uuid");
        assert_eq!(claude.text(), "x");
        assert!(claude.fork_from().is_none());
        let back: ForkTarget = serde_json::from_value(json!({
            "agent": "codex", "sessionId": "thread-1", "text": "hi"
        }))
        .unwrap();
        assert_eq!(back, ForkTarget::codex("thread-1", "hi"));
    }

    #[test]
    fn boot_fork_command_serializes_pi_two_hop_entry() {
        let two = ForkTarget::pi_two_hop("copy", "source", "entry", "q");
        let boot = two.boot_fork().unwrap();
        let line: serde_json::Value =
            serde_json::from_str(&boot_fork_command("id1", &boot)).unwrap();
        assert_eq!(line["type"], "fork");
        assert_eq!(line["entryId"], "entry");

        let empty = ForkTarget::pi_branched("new", "q", true);
        assert!(empty.boot_fork().is_none());
    }


    #[test]
    fn codex_fork_response_and_model_argument() {
        assert_eq!(
            codex_fork_thread_id(&json!({"result": {"thread": {"id": "t-new"}}})),
            Some("t-new".to_string())
        );
        assert!(codex_fork_thread_id(&json!({"result": {"thread": {"id": ""}}})).is_none());
        assert!(codex_fork_thread_id(&json!({"error": {}})).is_none());
        assert_eq!(
            parse_model_argument("deepseek/flash"),
            Some((Some("deepseek".into()), "flash".into()))
        );
        assert_eq!(parse_model_argument("sonnet"), Some((None, "sonnet".into())));
        assert!(parse_model_argument("  ").is_none());
    }

    #[test]
    fn permission_options_match_agent_rules() {
        assert!(permission_options("pi").is_empty());
        assert_eq!(permission_options("claude").len(), 6);
        assert_eq!(permission_options("codex"), ChatPermission::ALL.to_vec());
    }

    #[test]
    fn fork_request_builds_title_and_round_trips() {
        let request = ForkRequest::new("Release review", ForkTarget::claude("u1", "q"));
        assert_eq!(request.title, "Release review fork");
        let json = serde_json::to_string(&request).unwrap();
        let back: ForkRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, request);
    }
}
