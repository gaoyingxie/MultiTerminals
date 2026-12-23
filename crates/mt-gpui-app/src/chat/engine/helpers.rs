//! Text, image, trace and summary helpers for the chat engine.
//!
//! Codex item/diff parsing lives in `mt_gpui_chat::model::codex` and thinking/diff
//! extraction lives in `mt_gpui_chat::model::persist`.

use mt_gpui_chat::model::types::{ChatImage, ChatTraceEntry};
use serde_json::Value;

pub(super) fn legacy_tool_line(name: &str, args: Option<&Value>) -> String {
    let summary = summarize_args(args);
    if summary.is_empty() {
        format!("Tool: {name}")
    } else {
        format!("Tool: {name} {summary}")
    }
}

pub(super) fn structured_details(result: Option<&Value>) -> Option<Value> {
    let value = result?;
    let details = value
        .get("details")
        .or_else(|| value.get("result").and_then(|inner| inner.get("details")))?;
    let is_tasks = details.get("tasks").is_some_and(Value::is_array);
    let is_goal = details.get("goal").is_some_and(Value::is_object);
    (is_tasks || is_goal).then(|| details.clone())
}

fn image_from_block(block: &Value) -> Option<ChatImage> {
    if block.get("type").and_then(Value::as_str) != Some("image") {
        return None;
    }
    let source = block.get("source");
    let data = block
        .get("data")
        .and_then(Value::as_str)
        .or_else(|| source.and_then(|s| s.get("data")).and_then(Value::as_str))?;
    let mime = block
        .get("mimeType")
        .and_then(Value::as_str)
        .or_else(|| source.and_then(|s| s.get("media_type")).and_then(Value::as_str))
        .unwrap_or("image/png");
    Some(ChatImage::new(data, mime))
}

pub(super) fn images_of_value(value: Option<&Value>) -> Vec<ChatImage> {
    let Some(value) = value else {
        return Vec::new();
    };
    match value {
        Value::Array(items) => items.iter().filter_map(image_from_block).collect(),
        Value::Object(object) => {
            if let Some(content) = object.get("content") {
                images_of_value(Some(content))
            } else if let Some(content) = object.get("result").and_then(|r| r.get("content")) {
                images_of_value(Some(content))
            } else {
                image_from_block(value).into_iter().collect()
            }
        }
        _ => Vec::new(),
    }
}

pub(super) fn result_images(result: Option<&Value>) -> Vec<ChatImage> {
    images_of_value(result)
}

pub(super) fn trace_entries(value: Option<&Value>) -> Vec<ChatTraceEntry> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|entry| {
            let kind = entry.get("kind").and_then(Value::as_str)?;
            if !matches!(kind, "text" | "thinking" | "tool") {
                return None;
            }
            Some(ChatTraceEntry {
                kind: kind.to_string(),
                text: entry.get("text").and_then(Value::as_str).map(str::to_string),
                id: entry.get("id").and_then(Value::as_str).map(str::to_string),
                name: entry.get("name").and_then(Value::as_str).map(str::to_string),
                args: entry.get("args").cloned(),
                output: entry.get("output").and_then(Value::as_str).map(str::to_string),
                is_error: entry.get("isError").and_then(Value::as_bool),
            })
        })
        .collect()
}

pub fn extract_text(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(text) => Some(text.clone()),
                Value::Object(obj) => {
                    if obj.get("type").and_then(Value::as_str) == Some("text") {
                        obj.get("text").and_then(Value::as_str).map(str::to_string)
                    } else if let Some(content) = obj.get("content") {
                        let text = extract_text(Some(content));
                        (!text.is_empty()).then_some(text)
                    } else {
                        None
                    }
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(obj) => {
            if let Some(content) = obj.get("content") {
                let text = extract_text(Some(content));
                if !text.is_empty() {
                    return text;
                }
            }
            obj.get("text")
                .or_else(|| obj.get("output"))
                .or_else(|| obj.get("result"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        }
        _ => String::new(),
    }
}

pub(super) fn summarize_args(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    match value {
        Value::String(s) => truncate(s, 80),
        Value::Object(obj) => {
            for key in ["command", "path", "file_path", "pattern", "query"] {
                if let Some(found) = obj.get(key).and_then(Value::as_str) {
                    return truncate(found, 80);
                }
            }
            truncate(&value.to_string(), 80)
        }
        _ => truncate(&value.to_string(), 80),
    }
}

pub(super) fn truncate(text: &str, max_chars: usize) -> String {
    let clean = text.replace('\n', " ");
    if clean.chars().count() <= max_chars {
        clean
    } else {
        let mut out: String = clean.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}
