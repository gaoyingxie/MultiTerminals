//! Pure Claude protocol readers from `chat-claude.ts`.

use std::collections::HashMap;

use serde_json::{json, Map, Value};

use crate::model::context::{cache_hit_rate, explicit_context_window, resolve_context_window};
use crate::model::types::{ChatImage, ChatRowModel, ChatTraceEntry, ChatUsage, JournalRecord, ModelChoice};
use crate::model::util::{non_empty_val, parse_timestamp_ms};

pub use crate::model::approval::needs_approval;

fn blocks_of(value: &Value) -> Vec<&Map<String, Value>> {
    value.as_array().map(|a| a.iter().filter_map(Value::as_object).collect()).unwrap_or_default()
}

fn text_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(_) => blocks_of(value).iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect(),
        _ => String::new(),
    }
}

fn transcript_images(content: &Value) -> Vec<ChatImage> {
    blocks_of(content).into_iter().filter_map(|row| {
        if row.get("type").and_then(Value::as_str) != Some("image") { return None; }
        let src = row.get("source").and_then(Value::as_object)?;
        if src.get("type").and_then(Value::as_str) != Some("base64") { return None; }
        Some(ChatImage::new(src.get("data").and_then(Value::as_str)?, src.get("media_type").and_then(Value::as_str)?))
    }).collect()
}

pub fn claude_usage(value: &Value, model: Option<&str>, explicit_window: Option<u64>, catalog_window: Option<u64>) -> Option<ChatUsage> {
    let raw = value.as_object()?;
    let num = |k: &str| raw.get(k).and_then(Value::as_f64).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0);
    let (input, output, cache_read, cache_write) = (num("input_tokens"), num("output_tokens"), num("cache_read_input_tokens"), num("cache_creation_input_tokens"));
    let context = input + cache_read + cache_write;
    if context == 0.0 && output == 0.0 { return None; }
    let explicit = explicit_window.or_else(|| explicit_context_window(value));
    let window = resolve_context_window(explicit, catalog_window, model) as f64;
    Some(ChatUsage {
        context, window, percent: ((context / window) * 100.0).round().min(100.0),
        input, output, cache_read, cache_write, tps: None,
        cache_hit_rate: cache_hit_rate(input, cache_read, cache_write),
        estimated: explicit.is_none().then_some(true),
    })
}

pub fn claude_transcript_usage(jsonl: &str) -> Option<ChatUsage> {
    claude_transcript_usage_with_window(jsonl, None)
}

pub fn claude_transcript_usage_with_window(jsonl: &str, catalog_window: Option<u64>) -> Option<ChatUsage> {
    for line in jsonl.split('\n').rev() {
        let Ok(parsed) = serde_json::from_str::<Value>(line.trim()) else { continue; };
        let Some(entry) = parsed.as_object() else { continue; };
        if entry.get("type").and_then(Value::as_str) != Some("assistant")
            || entry.get("isSidechain").and_then(Value::as_bool) == Some(true) { continue; }
        let Some(msg) = entry.get("message") else { continue; };
        let Some(usage) = msg.get("usage") else { continue; };
        let model = non_empty_val(entry.get("requestedModel")).or_else(|| non_empty_val(msg.get("model")));
        let explicit = explicit_context_window(usage).or_else(|| explicit_context_window(msg)).or_else(|| explicit_context_window(&parsed));
        if let Some(res) = claude_usage(usage, model, explicit, catalog_window) { return Some(res); }
    }
    None
}

fn user_blocks(text: &str, images: &[ChatImage]) -> Vec<Value> {
    let mut blocks = Vec::new();
    if !text.is_empty() { blocks.push(json!({"type": "text", "text": text})); }
    blocks.extend(images.iter().filter_map(|img| serde_json::to_value(img).ok()));
    blocks
}

fn push_assistant_block(records: &mut Vec<JournalRecord>, at: f64, id: String, model: Option<&ChatRowModel>, block: Value) {
    let mut rec = JournalRecord::new("message").with("ts", at).with("messageId", id);
    if let Some(m) = model.and_then(|m| serde_json::to_value(m).ok()) { rec.fields.insert("model".into(), m); }
    rec.fields.insert("message".into(), json!({"role": "assistant", "content": [block]}));
    records.push(rec);
}

