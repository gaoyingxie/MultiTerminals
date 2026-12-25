//! Pure helpers from `chat-rpc.ts`: rate clocks, thinking labels, resource grouping, fork alignment, and subagent status.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::context::cache_hit_rate;
use crate::model::types::{ChatBackgroundTask, ChatCommand, ChatUsage};
use crate::model::util::{compile_regex, WS_CLASS};

pub fn message_tps(message: &Value) -> Option<f64> {
    let raw = message.as_object()?;
    if raw.get("role").and_then(Value::as_str) != Some("assistant") { return None; }
    let output = raw.get("usage")?.as_object()?.get("output").and_then(Value::as_f64).filter(|v| v.is_finite() && *v > 0.0)?;
    let duration = raw.get("durationMs").and_then(Value::as_f64).filter(|v| v.is_finite() && *v >= 250.0)?;
    Some(output / (duration / 1000.0))
}

static CUSTOM_CHOICE_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    compile_regex(&format!(r"(?i)^(?:[✎✏✐🖉🖊]{WS_CLASS}*)?type something[.!…]?$"))
});

pub fn is_custom_choice(label: &str) -> bool {
    CUSTOM_CHOICE_RE.as_ref().is_some_and(|re| re.is_match(label.trim()))
}

pub fn thinking_label(level: &str) -> String {
    match level {
        "off" => "Off", "none" => "None", "minimal" => "Minimal", "low" => "Low",
        "medium" => "Medium", "high" => "High", "xhigh" => "Extra high", "max" => "Max",
        other => other,
    }.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceGroup { pub title: String, pub names: Vec<String> }

const RESOURCE_GROUPS: &[(&str, &str)] = &[
    ("Skill", "skill"), ("Prompt", "prompt"), ("Extension command", "extension"), ("Command", "command"),
];

pub fn resource_groups(commands: &[ChatCommand]) -> Vec<ResourceGroup> {
    let mut buckets: Vec<Vec<String>> = vec![Vec::new(); RESOURCE_GROUPS.len()];
    for cmd in commands {
        let name = cmd.name.trim();
        let Some(at) = (!name.is_empty()).then(|| RESOURCE_GROUPS.iter().position(|(_, s)| *s == cmd.source)).flatten() else { continue; };
        let plain = name.strip_prefix(&format!("{}:", cmd.source)).map(str::trim).unwrap_or(name);
        if !plain.is_empty() && !buckets[at].iter().any(|e| e == plain) { buckets[at].push(plain.into()); }
    }
    RESOURCE_GROUPS.iter().zip(buckets)
        .filter(|(_, names)| !names.is_empty())
        .map(|((title, _), names)| ResourceGroup { title: (*title).into(), names })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkMessage {
    #[serde(rename = "entryId")] pub entry_id: String,
    pub text: String,
}

pub fn align_fork_points<S: AsRef<str>>(messages: &[ForkMessage], texts: &[Option<S>]) -> Vec<Option<ForkMessage>> {
    let (mut aligned, mut cursor) = (Vec::with_capacity(texts.len()), 0usize);
    for text in texts {
        let mut found = None;
        if let Some(t) = text.as_ref().map(AsRef::as_ref).filter(|s| !s.is_empty()) {
            if let Some((i, msg)) = messages.iter().enumerate().skip(cursor).find(|(_, m)| m.text == t) {
                found = Some(msg.clone());
                cursor = i + 1;
            }
        }
        aligned.push(found);
    }
    aligned
}

fn non_neg(v: Option<&Value>) -> f64 {
    v.and_then(Value::as_f64).filter(|n| n.is_finite() && *n >= 0.0).unwrap_or(0.0)
}

pub fn usage_from(data: &Value) -> Option<ChatUsage> {
    let data = data.as_object()?;
    let (tokens, ctx) = (data.get("tokens").and_then(Value::as_object), data.get("contextUsage").and_then(Value::as_object));
    let (input, output) = (non_neg(tokens.and_then(|t| t.get("input"))), non_neg(tokens.and_then(|t| t.get("output"))));
    let (cache_read, cache_write) = (non_neg(tokens.and_then(|t| t.get("cacheRead"))), non_neg(tokens.and_then(|t| t.get("cacheWrite"))));
    let ctx_tokens = non_neg(ctx.and_then(|c| c.get("tokens")));
    let used = if ctx_tokens != 0.0 { ctx_tokens } else { input + cache_read + cache_write };
    if used <= 0.0 && output <= 0.0 { return None; }
    let window = match non_neg(ctx.and_then(|c| c.get("contextWindow"))) { 0.0 => 200_000.0, w => w };
    let percent = match non_neg(ctx.and_then(|c| c.get("percent"))) {
        0.0 => ((used / window.max(1.0)) * 100.0).round().min(100.0),
        p => p,
    };
    Some(ChatUsage { context: used, window, percent, input, output, cache_read, cache_write, tps: None, cache_hit_rate: cache_hit_rate(input, cache_read, cache_write), estimated: None })
}

pub fn count(value: &Value) -> usize { value.as_array().map_or(0, Vec::len) }

pub fn texts(value: &Value) -> Vec<String> {
    value.as_array().map(|l| l.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

pub fn background_subagents(value: &Value, now: f64) -> Vec<ChatBackgroundTask> {
    let Some(text) = value.as_str().filter(|s| !s.trim().is_empty()) else { return Vec::new(); };
    let Ok(payload) = serde_json::from_str::<Value>(text) else { return Vec::new(); };
    let Some(entries) = payload.get("subagents").and_then(Value::as_array) else { return Vec::new(); };
    entries.iter().filter_map(|e| {
        let o = e.as_object()?;
        let id = o.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())?;
        let desc = o.get("description").and_then(Value::as_str).map(str::trim).unwrap_or("");
        let kind = o.get("type").and_then(Value::as_str).map(str::trim).unwrap_or("");
        Some(ChatBackgroundTask {
            id: id.into(),
            description: if desc.is_empty() { "Subagent" } else { desc }.into(),
            kind: if kind.is_empty() { "agent" } else { kind }.into(),
            model: None,
            started_at: o.get("startedAt").and_then(Value::as_f64).filter(|v| v.is_finite()).unwrap_or(now),
        })
    }).collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn command(name: &str, source: &str) -> ChatCommand {
        ChatCommand {
            name: name.to_string(),
            description: String::new(),
            source: source.to_string(),
            argument_hint: None,
        }
    }

    #[test]
    fn pi_custom_row_is_recognised_with_and_without_the_pencil() {
        assert!(is_custom_choice("✎ Type something."));
        assert!(is_custom_choice("Type something"));
        assert!(is_custom_choice("type something…"));
    }

    #[test]
    fn a_real_option_is_not_mistaken_for_custom() {
        assert!(!is_custom_choice(
            "keep the newest screenshot, fold the old ones into one line"
        ));
        assert!(!is_custom_choice("type something done"));
    }

    #[test]
    fn thinking_labels_map_known_levels_and_keep_unknown_ones() {
        assert_eq!(thinking_label("off"), "Off");
        assert_eq!(thinking_label("none"), "None");
        assert_eq!(thinking_label("minimal"), "Minimal");
        assert_eq!(thinking_label("xhigh"), "Extra high");
        assert_eq!(thinking_label("max"), "Max");
        assert_eq!(thinking_label("turbo"), "turbo");
    }

    #[test]
    fn skills_prompts_and_extension_commands_keep_their_own_rows() {
        let groups = resource_groups(&[
            command("skill:agent-browser", "skill"),
            command("skill:code-review", "skill"),
            command("fix-tests", "prompt"),
            command("goal", "extension"),
            command("compact", "builtin"),
            command("skill:agent-browser", "skill"),
            command("skill:", "skill"),
            command("", "skill"),
        ]);
        let shown: Vec<String> = groups
            .iter()
            .map(|group| format!("{}={}", group.title, group.names.join(",")))
            .collect();
        assert_eq!(
            shown.join("|"),
            "Skill=agent-browser,code-review|Prompt=fix-tests|Extension command=goal"
        );
    }

    #[test]
    fn a_shared_name_stays_in_each_group_it_belongs_to() {
        let groups = resource_groups(&[
            command("skill:acp", "skill"),
            command("acp", "extension"),
        ]);
        assert_eq!(
            groups,
            vec![
                ResourceGroup {
                    title: "Skill".into(),
                    names: vec!["acp".into()]
                },
                ResourceGroup {
                    title: "Extension command".into(),
                    names: vec!["acp".into()]
                }
            ]
        );
    }

    #[test]
    fn claude_commands_are_one_row_and_builtins_are_none() {
        let groups = resource_groups(&[
            command("commit", "skill"),
            command("review", "command"),
            command("model", "builtin"),
        ]);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[1].title, "Command");
        assert_eq!(groups[1].names.join(""), "review");
    }

    #[test]
    fn an_empty_catalog_has_no_groups() {
        assert!(resource_groups(&[]).is_empty());
        assert!(resource_groups(&[command("model", "builtin")]).is_empty());
    }

    #[test]
    fn a_message_duration_gives_the_rate() {
        let message = json!({
            "role": "assistant",
            "usage": {"output": 300},
            "durationMs": 1000
        });
        assert_eq!(message_tps(&message), Some(300.0));
    }

    #[test]
    fn a_record_without_duration_has_no_rate() {
        let message = json!({"role": "assistant", "usage": {"output": 300}});
        assert_eq!(message_tps(&message), None);
    }

    #[test]
    fn zero_output_has_no_rate() {
        let message = json!({
            "role": "assistant",
            "usage": {"output": 0},
            "durationMs": 1000
        });
        assert_eq!(message_tps(&message), None);
    }

    #[test]
    fn a_record_too_short_to_read_as_a_rate_says_so() {
        let message = json!({
            "role": "assistant",
            "usage": {"output": 10},
            "durationMs": 200
        });
        assert_eq!(message_tps(&message), None);
    }

    #[test]
    fn a_user_message_has_no_rate() {
        let message = json!({
            "role": "user",
            "usage": {"output": 10},
            "durationMs": 1000
        });
        assert_eq!(message_tps(&message), None);
    }


    #[test]
    fn a_repeated_prompt_maps_to_the_copy_that_was_clicked() {
        let points = vec![
            ForkMessage {
                entry_id: "a".into(),
                text: "first".into(),
            },
            ForkMessage {
                entry_id: "b".into(),
                text: "second".into(),
            },
            ForkMessage {
                entry_id: "c".into(),
                text: "second".into(),
            },
        ];
        let plain = align_fork_points(
            &points,
            &[Some("first"), Some("second"), Some("second")],
        );
        let ids: Vec<&str> = plain
            .iter()
            .map(|item| item.as_ref().map(|m| m.entry_id.as_str()).unwrap_or(""))
            .collect();
        assert_eq!(ids.join(","), "a,b,c");
    }

    #[test]
    fn an_image_only_row_maps_to_nothing_instead_of_stealing_the_next_prompt() {
        let points = vec![
            ForkMessage {
                entry_id: "a".into(),
                text: "first".into(),
            },
            ForkMessage {
                entry_id: "b".into(),
                text: "second".into(),
            },
            ForkMessage {
                entry_id: "c".into(),
                text: "second".into(),
            },
        ];
        let image_only = align_fork_points(&points, &[Some("first"), Some(""), Some("second")]);
        assert!(image_only[1].is_none());
        assert_eq!(image_only[2].as_ref().unwrap().entry_id, "b");
    }

    #[test]
    fn an_expanded_prompt_still_lines_up_with_the_message_it_became() {
        let points = vec![
            ForkMessage {
                entry_id: "a".into(),
                text: "first".into(),
            },
            ForkMessage {
                entry_id: "b".into(),
                text: "second".into(),
            },
            ForkMessage {
                entry_id: "c".into(),
                text: "second".into(),
            },
        ];
        let expanded = align_fork_points(&points, &[Some("first"), Some("/skill:review"), Some("second")]);
        assert!(expanded[1].is_none());
        assert_eq!(expanded[2].as_ref().unwrap().entry_id, "b");
    }

    #[test]
    fn an_abandoned_branch_does_not_shift_later_prompts() {
        let messages = vec![
            ForkMessage {
                entry_id: "old".into(),
                text: "dropped ask".into(),
            },
            ForkMessage {
                entry_id: "a".into(),
                text: "first".into(),
            },
            ForkMessage {
                entry_id: "b".into(),
                text: "second".into(),
            },
        ];
        let aligned = align_fork_points(&messages, &[Some("first"), Some("second")]);
        assert_eq!(aligned[0].as_ref().unwrap().entry_id, "a");
        assert_eq!(aligned[1].as_ref().unwrap().entry_id, "b");
    }

    #[test]
    fn a_prompt_with_no_message_maps_to_nothing() {
        let points = vec![
            ForkMessage {
                entry_id: "a".into(),
                text: "first".into(),
            },
            ForkMessage {
                entry_id: "b".into(),
                text: "second".into(),
            },
            ForkMessage {
                entry_id: "c".into(),
                text: "second".into(),
            },
        ];
        let never_took = align_fork_points(&points, &[Some("first"), Some("not sent"), Some("second")]);
        assert!(never_took[1].is_none());
        assert_eq!(never_took[2].as_ref().unwrap().entry_id, "b");
    }


    #[test]
    fn session_stats_reading_uses_context_tokens_and_default_window() {
        let stats = json!({
            "tokens": {"input": 1000, "output": 42, "cacheRead": 3000, "cacheWrite": 0},
            "contextUsage": {"tokens": 2000, "contextWindow": 200000, "percent": 1},
            "cost": 12.5
        });
        let usage = usage_from(&stats).unwrap();
        assert_eq!(usage.context, 2000.0);
        assert_eq!(usage.window, 200000.0);
        assert_eq!(usage.percent, 1.0);
        assert_eq!(usage.input, 1000.0);
        assert_eq!(usage.output, 42.0);
        assert_eq!(usage.cache_read, 3000.0);
        assert_eq!(usage.cache_hit_rate, Some(75.0));
    }

    #[test]
    fn a_zero_stats_reading_is_not_reported() {
        let stats = json!({
            "tokens": {"input": 0, "output": 0},
            "contextUsage": {"tokens": 0, "contextWindow": 200000}
        });
        assert!(usage_from(&stats).is_none());
    }

    #[test]
    fn count_texts_queued_texts_and_user_text_follow_the_wire_shapes() {
        assert_eq!(count(&json!([1, 2, 3])), 3);
        assert_eq!(count(&json!("x")), 0);
        assert_eq!(texts(&json!(["a", 1, null, "b"])), vec!["a", "b"]);
        assert_eq!(texts(&json!({})), Vec::<String>::new());
    }

    #[test]
    fn malformed_subagent_roster_is_empty_and_valid_entries_get_defaults() {
        assert!(background_subagents(&json!("not json"), 1.0).is_empty());
        assert!(background_subagents(&json!(null), 1.0).is_empty());
        let roster = json!(r#"{"subagents":[{"id":"s1","description":"  build  ","type":"local_bash","startedAt":123},{"id":"s2"},{"id":""}]}"#);
        let tasks = background_subagents(&roster, 999.0);
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].description, "build");
        assert_eq!(tasks[0].kind, "local_bash");
        assert_eq!(tasks[0].started_at, 123.0);
        assert_eq!(tasks[1].description, "Subagent");
        assert_eq!(tasks[1].kind, "agent");
        assert_eq!(tasks[1].started_at, 999.0);
    }

    #[test]
    fn session_stats_cache_hit_is_none_without_prompt_input_and_clamps() {
        let none = usage_from(&json!({
            "tokens": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "contextUsage": {"tokens": 100, "contextWindow": 200000}
        }))
        .unwrap();
        assert_eq!(none.cache_hit_rate, None);
        let all_cached = usage_from(&json!({
            "tokens": {"input": 0, "output": 0, "cacheRead": 50, "cacheWrite": 0},
            "contextUsage": {"tokens": 50, "contextWindow": 200000}
        }))
        .unwrap();
        assert_eq!(all_cached.cache_hit_rate, Some(100.0));
    }
}
