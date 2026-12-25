//! Persisted chat session records and transcript replay.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::claude::claude_history_records;
use super::codex::codex_rollout_records;
use super::session::ChatDrafts;
use super::timeline::{cap_tool_output, ChatToolState};
use super::types::{ChatImage, ChatPermission, ChatRowModel, JournalRecord};
use super::util::parse_timestamp_ms;
use crate::message::{ChatMessage, MessageStatus, Role};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PersistedChatSession {
    pub id: String,
    #[serde(default)] pub cwd: String,
    #[serde(default)] pub agent: String,
    #[serde(default)] pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub title_auto: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub surface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub chat_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub chat_permission: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub chat_draft: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub chat_drafts: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub chat_draft_index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub chat_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub chat_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub chat_thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub chat_delivery_ledger: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub side: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub side_ordinal: Option<u32>,
}

impl PersistedChatSession {
    pub fn surface_of(&self) -> &'static str { if self.surface.as_deref() == Some("chat") { "chat" } else { "tui" } }
    pub fn permission(&self) -> ChatPermission { super::types::permission_of(self.chat_permission.as_deref()) }
    pub fn drafts(&self) -> ChatDrafts {
        ChatDrafts::restore(self.chat_drafts.as_deref().unwrap_or(&[]), self.chat_draft_index.unwrap_or(0), self.chat_draft.as_deref())
    }
    pub fn set_drafts(&mut self, drafts: &ChatDrafts) {
        let active = drafts.current().to_string();
        self.chat_drafts = Some(drafts.tabs().to_vec());
        self.chat_draft_index = Some(drafts.index() as u32);
        self.chat_draft = (!active.is_empty()).then_some(active);
    }
    pub fn set_model(&mut self, model: Option<&str>) {
        self.chat_model = model.map(str::trim).filter(|m| !m.is_empty()).map(str::to_string);
    }
    pub fn set_title(&mut self, title: &str, auto: bool) {
        if self.title_auto == Some(false) && auto { return; }
        self.title = title.into();
        self.title_auto = Some(auto);
    }
}

pub fn pi_messages_records(messages: &[Value]) -> Vec<JournalRecord> {
    messages
        .iter()
        .filter(|m| m.is_object())
        .map(|m| {
            let mut record = JournalRecord::new("message").with("message", m.clone());
            for key in ["ts", "timestamp"] {
                if let Some(value) = m.get(key) {
                    record = record.with(key, value.clone());
                }
            }
            record
        })
        .collect()
}

pub fn replay_records(agent: &str, transcript: &str) -> Vec<JournalRecord> {
    match agent {
        "claude" => claude_history_records(transcript),
        "codex" => codex_rollout_records(transcript),
        _ => replay_pi_records(transcript),
    }
}

fn replay_pi_records(transcript: &str) -> Vec<JournalRecord> {
    let trimmed = transcript.trim();
    if trimmed.is_empty() { return Vec::new(); }
    if trimmed.starts_with('[') {
        if let Ok(Value::Array(msgs)) = serde_json::from_str::<Value>(trimmed) { return pi_messages_records(&msgs); }
    }
    transcript.split('\n').filter_map(|line| {
        let v = serde_json::from_str::<Value>(line.trim()).ok()?;
        if v.get("type").and_then(Value::as_str) == Some("message") {
            let m = v.get("message")?;
            let mut record = JournalRecord::new("message").with("message", m.clone());
            for key in ["ts", "timestamp"] {
                if let Some(ts) = v.get(key) { record = record.with(key, ts.clone()); }
            }
            Some(record)
        } else if v.get("role").is_some() {
            Some(JournalRecord::new("message").with("message", v))
        } else {
            None
        }
    }).collect()
}

fn extract_content_text(content: Option<&Value>, include_thinking: bool) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks.iter().filter_map(|b| match b {
            Value::String(s) => Some(s.as_str()),
            _ => match b.get("type").and_then(Value::as_str) {
                Some("text") => b.get("text").and_then(Value::as_str),
                Some("thinking") if include_thinking => b.get("thinking").and_then(Value::as_str),
                _ => None,
            },
        }).collect(),
        Some(Value::Object(o)) if !include_thinking => o.get("text").and_then(Value::as_str).unwrap_or("").into(),
        _ => String::new(),
    }
}

pub fn content_text(content: Option<&Value>) -> String { extract_content_text(content, true) }