pub fn claude_history_records(jsonl: &str) -> Vec<JournalRecord> {
    let (mut records, mut tool_names, mut traces) = (Vec::new(), HashMap::<String, String>::new(), HashMap::<String, Vec<ChatTraceEntry>>::new());
    let null = Value::Null;
    for line in jsonl.split('\n') {
        let Ok(parsed) = serde_json::from_str::<Value>(line.trim()) else { continue; };
        let Some(entry) = parsed.as_object() else { continue; };
        if entry.get("isMeta").and_then(Value::as_bool) == Some(true)
            || parsed.pointer("/origin/kind").and_then(Value::as_str) == Some("task-notification") { continue; }
        let at = parse_timestamp_ms(entry.get("timestamp").unwrap_or(&null));
        if let Some(att) = entry.get("attachment").and_then(Value::as_object) {
            if att.get("type").and_then(Value::as_str) == Some("queued_command") {
                let prompt = att.get("prompt").unwrap_or(&null);
                let blocks = user_blocks(text_of(prompt).trim(), &transcript_images(prompt));
                if !blocks.is_empty() {
                    records.push(JournalRecord::new("message").with("ts", at).with("message", json!({"role": "user", "content": blocks})));
                }
                continue;
            }
        }
        let Some(message) = entry.get("message").and_then(Value::as_object) else { continue; };
        let parent = entry.get("parent_tool_use_id").and_then(Value::as_str).unwrap_or("");
        let (content, entry_type) = (message.get("content").unwrap_or(&null), entry.get("type").and_then(Value::as_str));

        if entry.get("isSidechain").and_then(Value::as_bool) == Some(true) && !parent.is_empty() {
            let trace = traces.entry(parent.into()).or_default();
            match entry_type {
                Some("assistant") => for b in blocks_of(content) {
                    match b.get("type").and_then(Value::as_str) {
                        Some("thinking") => if let Some(t) = b.get("thinking").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            trace.push(ChatTraceEntry { kind: "thinking".into(), text: Some(t.into()), ..Default::default() });
                        }
                        Some("text") => if let Some(t) = b.get("text").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            trace.push(ChatTraceEntry { kind: "text".into(), text: Some(t.into()), ..Default::default() });
                        }
                        Some("tool_use") => if let Some(id) = b.get("id").and_then(Value::as_str) {
                            let name = b.get("name").and_then(Value::as_str).unwrap_or("tool").to_string();
                            tool_names.insert(id.into(), name.clone());
                            trace.push(ChatTraceEntry { kind: "tool".into(), id: Some(id.into()), name: Some(name), args: b.get("input").cloned(), ..Default::default() });
                        }
                        _ => {}
                    }
                },
                Some("user") => for b in blocks_of(content) {
                    if b.get("type").and_then(Value::as_str) != Some("tool_result") { continue; }
                    if let Some(tid) = b.get("tool_use_id").and_then(Value::as_str) {
                        if let Some(found) = trace.iter_mut().find(|i| i.kind == "tool" && i.id.as_deref() == Some(tid)) {
                            found.output = Some(text_of(b.get("content").unwrap_or(&null)));
                            found.is_error = Some(b.get("is_error").and_then(Value::as_bool) == Some(true));
                        }
                    }
                },
                _ => {}
            }
            if let Ok(v) = serde_json::to_value(trace.as_slice()) {
                records.push(JournalRecord::new("tool_update").with("ts", at).with("toolCallId", parent).with("trace", v));
            }
            continue;
        }

        match entry_type {
            Some("user") => {
                let results: Vec<_> = blocks_of(content).into_iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result") && b.get("tool_use_id").and_then(Value::as_str).is_some())
                    .collect();
                if !results.is_empty() {
                    for b in results {
                        let cid = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("");
                        let img_c = b.get("content").unwrap_or(&null);
                        let imgs = transcript_images(img_c);
                        let mut rec = JournalRecord::new("tool_end").with("ts", at).with("toolCallId", cid)
                            .with("toolName", tool_names.get(cid).cloned().unwrap_or_default())
                            .with("output", text_of(img_c))
                            .with("isError", b.get("is_error").and_then(Value::as_bool) == Some(true));
                        if !imgs.is_empty() { if let Ok(v) = serde_json::to_value(&imgs) { rec.fields.insert("images".into(), v); } }
                        if let Some(v) = traces.get(cid).and_then(|t| serde_json::to_value(t).ok()) { rec.fields.insert("trace".into(), v); }
                        records.push(rec);
                    }
                    continue;
                }
                let (text, imgs) = (text_of(content).trim().to_string(), transcript_images(content));
                if text.contains("[Request interrupted by user]") || (text.is_empty() && imgs.is_empty()) { continue; }
                let mut rec = JournalRecord::new("message").with("ts", at);
                if let Some(eid) = entry.get("uuid").and_then(Value::as_str) { rec.fields.insert("messageId".into(), Value::String(eid.into())); }
                rec.fields.insert("message".into(), json!({"role": "user", "content": user_blocks(&text, &imgs)}));
                records.push(rec);
            }
            Some("assistant") => {
                let mid = message.get("id").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| format!("assistant-{}", records.len()));
                let model = non_empty_val(entry.get("requestedModel")).or_else(|| non_empty_val(message.get("model")))
                    .map(|id| ChatRowModel::new(Some("claude"), id));
                for (index, b) in blocks_of(content).into_iter().enumerate() {
                    match b.get("type").and_then(Value::as_str) {
                        Some("thinking") => if let Some(t) = b.get("thinking").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            push_assistant_block(&mut records, at, format!("{mid}:thinking:{index}"), model.as_ref(), json!({"type": "thinking", "thinking": t}));
                        }
                        Some("text") => if let Some(t) = b.get("text").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            push_assistant_block(&mut records, at, format!("{mid}:text:{index}"), model.as_ref(), json!({"type": "text", "text": t}));
                        }
                        Some("tool_use") => if let Some(id) = b.get("id").and_then(Value::as_str) {
                            let name = b.get("name").and_then(Value::as_str).unwrap_or("tool").to_string();
                            tool_names.insert(id.into(), name.clone());
                            let mut rec = JournalRecord::new("tool_start").with("ts", at).with("toolCallId", id).with("toolName", name);
                            if let Some(input) = b.get("input") { rec.fields.insert("args".into(), input.clone()); }
                            if let Some(v) = traces.get(id).and_then(|t| serde_json::to_value(t).ok()) { rec.fields.insert("trace".into(), v); }
                            records.push(rec);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    records
}

pub fn claude_models() -> Vec<ModelChoice> {
    [("", "Default model"), ("opus", "Opus"), ("sonnet", "Sonnet"), ("haiku", "Haiku"), ("fable", "Fable")]
        .into_iter()
        .map(|(id, name)| ModelChoice { provider: "claude".into(), id: id.into(), name: name.into(), context_window: None, effort_levels: None })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;

    fn jsonl(lines: &[Value]) -> String {
        lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn base_transcript() -> String {
        let lines = [
            json!({"type": "queue-operation", "operation": "enqueue"}),
            json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": "look at package.json"}]}}),
            json!({"type": "assistant", "message": {"id": "m1", "role": "assistant", "content": [{"type": "thinking", "thinking": "List the directory first."}]}}),
            json!({"type": "assistant", "message": {"id": "m1", "role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}}]}}),
            json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": [{"type": "text", "text": "src\npackage.json"}], "is_error": false}]}}),
            json!({"type": "assistant", "message": {"id": "m1", "role": "assistant", "content": [{"type": "text", "text": "There are two files."}]}}),
            json!({"type": "user", "isMeta": true, "message": {"role": "user", "content": [{"type": "text", "text": "meta"}]}}),
            json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": "[Request interrupted by user]"}]}}),
            json!({"type": "assistant", "message": {"id": "m2", "role": "assistant", "content": [{"type": "text", "text": ""}]}}),
        ];
        jsonl(&lines) + "\n{broken"
    }

    fn role_of(record: &JournalRecord) -> &str {
        record
            .get("message")
            .and_then(|message| message.get("role"))
            .and_then(Value::as_str)
            .unwrap_or("")
    }

    fn content0(record: &JournalRecord) -> Option<&Value> {
        record
            .get("message")
            .and_then(|message| message.get("content"))
            .and_then(Value::as_array)
            .and_then(|items| items.first())
    }

    #[test]
    fn user_text_becomes_a_message() {
        let records = claude_history_records(&base_transcript());
        assert!(records
            .iter()
            .any(|record| record.kind == "message" && role_of(record) == "user"));
    }

    #[test]
    fn thinking_gets_its_own_message_id() {
        let records = claude_history_records(&base_transcript());
        assert!(records
            .iter()
            .any(|record| record.str_field("messageId") == "m1:thinking:0"));
    }

    #[test]
    fn text_gets_its_own_message_id() {
        let records = claude_history_records(&base_transcript());
        assert!(records
            .iter()
            .any(|record| record.str_field("messageId") == "m1:text:0"));
    }

    #[test]
    fn tool_use_becomes_tool_start() {
        let records = claude_history_records(&base_transcript());
        assert!(records.iter().any(|record| {
            record.kind == "tool_start"
                && record.str_field("toolCallId") == "t1"
                && record.str_field("toolName") == "Bash"
        }));
    }

    #[test]
    fn tool_result_becomes_tool_end_with_output() {
        let records = claude_history_records(&base_transcript());
        assert!(records.iter().any(|record| {
            record.kind == "tool_end"
                && record.str_field("toolCallId") == "t1"
                && record.str_field("output") == "src\npackage.json"
        }));
    }

    #[test]
    fn successful_tool_result_is_not_an_error() {
        let records = claude_history_records(&base_transcript());
        assert!(records
            .iter()
            .any(|record| record.kind == "tool_end" && record.bool_field("isError") == Some(false)));
    }

    #[test]
    fn is_meta_entries_are_skipped() {
        let records = claude_history_records(&base_transcript());
        assert!(!serde_json::to_string(&records).unwrap().contains("meta"));
    }

    #[test]
    fn an_interrupted_turn_is_not_a_user_bubble() {
        let records = claude_history_records(&base_transcript());
        assert!(!serde_json::to_string(&records)
            .unwrap()
            .contains("Request interrupted"));
    }

    #[test]
    fn an_empty_assistant_block_produces_no_row() {
        let records = claude_history_records(&base_transcript());
        assert!(!records
            .iter()
            .any(|record| record.str_field("messageId") == "m2:text:0"));
    }

    #[test]
    fn a_truncated_final_line_is_skipped_not_fatal() {
        let records = claude_history_records(&base_transcript());
        assert!(!records.is_empty());
    }

    #[test]
    fn an_empty_transcript_yields_nothing() {
        assert!(claude_history_records("").is_empty());
    }

    #[test]
    fn a_background_task_notification_is_not_drawn_as_a_user_message() {
        let lines = [
            json!({
                "type": "user",
                "origin": {"kind": "task-notification", "producer": "session-task"},
                "message": {"role": "user", "content": "<task-notification>\n<task-id>t1</task-id>\n</task-notification>"}
            }),
            json!({"type": "user", "message": {"role": "user", "content": "the real message"}}),
        ];
        let users: Vec<JournalRecord> = claude_history_records(&jsonl(&lines))
            .into_iter()
            .filter(|record| record.kind == "message" && role_of(record) == "user")
            .collect();
        assert_eq!(users.len(), 1);
        assert!(serde_json::to_string(&users[0])
            .unwrap()
            .contains("the real message"));
    }

    #[test]
    fn an_absorbed_prompt_is_replayed_from_its_queued_command_attachment() {
        let lines = [
            json!({"type": "assistant", "message": {"id": "m1", "role": "assistant", "content": [{"type": "text", "text": "first half"}]}}),
            json!({"type": "attachment", "attachment": {"type": "queued_command", "prompt": [{"type": "text", "text": "absorbed question"}]}}),
            json!({"type": "assistant", "message": {"id": "m1", "role": "assistant", "content": [{"type": "text", "text": "second half"}]}}),
        ];
        let rows = claude_history_records(&jsonl(&lines));
        let shapes: Vec<String> = rows
            .iter()
            .map(|record| {
                let text = content0(record)
                    .and_then(|block| block.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                format!("{}:{}", role_of(record), text)
            })
            .collect();
        assert_eq!(
            shapes,
            vec![
                "assistant:first half",
                "user:absorbed question",
                "assistant:second half"
            ]
        );
    }

    #[test]
    fn a_refused_tool_asks_for_a_wider_permission() {
        assert!(needs_approval(
            "Claude requested permissions to write to a.txt, but you haven't granted it yet."
        ));
        assert!(!needs_approval("src\npackage.json"));
    }

    #[test]
    fn a_transcript_image_survives_into_the_row() {
        let line = json!({
            "type": "user",
            "uuid": "u-image",
            "message": {
                "role": "user",
                "content": [
                    {"type": "text", "text": "look at the picture"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGk="}}
                ]
            }
        });
        let parsed = claude_history_records(&line.to_string());
        let blocks = parsed[0]
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
            .unwrap();
        let images: Vec<&Value> = blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("image"))
            .collect();
        assert_eq!(
            images,
            vec![&json!({"type": "image", "data": "aGk=", "mimeType": "image/png"})]
        );
    }

    #[test]
    fn a_tool_result_image_reaches_its_row() {
        let lines = [
            json!({"type": "assistant", "message": {"id": "m-img", "role": "assistant", "content": [{"type": "tool_use", "id": "t-img", "name": "Read", "input": {"file_path": "shot.png"}}]}}),
            json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t-img", "content": [{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGk="}}]}]}}),
        ];
        let end = claude_history_records(&jsonl(&lines))
            .into_iter()
            .find(|record| record.kind == "tool_end")
            .unwrap();
        assert_eq!(
            end.get("images"),
            Some(&json!([{"type": "image", "data": "aGk=", "mimeType": "image/png"}]))
        );
    }

    #[test]
    fn a_claude_sidechain_becomes_the_parent_subagent_trace() {
        let lines = [
            json!({"type": "assistant", "message": {"id": "m1", "content": [{"type": "tool_use", "id": "task-1", "name": "task", "input": {"prompt": "look"}}]}}),
            json!({"type": "assistant", "isSidechain": true, "parent_tool_use_id": "task-1", "message": {"id": "s1", "content": [{"type": "text", "text": "reading"}, {"type": "tool_use", "id": "child-1", "name": "read", "input": {"path": "a.ts"}}]}}),
            json!({"type": "user", "isSidechain": true, "parent_tool_use_id": "task-1", "message": {"content": [{"type": "tool_result", "tool_use_id": "child-1", "content": [{"type": "text", "text": "file body"}]}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "task-1", "content": [{"type": "text", "text": "done"}]}]}}),
        ];
        let records = claude_history_records(&jsonl(&lines));
        let end = records
            .iter()
            .find(|record| record.kind == "tool_end" && record.str_field("toolCallId") == "task-1")
            .unwrap();
        let trace = end.get("trace").and_then(Value::as_array).unwrap();
        assert_eq!(trace.len(), 2);
        assert_eq!(trace[0].get("text"), Some(&json!("reading")));
        assert_eq!(trace[1].get("name"), Some(&json!("read")));
        assert_eq!(trace[1].get("output"), Some(&json!("file body")));
    }


    #[test]
    fn a_resumed_claude_face_counts_from_the_newest_transcript_message() {
        let counted = |usage: Value, model: &str| {
            json!({
                "type": "assistant",
                "requestedModel": model,
                "message": {"role": "assistant", "model": "gemini-4-neon", "usage": usage}
            })
            .to_string()
        };
        let newest = json!({
            "input_tokens": 6601,
            "cache_creation_input_tokens": 200,
            "cache_read_input_tokens": 194_022,
            "output_tokens": 2193
        });
        let transcript = [
            json!({"type": "user", "message": {"role": "user", "content": "hi"}}).to_string(),
            counted(json!({"input_tokens": 100, "cache_read_input_tokens": 900, "output_tokens": 5}), "gemini-4-neon[1m]"),
            counted(newest, "gemini-4-neon[1m]"),
            json!({"type": "assistant", "isSidechain": true, "message": {"usage": {"input_tokens": 999_999, "output_tokens": 9}}}).to_string(),
        ]
        .join("\n");
        let usage = claude_transcript_usage(&transcript).unwrap();
        let context = 6601.0 + 200.0 + 194_022.0;
        assert_eq!(usage.context, context);
        assert_eq!(usage.window, 1_000_000.0);
        assert_eq!(usage.input, 6601.0);
        assert_eq!(usage.output, 2193.0);
        assert_eq!(usage.estimated, Some(true));
        assert!((usage.cache_hit_rate.unwrap() - (194_022.0 / context) * 100.0).abs() < 1e-9);
    }

    #[test]
    fn a_transcript_without_a_counted_message_still_estimates_from_text() {
        assert_eq!(claude_transcript_usage(""), None);
        assert_eq!(
            claude_transcript_usage(
                &json!({"type": "user", "message": {"role": "user"}}).to_string()
            ),
            None
        );
        assert_eq!(
            claude_transcript_usage(
                &json!({"type": "assistant", "message": {"usage": null}}).to_string()
            ),
            None
        );
    }

    #[test]
    fn the_window_comes_from_the_alias_so_1m_is_not_counted_against_200k() {
        let plain = json!({
            "type": "assistant",
            "requestedModel": "gemini-4-neon",
            "message": {"role": "assistant", "model": "gemini-4-neon", "usage": {"input_tokens": 150_000, "output_tokens": 1}}
        })
        .to_string();
        assert_eq!(claude_transcript_usage(&plain).unwrap().window, 200_000.0);
    }

    #[test]
    fn claude_1m_models_resolve_to_one_million_window_in_transcript_usage() {
        for model in [
            "deepseek-flash[1m]",
            "claude-sonnet-4-5[1m]",
            "claude-sonnet-4-5[1M]",
        ] {
            let from_message_model = json!({
                "type": "assistant",
                "requestedModel": "",
                "message": {
                    "role": "assistant",
                    "model": model,
                    "usage": {"input_tokens": 58_300, "output_tokens": 500}
                }
            })
            .to_string();
            let usage = claude_transcript_usage(&from_message_model).unwrap();
            assert_eq!(usage.window, 1_000_000.0, "model={model}");
            assert_eq!(usage.percent, 6.0, "model={model}");
        }

        let explicit_wins = json!({
            "type": "assistant",
            "requestedModel": "deepseek-flash[1m]",
            "message": {
                "role": "assistant",
                "model": "deepseek-flash",
                "usage": {"input_tokens": 50_000, "output_tokens": 10, "contextWindow": 500_000}
            }
        })
        .to_string();
        let explicit = claude_transcript_usage_with_window(&explicit_wins, Some(1_000_000)).unwrap();
        assert_eq!(explicit.window, 500_000.0);
        assert_eq!(explicit.estimated, None);

        let catalog_wins = json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "model": "gemini-4-neon",
                "usage": {"input_tokens": 50_000, "output_tokens": 10}
            }
        })
        .to_string();
        let catalog = claude_transcript_usage_with_window(&catalog_wins, Some(1_000_000)).unwrap();
        assert_eq!(catalog.window, 1_000_000.0);
    }

    #[test]
    fn a_restored_reply_carries_the_alias_the_cli_was_asked_for() {
        let lines = [
            json!({"type": "user", "message": {"role": "user", "content": "hi"}}),
            json!({
                "type": "assistant",
                "requestedModel": "deepseek-flash[1m]",
                "message": {"id": "m1", "role": "assistant", "model": "deepseek-flash", "content": [{"type": "text", "text": "hello"}]}
            }),
            json!({
                "type": "assistant",
                "message": {"id": "m2", "role": "assistant", "model": "gemini-4-neon", "content": [{"type": "text", "text": "again"}]}
            }),
        ];
        let replies: Vec<JournalRecord> = claude_history_records(&jsonl(&lines))
            .into_iter()
            .filter(|record| record.kind == "message" && role_of(record) == "assistant")
            .collect();
        assert_eq!(
            replies[0].get("model"),
            Some(&json!({"provider": "claude", "id": "deepseek-flash[1m]"}))
        );
        assert_eq!(
            replies[1].get("model"),
            Some(&json!({"provider": "claude", "id": "gemini-4-neon"}))
        );
    }

    #[test]
    fn claude_models_lists_the_default_and_aliases() {
        let models = claude_models();
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids, vec!["", "opus", "sonnet", "haiku", "fable"]);
        assert_eq!(models[0].name, "Default model");
        assert!(models.iter().all(|model| model.provider == "claude"));
    }

    #[test]
    fn claude_cache_hit_uses_prompt_cache_share() {
        let usage = claude_usage(
            &json!({"input_tokens": 100, "output_tokens": 20, "cache_read_input_tokens": 300, "cache_creation_input_tokens": 100}),
            None,
            Some(1000),
            None,
        )
        .unwrap();
        assert_eq!(usage.cache_hit_rate, Some(60.0));
        let all_cached = claude_usage(
            &json!({"input_tokens": 0, "output_tokens": 5, "cache_read_input_tokens": 500}),
            None,
            Some(1000),
            None,
        )
        .unwrap();
        assert_eq!(all_cached.cache_hit_rate, Some(100.0));
        let no_prompt = claude_usage(
            &json!({"input_tokens": 0, "output_tokens": 5, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}),
            None,
            Some(1000),
            None,
        )
        .unwrap();
        assert_eq!(no_prompt.cache_hit_rate, None);
        let missing = claude_usage(&json!({"output_tokens": 5}), None, Some(1000), None).unwrap();
        assert_eq!(missing.cache_hit_rate, None);
    }
}
