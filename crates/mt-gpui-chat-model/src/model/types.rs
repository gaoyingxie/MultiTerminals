//! Shared chat data types (`camelCase` JSON wire compatibility).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

fn default_image_type() -> String { "image".into() }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatImage {
    #[serde(rename = "type", default = "default_image_type")] pub kind: String,
    pub data: String,
    #[serde(rename = "mimeType")] pub mime_type: String,
    #[serde(skip, default)] cached_hash: Arc<OnceLock<u64>>,
}

impl PartialEq for ChatImage {
    fn eq(&self, other: &Self) -> bool {
        if let (Some(a), Some(b)) = (self.cached_hash.get(), other.cached_hash.get()) {
            if a != b { return false; }
        }
        self.kind == other.kind && self.mime_type == other.mime_type && self.data == other.data
    }
}
impl Eq for ChatImage {}

impl ChatImage {
    pub fn new(data: impl Into<String>, mime_type: impl Into<String>) -> Self {
        Self { kind: default_image_type(), data: data.into(), mime_type: mime_type.into(), cached_hash: Arc::new(OnceLock::new()) }
    }
    pub fn content_hash(&self) -> u64 {
        *self.cached_hash.get_or_init(|| {
            let mut h = DefaultHasher::new();
            self.mime_type.hash(&mut h);
            self.data.hash(&mut h);
            h.finish()
        })
    }
    pub fn data_url(&self) -> String { format!("data:{};base64,{}", self.mime_type, self.data) }
    pub fn label(&self) -> String { format!("image ({})", self.mime_type) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatQuestionOption {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub preview: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatQuestion {
    pub question: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub header: Option<String>,
    pub options: Vec<ChatQuestionOption>,
    #[serde(rename = "multiSelect", default)] pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatCommand {
    pub name: String,
    pub description: String,
    pub source: String,
    #[serde(rename = "argumentHint", skip_serializing_if = "Option::is_none")] pub argument_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoice {
    pub provider: String,
    pub id: String,
    pub name: String,
    #[serde(rename = "contextWindow", skip_serializing_if = "Option::is_none")] pub context_window: Option<u64>,
    #[serde(rename = "effortLevels", skip_serializing_if = "Option::is_none")] pub effort_levels: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatUsage {
    pub context: f64,
    pub window: f64,
    pub percent: f64,
    pub input: f64,
    pub output: f64,
    #[serde(rename = "cacheRead")] pub cache_read: f64,
    #[serde(rename = "cacheWrite")] pub cache_write: f64,
    #[serde(skip_serializing_if = "Option::is_none")] pub tps: Option<f64>,
    #[serde(default, rename = "cacheHitRate", skip_serializing_if = "Option::is_none")] pub cache_hit_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub estimated: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatRowModel {
    #[serde(skip_serializing_if = "Option::is_none")] pub provider: Option<String>,
    pub id: String,
}
impl ChatRowModel {
    pub fn new(provider: Option<&str>, id: impl Into<String>) -> Self { Self { provider: provider.map(str::to_string), id: id.into() } }
    pub fn clean(provider: Option<&str>, id: &str) -> Option<Self> { let id = id.trim(); (!id.is_empty()).then(|| Self::new(provider.map(str::trim).filter(|p| !p.is_empty()), id)) }
    pub fn label(&self, catalog: &[ModelChoice]) -> String { catalog.iter().find(|m| m.id == self.id && self.provider.as_deref().is_none_or(|p| m.provider == p)).or_else(|| catalog.iter().find(|m| m.id == self.id)).map_or_else(|| self.id.clone(), |m| m.name.clone()) }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ChatTraceEntry {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub args: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")] pub output: Option<String>,
    #[serde(rename = "isError", skip_serializing_if = "Option::is_none")] pub is_error: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatBackgroundTask {
    pub id: String, pub description: String, pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub model: Option<String>,
    #[serde(rename = "startedAt")] pub started_at: f64,
}
impl ChatBackgroundTask {
    /// Readable stand-in for Claude's raw task_type words; Pi's kinds (`scout`, `worker`, …) pass through.
    pub fn kind_label(&self) -> &str { match self.kind.as_str() { "local_agent" => "agent", "local_bash" => "shell", other => other } }
    /// Short trailing label for the strip button: the model when known, otherwise the task kind.
    pub fn badge(&self) -> String {
        let Some(model) = self.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) else { return self.kind_label().to_string(); };
        model.strip_suffix("[1m]").unwrap_or(model).to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SubagentStatus { Running, Done, Failed }
impl SubagentStatus {
    pub fn label(self) -> &'static str { match self { Self::Running => "Running", Self::Done => "Done", Self::Failed => "Failed" } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentStep {
    pub key: String, pub kind: String, pub title: String, pub detail: String, pub output: String, pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentRun {
    pub label: String, pub prompt: String, pub status: SubagentStatus, pub tokens: Option<u64>,
    pub steps: Vec<SubagentStep>, pub reply: String, pub reply_is_error: bool, pub reply_truncated: bool,
}

impl SubagentRun {
    pub const REPLY_LIMIT: usize = 20_000;
    pub fn new(label: impl Into<String>, prompt: impl Into<String>, status: SubagentStatus) -> Self {
        Self {
            label: label.into(), prompt: prompt.into(), status, tokens: None,
            steps: Vec::new(), reply: String::new(), reply_is_error: false, reply_truncated: false,
        }
    }
    pub fn set_reply(&mut self, text: &str, is_error: bool) {
        self.reply_is_error = is_error;
        if text.len() > Self::REPLY_LIMIT {
            self.reply = text[..text.floor_char_boundary(Self::REPLY_LIMIT)].into();
            self.reply_truncated = true;
        } else {
            self.reply = text.into();
            self.reply_truncated = false;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatPermission { Manual, AcceptEdits, Auto, BypassPermissions, Plan, DontAsk }

impl ChatPermission {
    pub const ALL: [ChatPermission; 6] = [
        Self::Manual, Self::AcceptEdits, Self::Auto, Self::BypassPermissions, Self::Plan, Self::DontAsk,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual", Self::AcceptEdits => "acceptEdits", Self::Auto => "auto",
            Self::BypassPermissions => "bypassPermissions", Self::Plan => "plan", Self::DontAsk => "dontAsk",
        }
    }
    pub fn parse(value: &str) -> Option<Self> { Self::ALL.into_iter().find(|m| m.as_str() == value) }
}

pub fn permission_of(value: Option<&str>) -> ChatPermission {
    match value.map(str::trim) {
        None | Some("full") => ChatPermission::BypassPermissions,
        Some("default") => ChatPermission::AcceptEdits,
        Some(raw) => ChatPermission::parse(raw).unwrap_or(ChatPermission::AcceptEdits),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct JournalRecord {
    #[serde(rename = "type")] pub kind: String,
    #[serde(flatten)] pub fields: Map<String, Value>,
}

impl JournalRecord {
    pub fn new(kind: impl Into<String>) -> Self { Self { kind: kind.into(), fields: Map::new() } }
    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self { self.fields.insert(key.into(), value.into()); self }
    pub fn get(&self, key: &str) -> Option<&Value> { self.fields.get(key) }
    pub fn str_field(&self, key: &str) -> &str { self.get(key).and_then(Value::as_str).unwrap_or("") }
    pub fn num_field(&self, key: &str) -> Option<f64> { self.get(key).and_then(Value::as_f64) }
    pub fn bool_field(&self, key: &str) -> Option<bool> { self.get(key).and_then(Value::as_bool) }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn permission_of_defaults_and_fallbacks() {
        assert_eq!(permission_of(None), ChatPermission::BypassPermissions);
        assert_eq!(
            permission_of(Some("bypassPermissions")),
            ChatPermission::BypassPermissions
        );
        assert_eq!(permission_of(Some("nope")), ChatPermission::AcceptEdits);
        assert_eq!(permission_of(Some("dontAsk")), ChatPermission::DontAsk);
        assert_eq!(permission_of(Some("full")), ChatPermission::BypassPermissions);
        assert_eq!(permission_of(Some(" default ")), ChatPermission::AcceptEdits);
    }

    #[test]
    fn permission_serde_uses_camel_case() {
        let value = serde_json::to_value(ChatPermission::BypassPermissions).unwrap();
        assert_eq!(value, json!("bypassPermissions"));
        let parsed: ChatPermission = serde_json::from_value(json!("acceptEdits")).unwrap();
        assert_eq!(parsed, ChatPermission::AcceptEdits);
    }

    #[test]
    fn journal_record_round_trips_open_fields() {
        let record = JournalRecord::new("message")
            .with("ts", 1_000.0)
            .with("messageId", "m1")
            .with("unknown", json!({"a": 1}));
        let text = serde_json::to_string(&record).unwrap();
        let parsed: JournalRecord = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed.kind, "message");
        assert_eq!(parsed.str_field("messageId"), "m1");
        assert_eq!(parsed.get("unknown"), Some(&json!({"a": 1})));
    }

    #[test]
    fn chat_image_defaults_type_on_deserialize() {
        let image: ChatImage =
            serde_json::from_value(json!({"data": "aGk=", "mimeType": "image/png"})).unwrap();
        assert_eq!(image, ChatImage::new("aGk=", "image/png"));
    }

    #[test]
    fn background_task_badge_prefers_model_then_readable_kind() {
        let task = |kind: &str, model: Option<&str>| ChatBackgroundTask {
            id: "t".into(), description: "d".into(), kind: kind.into(),
            model: model.map(str::to_string), started_at: 0.0,
        };
        assert_eq!(task("local_agent", None).badge(), "agent");
        assert_eq!(task("local_bash", None).badge(), "shell");
        assert_eq!(task("worker", None).badge(), "worker");
        assert_eq!(task("local_agent", Some(" claude-sonnet-4-6[1m] ")).badge(), "claude-sonnet-4-6");
        assert_eq!(task("local_bash", Some("  ")).badge(), "shell");
        let decoded: ChatBackgroundTask = serde_json::from_value(json!({
            "id": "t", "description": "d", "kind": "agent", "startedAt": 1.0
        })).unwrap();
        assert_eq!(decoded.model, None);
    }

    #[test]
    fn chat_image_content_hash_is_stable_across_clones() {
        let a = ChatImage::new("QUJD", "image/png");
        let b = a.clone();
        let c = ChatImage::new("QUJD", "image/jpeg");
        assert_eq!(a.content_hash(), b.content_hash());
        assert_ne!(a.content_hash(), c.content_hash());
        assert_eq!(a, b);
        assert_ne!(a, c);
    }
}