fn content_images(content: Option<&Value>) -> Vec<ChatImage> {
    let Some(Value::Array(blocks)) = content else { return Vec::new(); };
    blocks.iter().filter_map(|b| {
        if b.get("type").and_then(Value::as_str) != Some("image") { return None; }
        let data = b.get("data").and_then(Value::as_str)?;
        let mime = b.get("mimeType").or_else(|| b.pointer("/source/media_type")).and_then(Value::as_str).unwrap_or("image/png");
        Some(ChatImage::new(data, mime))
    }).collect()
}

fn ts_of(r: &JournalRecord) -> Option<i64> {
    let parse = |value: Option<&Value>| {
        value
            .map(parse_timestamp_ms)
            .filter(|t| t.is_finite() && *t > 0.0)
            .map(|t| t as i64)
    };
    parse(r.get("ts"))
        .or_else(|| parse(r.get("timestamp")))
        .or_else(|| parse(r.get("message").and_then(|m| m.get("timestamp"))))
        .or_else(|| parse(r.get("message").and_then(|m| m.get("ts"))))
}

pub fn content_thinking(content: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(blocks)) = content else { return Vec::new(); };
    blocks.iter().filter_map(|b| {
        if !matches!(b.get("type").and_then(Value::as_str), Some("thinking" | "reasoning")) { return None; }
        b.get("thinking").or_else(|| b.get("text")).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
    }).collect()
}

fn content_tool_calls(content: Option<&Value>) -> Vec<(String, String, Option<Value>)> {
    let Some(Value::Array(blocks)) = content else { return Vec::new(); };
    blocks.iter().filter_map(|b| {
        if b.get("type").and_then(Value::as_str) != Some("toolCall") { return None; }
        Some((b.get("id").and_then(Value::as_str)?.into(), b.get("name").and_then(Value::as_str).unwrap_or("tool").into(), b.get("arguments").cloned()))
    }).collect()
}

pub fn journal_result_diff(v: Option<&Value>) -> String {
    v.and_then(|v| v.get("details").or_else(|| v.pointer("/result/details")))
        .and_then(|d| d.get("diff")).and_then(Value::as_str).unwrap_or("").into()
}

fn push_tool_start(messages: &mut Vec<ChatMessage>, id: &str, name: &str, args: Option<&Value>, ts: Option<i64>) {
    let name = if name.is_empty() { "tool" } else { name };
    if let Some(existing) = messages.iter_mut().rev().find(|m| m.role == Role::Tool && m.tool.as_ref().is_some_and(|t| t.id == id)) {
        if let Some(t) = existing.tool.as_mut() {
            if t.name.is_empty() { t.name = name.into(); }
            if let Some(a) = args { t.args = Some(a.clone()); }
            t.running = true;
        }
        existing.status = MessageStatus::Streaming;
        return;
    }
    let mut tool = ChatToolState::new(id, name);
    tool.args = args.cloned();
    let mut row = ChatMessage::new(Role::Tool, format!("Tool: {name}")).with_status(MessageStatus::Streaming).with_tool(tool);
    if let Some(ts) = ts { row = row.with_timestamp_ms(ts); }
    messages.push(row);
}

fn finish_tool_row(messages: &mut Vec<ChatMessage>, id: &str, name: &str, result_val: Option<&Value>, output: String, is_error: bool) {
    let idx = (!id.is_empty())
        .then(|| messages.iter().rposition(|m| m.role == Role::Tool && m.tool.as_ref().is_some_and(|t| t.id == id)))
        .flatten()
        .or_else(|| messages.iter().rposition(|m| m.role == Role::Tool && m.tool.as_ref().is_some_and(|t| t.running)))
        .unwrap_or_else(|| { push_tool_start(messages, id, name, None, None); messages.len() - 1 });
    let diff = journal_result_diff(result_val);
    let details = result_val.and_then(|v| v.get("details").or_else(|| v.pointer("/result/details")))
        .filter(|d| d.get("tasks").is_some_and(Value::is_array) || d.get("goal").is_some_and(Value::is_object)).cloned();
    let msg = &mut messages[idx];
    if let Some(t) = msg.tool.as_mut() {
        t.running = false; t.is_error = is_error;
        if !output.is_empty() { t.output = cap_tool_output(&output); }
        if !diff.is_empty() { t.diff = diff; }
        if details.is_some() { t.details = details; }
    }
    msg.status = if is_error { MessageStatus::Error } else { MessageStatus::Complete };
    msg.text = if output.is_empty() { format!("Tool: {name}") } else { format!("Tool: {name} → {}", &output[..output.floor_char_boundary(output.len().min(400))]) };
}
fn record_model(r: &JournalRecord) -> Option<ChatRowModel> {
    if let Some(m) = r.get("model").and_then(|v| serde_json::from_value::<ChatRowModel>(v.clone()).ok()) { return ChatRowModel::clean(m.provider.as_deref(), &m.id); }
    let m = r.get("message").filter(|m| m.get("role").and_then(Value::as_str) == Some("assistant"))?;
    ChatRowModel::clean(m.get("provider").and_then(Value::as_str), m.get("model").and_then(Value::as_str)?)
}

fn build_row(role: Role, text: String, r: &JournalRecord, images: Vec<ChatImage>) -> ChatMessage {
    let mut row = ChatMessage::new(role, text).with_status(MessageStatus::Complete);
    if let Some(id) = r.get("messageId").and_then(Value::as_str) { row = row.with_id(id); }
    if !images.is_empty() { row = row.with_images(images); }
    if let Some(ts) = ts_of(r) { row = row.with_timestamp_ms(ts); }
    row.model = record_model(r);
    row
}

pub fn records_to_messages(records: &[JournalRecord]) -> Vec<ChatMessage> {
    let mut messages = Vec::new();
    for r in records {
        match r.kind.as_str() {
            "message" => {
                let Some(m) = r.get("message") else { continue; };
                let (role, content) = (m.get("role").and_then(Value::as_str).unwrap_or("assistant"), m.get("content"));
                let (text, imgs) = (content_text(content), content_images(content));
                if text.trim().is_empty() && imgs.is_empty() { continue; }
                match role {
                    "user" if !text.contains("[Request interrupted by user]") => {
                        let steer = r.bool_field("steer") == Some(true)
                            || m.get("steer").and_then(Value::as_bool) == Some(true)
                            || m.get("steering").and_then(Value::as_bool) == Some(true);
                        messages.push(build_row(Role::User, text, r, imgs).with_steer(steer));
                    }
                    "assistant" => {
                        for th in content_thinking(content) {
                            let mut row = ChatMessage::new(Role::Reasoning, th).with_status(MessageStatus::Complete);
                            if let Some(ts) = ts_of(r) { row = row.with_timestamp_ms(ts); }
                            messages.push(row);
                        }
                        messages.push(build_row(Role::Assistant, extract_content_text(content, false), r, imgs));
                        for (id, name, args) in content_tool_calls(content) { push_tool_start(&mut messages, &id, &name, args.as_ref(), ts_of(r)); }
                        let ms = m.get("durationMs").or_else(|| m.get("duration_ms")).and_then(Value::as_f64);
                        if let Some(ms) = ms.filter(|ms| ms.is_finite() && *ms > 0.0) {
                            if let Some(user) = messages.iter_mut().rev().find(|row| row.role == Role::User && !row.steer) {
                                let value = ms.round() as i64;
                                user.duration_ms = Some(user.duration_ms.map_or(value, |old| old.max(value)));
                            }
                        }
                    }
                    "toolResult" => {
                        let id = m.get("toolCallId").and_then(Value::as_str).unwrap_or("");
                        if !id.is_empty() {
                            finish_tool_row(&mut messages, id, m.get("toolName").and_then(Value::as_str).unwrap_or("tool"),
                                Some(m), text, m.get("isError").and_then(Value::as_bool) == Some(true));
                        }
                    }
                    "system" => messages.push(ChatMessage::new(Role::System, text).with_status(MessageStatus::Complete)),
                    _ => {}
                }
            }
            "text_delta" | "text_end" => {
                let is_delta = r.kind == "text_delta";
                let text = r.str_field(if is_delta { "delta" } else { "text" });
                if text.is_empty() { continue; }
                if matches!(r.str_field("channel"), "reasoning" | "thinking") {
                    let (mid, block) = (r.str_field("messageId"), r.num_field("blockIndex").unwrap_or(0.0) as i64);
                    let key = if mid.is_empty() { format!("reasoning:{block}") } else { format!("{mid}:reasoning:{block}") };
                    let status = if is_delta { MessageStatus::Streaming } else { MessageStatus::Complete };
                    if let Some(last) = messages.iter_mut().rev().find(|m| m.role == Role::Reasoning && m.id.as_deref() == Some(key.as_str())) {
                        if is_delta { last.text.push_str(text); } else { last.text = text.into(); }
                        last.status = status;
                    } else {
                        let mut row = ChatMessage::new(Role::Reasoning, text).with_id(key).with_status(status);
                        if let Some(ts) = ts_of(r) { row = row.with_timestamp_ms(ts); }
                        messages.push(row);
                    }
                    continue;
                }
                let last_asst = messages.last().is_some_and(|m| m.role == Role::Assistant && m.status == MessageStatus::Complete);
                if last_asst && is_delta { if let Some(last) = messages.last_mut() { last.text.push_str(text); if let Some(m) = record_model(r) { last.model = Some(m); } } }
                else if !is_delta && !last_asst { let mut row = ChatMessage::new(Role::Assistant, text); row.model = record_model(r); messages.push(row); }
            }
            "tool_start" => {
                let id = match r.str_field("toolCallId") { "" => "tool", s => s };
                let name = match r.str_field("toolName") { "" => "tool", s => s };
                push_tool_start(&mut messages, id, name, r.get("args"), ts_of(r));
            }
            "tool_update" => {
                let id = r.str_field("toolCallId");
                let partial = r.get("partialResult").map(content_text_nonempty).unwrap_or_default();
                if !id.is_empty() && !partial.is_empty() {
                    if let Some(last) = messages.iter_mut().rev().find(|m| m.role == Role::Tool && m.tool.as_ref().is_some_and(|t| t.id == id)) {
                        if let Some(t) = last.tool.as_mut() { t.output = cap_tool_output(&partial); }
                        last.text = format!("Tool: {}", &partial[..partial.floor_char_boundary(partial.len().min(400))]);
                    }
                }
            }
            "tool_end" => {
                let id = r.str_field("toolCallId");
                let name = match r.str_field("toolName") { "" => "tool", s => s };
                if !id.is_empty() && !messages.iter().any(|m| m.role == Role::Tool && m.tool.as_ref().is_some_and(|t| t.id == id)) {
                    push_tool_start(&mut messages, id, name, r.get("args"), ts_of(r));
                }
                let rv = r.get("result").or_else(|| r.get("output"));
                finish_tool_row(&mut messages, id, name, rv, rv.map(content_text_nonempty).unwrap_or_default(), r.bool_field("isError") == Some(true));
            }
            "error" => {
                let msg = match r.str_field("message") { "" => r.str_field("text"), s => s };
                let text = if msg.is_empty() { "The agent reported an error." } else { msg };
                messages.push(ChatMessage::new(Role::System, format!("Error: {text}")).with_status(MessageStatus::Error));
            }
            "notice" | "compaction_end" => {
                let text = match r.str_field("text") { "" => r.str_field("summary"), s => s };
                if !text.is_empty() { messages.push(ChatMessage::new(Role::System, text)); }
            }
            "turn_duration" => {
                let ms = r.num_field("durationMs").or_else(|| r.num_field("duration_ms")).unwrap_or(0.0);
                if ms.is_finite() && ms > 0.0 {
                    if let Some(user) = messages.iter_mut().rev().find(|m| m.role == Role::User && !m.steer) {
                        user.duration_ms = Some(ms.round() as i64);
                    }
                }
            }
            _ => {}
        }
    }
    messages
}

fn content_text_nonempty(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Object(o) => o.get("content").map(|c| content_text(Some(c)))
            .unwrap_or_else(|| o.get("output").or_else(|| o.get("text")).and_then(Value::as_str).unwrap_or("").into()),
        Value::Array(_) => content_text(Some(value)),
        _ => String::new(),
    }
}

pub fn replay_messages(agent: &str, transcript: &str) -> Vec<ChatMessage> { records_to_messages(&replay_records(agent, transcript)) }
pub fn replay_pi_messages(messages: &[Value]) -> Vec<ChatMessage> { records_to_messages(&pi_messages_records(messages)) }
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn replay_preserves_message_models_for_all_agents() {
        let pi = vec![json!({
            "role": "assistant",
            "provider": "anthropic",
            "model": "claude-sonnet-4-5",
            "content": [{"type": "text", "text": "hi"}]
        })];
        let rows = replay_pi_messages(&pi);
        assert_eq!(
            rows[0].model.as_ref().map(|m| (m.provider.as_deref(), m.id.as_str())),
            Some((Some("anthropic"), "claude-sonnet-4-5"))
        );

        let claude = json!({
            "type": "assistant",
            "requestedModel": "deepseek-flash[1m]",
            "message": {"id": "m1", "role": "assistant", "model": "deepseek-flash", "content": [{"type": "text", "text": "hello"}]}
        })
        .to_string();
        let rows = replay_messages("claude", &claude);
        assert_eq!(rows[0].model, Some(ChatRowModel::new(Some("claude"), "deepseek-flash[1m]")));

        let codex = [
            json!({"timestamp": "2026-11-25T01:00:00.000Z", "type": "turn_context", "payload": {"model": "gpt-5.1-codex"}}),
            json!({
                "timestamp": "2026-11-25T01:00:01.000Z",
                "type": "event_msg",
                "payload": {
                    "type": "item_completed",
                    "item": {"type": "AgentMessage", "id": "a1", "content": [{"type": "text", "text": "done"}]}
                }
            }),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        let rows = replay_messages("codex", &codex);
        assert_eq!(rows[0].model, Some(ChatRowModel::new(Some("codex"), "gpt-5.1-codex")));
    }

    #[test]
    fn persisted_session_round_trips_and_defaults_permission() {
        let json = json!({
            "id": "tab1",
            "cwd": "C:/work",
            "agent": "claude",
            "title": "Hello",
            "titleAuto": true,
            "conversationId": "uuid",
            "surface": "chat",
            "chatModel": "sonnet",
            "chatPermission": "plan",
            "chatDraft": "draft text",
            "chatDrafts": ["draft text", ""],
            "chatDraftIndex": 0,
            "chatEffort": "high"
        });
        let record: PersistedChatSession = serde_json::from_value(json).unwrap();
        assert_eq!(record.surface_of(), "chat");
        assert_eq!(record.permission(), ChatPermission::Plan);
        assert_eq!(record.chat_model.as_deref(), Some("sonnet"));
        let back = serde_json::to_value(&record).unwrap();
        assert_eq!(back["conversationId"], "uuid");
        assert_eq!(back["chatDraftIndex"], 0);
        assert_eq!(back["titleAuto"], true);

        let legacy = PersistedChatSession {
            id: "tab2".into(),
            chat_draft: Some("legacy".into()),
            surface: Some("weird".into()),
            ..Default::default()
        };
        assert_eq!(legacy.surface_of(), "tui");
        assert_eq!(legacy.permission(), ChatPermission::BypassPermissions);
        assert_eq!(legacy.drafts().current(), "legacy");
        let invalid = PersistedChatSession {
            chat_permission: Some("nope".into()),
            ..Default::default()
        };
        assert_eq!(invalid.permission(), ChatPermission::AcceptEdits);
    }

    #[test]
    fn persisted_session_draft_and_title_mutations() {
        let mut record = PersistedChatSession::default();
        let mut drafts = ChatDrafts::new();
        drafts.set_current("first");
        drafts.add();
        drafts.set_current("second");
        record.set_drafts(&drafts);
        assert_eq!(record.chat_draft.as_deref(), Some("second"));
        assert_eq!(record.chat_drafts.as_ref().unwrap().len(), 2);
        assert_eq!(record.chat_draft_index, Some(1));
        let restored = record.drafts();
        assert_eq!(restored.tabs(), drafts.tabs());
        assert_eq!(restored.index(), drafts.index());

        record.set_model(Some(" sonnet "));
        assert_eq!(record.chat_model.as_deref(), Some("sonnet"));
        record.set_model(Some("  "));
        assert!(record.chat_model.is_none());

        record.set_title("First prompt", true);
        assert_eq!(record.title_auto, Some(true));
        // A seed never replaces a generated title.
        record.set_title("Generated", true);
        assert_eq!(record.title, "Generated");
        // A rename by hand blocks auto titles.
        record.set_title("My name", false);
        assert_eq!(record.title, "My name");
        record.set_title("Late seed", true);
        assert_eq!(record.title, "My name");
        assert_eq!(record.title_auto, Some(false));
    }

    #[test]
    fn replay_pi_messages_builds_user_and_assistant_rows() {
        let messages = vec![
            json!({"role": "user", "content": "hello"}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "hi there"}]}),
            json!({"role": "user", "content": [{"type": "text", "text": "look"}, {"type": "image", "data": "QUJD", "mimeType": "image/png"}]}),
        ];
        let rows = replay_pi_messages(&messages);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].role, Role::User);
        assert_eq!(rows[0].text, "hello");
        assert_eq!(rows[1].role, Role::Assistant);
        assert_eq!(rows[1].text, "hi there");
        assert_eq!(rows[2].images.len(), 1);
        assert_eq!(rows[2].images[0].mime_type, "image/png");
    }

    #[test]
    fn replay_pi_jsonl_accepts_entries_and_array() {
        let jsonl = [
            r#"{"type":"message","message":{"role":"user","content":"q1"}}"#,
            r#"{"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"a1"}]}}"#,
            r#"{"role":"user","content":"q2"}"#,
            "not json",
        ]
        .join("\n");
        let rows = replay_messages("pi", &jsonl);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].text, "q1");
        assert_eq!(rows[1].text, "a1");
        assert_eq!(rows[2].text, "q2");
        let array = serde_json::to_string(&vec![json!({"role": "user", "content": "q"})]).unwrap();
        assert_eq!(replay_messages("pi", &array).len(), 1);
        assert!(replay_messages("pi", "").is_empty());
    }

    #[test]
    fn replay_claude_transcript_into_messages() {
        let lines = [
            json!({"type":"user","uuid":"u1","timestamp":"2026-11-25T01:00:00.000Z","message":{"role":"user","content":"fix it"}}),
            json!({"type":"assistant","timestamp":"2026-11-25T01:00:01.000Z","message":{"role":"assistant","content":[{"type":"text","text":"on it"}]}}),
            json!({"type":"assistant","timestamp":"2026-11-25T01:00:02.000Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}),
            json!({"type":"user","timestamp":"2026-11-25T01:00:03.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        let rows = replay_messages("claude", &lines);
        // user prompt, assistant text, tool start, tool_end merged into the open tool row
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].role, Role::User);
        assert_eq!(rows[0].text, "fix it");
        assert_eq!(rows[0].id.as_deref(), Some("u1"));
        assert_eq!(rows[1].role, Role::Assistant);
        assert_eq!(rows[1].text, "on it");
        assert_eq!(rows[2].role, Role::Tool);
        assert_eq!(rows[2].status, MessageStatus::Complete);
        assert!(rows[2].text.contains("Bash"));
        assert!(rows[2].text.contains("ok"));
    }

    #[test]
    fn replay_codex_rollout_into_messages() {
        let lines = [
            json!({"timestamp":"2026-11-25T01:00:00.000Z","type":"event_msg","payload":{"type":"task_started"}}),
            json!({"timestamp":"2026-11-25T01:00:00.000Z","type":"event_msg","payload":{"type":"item_completed","started_at_ms":1000,"item":{"type":"UserMessage","client_id":"c1","content":[{"type":"text","text":"run tests"}]}}}),
            json!({"timestamp":"2026-11-25T01:00:01.000Z","type":"event_msg","payload":{"type":"item_completed","completed_at_ms":2000,"item":{"type":"AgentMessage","id":"a1","content":[{"type":"text","text":"all green"}]}}}),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        let records = replay_records("codex", &lines);
        assert!(!records.is_empty());
        let rows = records_to_messages(&records);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].text, "run tests");
        assert_eq!(rows[1].text, "all green");
    }

    #[test]
    fn records_to_messages_handles_error_notice_and_tools() {
        let records = vec![
            JournalRecord::new("tool_start")
                .with("toolName", "Read")
                .with("ts", 1000.0),
            JournalRecord::new("tool_end")
                .with("toolName", "Read")
                .with("result", json!({"content": "file body"}))
                .with("isError", false),
            JournalRecord::new("error").with("message", "boom"),
            JournalRecord::new("notice").with("text", "hello"),
            JournalRecord::new("message").with(
                "message",
                json!({"role": "user", "content": "[Request interrupted by user]"}),
            ),
        ];
        let rows = records_to_messages(&records);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].role, Role::Tool);
        assert_eq!(rows[0].status, MessageStatus::Complete);
        assert!(rows[0].text.contains("file body"));
        assert_eq!(rows[1].status, MessageStatus::Error);
        assert!(rows[1].text.contains("boom"));
        assert_eq!(rows[2].text, "hello");
        assert_eq!(rows[0].timestamp_ms, Some(1000));
    }

    #[test]
    fn persisted_record_round_trips_thinking_and_delivery_ledger() {
        let mut record = PersistedChatSession {
            id: "s_1".into(),
            cwd: "C:/w".into(),
            agent: "pi".into(),
            title: "T".into(),
            title_auto: Some(true),
            conversation_id: Some("conv".into()),
            surface: Some("chat".into()),
            chat_model: Some("m".into()),
            chat_permission: Some("acceptEdits".into()),
            chat_provider: Some("p".into()),
            chat_effort: Some("high".into()),
            chat_thinking: Some("max".into()),
            chat_delivery_ledger: Some(serde_json::json!({"version": 1, "agent": "pi"})),
            side: Some(true),
            side_ordinal: Some(2),
            ..Default::default()
        };
        record.set_drafts(&ChatDrafts::restore(&["a".into(), "b".into()], 1, None));
        let json = serde_json::to_value(&record).unwrap();
        assert_eq!(json["chatThinking"], "max");
        assert_eq!(json["chatDeliveryLedger"]["version"], 1);
        let back: PersistedChatSession = serde_json::from_value(json).unwrap();
        assert_eq!(back.chat_thinking.as_deref(), Some("max"));
        assert_eq!(back.chat_delivery_ledger, record.chat_delivery_ledger);
        assert_eq!(back.drafts().current(), "b");
        // Missing new fields decode as None (older workspace.json stays valid).
        let old: PersistedChatSession = serde_json::from_value(serde_json::json!({"id": "s"})).unwrap();
        assert!(old.chat_thinking.is_none() && old.chat_delivery_ledger.is_none());
    }

    #[test]
    fn replay_pi_thinking_stays_out_of_assistant_text() {
        let messages = vec![json!({
            "role": "assistant",
            "content": [
                { "type": "thinking", "thinking": "secret plan" },
                { "type": "text", "text": "public answer" },
                { "type": "toolCall", "id": "t1", "name": "read", "arguments": { "path": "a.rs" } }
            ]
        })];
        let rows = replay_pi_messages(&messages);
        assert_eq!(rows[0].role, Role::Reasoning);
        assert_eq!(rows[0].text, "secret plan");
        assert_eq!(rows[1].role, Role::Assistant);
        assert_eq!(rows[1].text, "public answer");
        assert_eq!(rows[2].role, Role::Tool);
        assert_eq!(rows[2].tool.as_ref().unwrap().argument_summary(), "a.rs");
    }

    #[test]
    fn replay_attaches_turn_duration_to_latest_user_row() {
        let lines = [
            json!({"timestamp":"2026-11-25T01:00:00.000Z","type":"event_msg","payload":{"type":"task_started"}}),
            json!({"timestamp":"2026-11-25T01:00:00.000Z","type":"event_msg","payload":{"type":"item_completed","started_at_ms":1000,"item":{"type":"UserMessage","content":[{"type":"text","text":"first"}]}}}),
            json!({"timestamp":"2026-11-25T01:00:01.000Z","type":"event_msg","payload":{"type":"item_completed","completed_at_ms":2000,"item":{"type":"AgentMessage","content":[{"type":"text","text":"one"}]}}}),
            json!({"timestamp":"2026-11-25T01:00:05.000Z","type":"event_msg","payload":{"type":"task_complete","duration_ms":4000}}),
            json!({"timestamp":"2026-11-25T01:00:06.000Z","type":"event_msg","payload":{"type":"task_started"}}),
            json!({"timestamp":"2026-11-25T01:00:06.000Z","type":"event_msg","payload":{"type":"item_completed","started_at_ms":6000,"item":{"type":"UserMessage","content":[{"type":"text","text":"second"}]}}}),
            json!({"timestamp":"2026-11-25T01:00:07.000Z","type":"event_msg","payload":{"type":"item_completed","completed_at_ms":7000,"item":{"type":"AgentMessage","content":[{"type":"text","text":"two"}]}}}),
            json!({"timestamp":"2026-11-25T01:00:09.500Z","type":"event_msg","payload":{"type":"task_complete","duration_ms":2500}}),
        ]
        .iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        let rows = replay_messages("codex", &lines);
        let users: Vec<&ChatMessage> = rows.iter().filter(|m| m.role == Role::User).collect();
        assert_eq!(users.len(), 2);
        assert_eq!(users[0].duration_ms, Some(4000));
        assert_eq!(users[1].duration_ms, Some(2500));
        assert!(rows.iter().filter(|m| m.role != Role::User).all(|m| m.duration_ms.is_none()));

        let ignored = records_to_messages(&[
            JournalRecord::new("message").with("message", json!({"role": "user", "content": "q"})),
            JournalRecord::new("turn_duration").with("durationMs", 0),
        ]);
        assert!(ignored[0].duration_ms.is_none());
    }

    #[test]
    fn replay_pi_messages_preserves_stamps_and_message_duration() {
        let messages = vec![
            json!({"role":"user","content":"q","timestamp":"2026-11-25T01:00:00.000Z"}),
            json!({"role":"assistant","content":[{"type":"text","text":"a"}],"timestamp":"2026-11-25T01:00:05.000Z","durationMs":4200}),
        ];
        let rows = replay_pi_messages(&messages);
        assert_eq!(rows[0].timestamp_ms, Some(1_795_568_400_000));
        assert_eq!(rows[1].timestamp_ms, Some(1_795_568_405_000));
        assert_eq!(rows[0].duration_ms, Some(4200));
        assert_eq!(rows[1].duration_ms, None);

        let numeric = vec![
            json!({"role":"user","content":"q","ts":1234}),
            json!({"role":"assistant","content":"a","ts":2345,"durationMs":1110}),
        ];
        let rows = replay_pi_messages(&numeric);
        assert_eq!(rows[0].timestamp_ms, Some(1234));
        assert_eq!(rows[1].timestamp_ms, Some(2345));
        assert_eq!(rows[0].duration_ms, Some(1110));
    }

    #[test]
    fn codex_rollout_replay_attributes_task_duration_to_opener_not_steer() {
        let lines = [
            json!({"timestamp":"2026-11-25T01:00:00.000Z","type":"event_msg","payload":{"type":"task_started"}}),
            json!({"timestamp":"2026-11-25T01:00:00.000Z","type":"event_msg","payload":{"type":"item_completed","started_at_ms":1000,"item":{"type":"UserMessage","content":[{"type":"text","text":"first"}]}}}),
            json!({"timestamp":"2026-11-25T01:00:01.000Z","type":"event_msg","payload":{"type":"item_completed","completed_at_ms":2000,"item":{"type":"AgentMessage","content":[{"type":"text","text":"one"}]}}}),
            json!({"timestamp":"2026-11-25T01:00:03.000Z","type":"event_msg","payload":{"type":"item_completed","started_at_ms":3000,"item":{"type":"UserMessage","content":[{"type":"text","text":"steer now"}]}}}),
            json!({"timestamp":"2026-11-25T01:00:04.000Z","type":"event_msg","payload":{"type":"item_completed","completed_at_ms":4000,"item":{"type":"AgentMessage","content":[{"type":"text","text":"two"}]}}}),
            json!({"timestamp":"2026-11-25T01:00:09.000Z","type":"event_msg","payload":{"type":"task_complete","duration_ms":9000}}),
        ]
        .iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        let rows = replay_messages("codex", &lines);
        let users: Vec<&ChatMessage> = rows.iter().filter(|m| m.role == Role::User).collect();
        assert_eq!(users.len(), 2);
        assert!(!users[0].steer && users[0].duration_ms == Some(9000), "{users:?}");
        assert!(users[1].steer && users[1].duration_ms.is_none(), "{users:?}");
    }

    #[test]
    fn codex_turn_history_and_pi_explicit_flags_mark_steer_rows() {
        use super::super::codex::codex_history_records;
        let turns = vec![json!({
            "id": "t1", "status": "completed", "startedAt": 1, "completedAt": 10, "durationMs": 9000,
            "items": [
                {"type": "userMessage", "id": "u1", "content": [{"type": "text", "text": "first"}]},
                {"type": "userMessage", "id": "u2", "content": [{"type": "text", "text": "steer"}]},
            ]
        })];
        let rows = records_to_messages(&codex_history_records(&turns));
        assert!(!rows[0].steer && rows[0].duration_ms == Some(9000));
        assert!(rows[1].steer && rows[1].duration_ms.is_none());

        let pi = vec![
            json!({"role":"user","content":"q","timestamp":1000}),
            json!({"role":"user","content":"mid","steer":true,"timestamp":2000}),
            json!({"role":"assistant","content":"a","timestamp":5000,"durationMs":4000}),
        ];
        let rows = replay_pi_messages(&pi);
        assert!(!rows[0].steer && rows[0].duration_ms == Some(4000));
        assert!(rows[1].steer && rows[1].duration_ms.is_none());
    }
}
