//! Pure helpers for subagent cards, the background roster, and the Subagent Sheet.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::model::types::{SubagentRun, SubagentStatus, SubagentStep};
use crate::model::util::compile_regex;

const SUBAGENT_TOOLS: &[&str] = &["task", "agent", "subagent", "dispatch_agent", "delegate", "task_agent"];
const ARG_LIMIT: usize = 160;
const STEP_OUTPUT_LIMIT: usize = 2_000;
const STEP_TEXT_LIMIT: usize = 4_000;

pub fn is_subagent_tool(name: &str) -> bool {
    SUBAGENT_TOOLS.contains(&name.trim().to_ascii_lowercase().as_str())
}

fn first_field(args: Option<&Value>, keys: &[&str]) -> String {
    let Some(obj) = args.and_then(Value::as_object) else { return String::new(); };
    keys.iter().find_map(|k| obj.get(*k)?.as_str().map(str::trim).filter(|s| !s.is_empty())).unwrap_or("").into()
}

pub fn subagent_spec(args: Option<&Value>) -> (String, String) {
    let label = first_field(args, &["subagent_type", "agent", "type", "kind"]);
    let prompt = first_field(args, &["description", "prompt", "instructions", "task"]);
    (
        if label.is_empty() { "general".into() } else { label },
        if prompt.is_empty() { "(no prompt provided)".into() } else { prompt },
    )
}

pub fn subagent_run_from_args(name: &str, args: Option<&Value>) -> Option<SubagentRun> {
    if !is_subagent_tool(name) { return None; }
    let (label, prompt) = subagent_spec(args);
    let mut run = SubagentRun::new(label, prompt, SubagentStatus::Running);
    run.steps = trace_steps(args.and_then(|a| a.get("trace")));
    Some(run)
}

fn regex_number(text: &str, slot: &'static OnceLock<Option<Regex>>, pat: &str) -> Option<u64> {
    let re = slot.get_or_init(|| compile_regex(pat)).as_ref()?;
    re.captures(text)?.get(1)?.as_str().replace(',', "").parse().ok()
}

pub fn subagent_tokens(output: &str) -> Option<u64> {
    if output.is_empty() { return None; }
    static TOTAL: OnceLock<Option<Regex>> = OnceLock::new();
    static USED: OnceLock<Option<Regex>> = OnceLock::new();
    static INPUT: OnceLock<Option<Regex>> = OnceLock::new();
    static OUTPUT: OnceLock<Option<Regex>> = OnceLock::new();
    if let Some(t) = regex_number(output, &TOTAL, r#"(?i)"?total_tokens"?\s*:\s*([\d,]+)"#) { return Some(t); }
    if let Some(u) = regex_number(output, &USED, r#"(?i)(?:tokens?\s+used|token\s+usage|used\s+tokens)\s*[:=]?\s*([\d,]+)"#) { return Some(u); }
    match (
        regex_number(output, &INPUT, r#"(?i)"?input_tokens"?\s*:\s*([\d,]+)"#),
        regex_number(output, &OUTPUT, r#"(?i)"?output_tokens"?\s*:\s*([\d,]+)"#),
    ) {
        (None, None) => None,
        (i, o) => Some(i.unwrap_or(0) + o.unwrap_or(0)),
    }
}

pub fn tool_label(name: &str) -> String {
    let clean = name.trim();
    if clean.is_empty() { return "Tool".into(); }
    clean.split(|c: char| c == '_' || c == '-' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut ch = p.chars();
            ch.next().map_or_else(String::new, |f| f.to_uppercase().collect::<String>() + ch.as_str())
        })
        .collect::<Vec<_>>().join(" ")
}

fn clip_chars(text: &str, limit: usize) -> String {
    if text.chars().count() > limit {
        format!("{}\n… (truncated)", text.chars().take(limit).collect::<String>())
    } else {
        text.into()
    }
}

pub fn trace_steps(value: Option<&Value>) -> Vec<SubagentStep> {
    let Some(array) = value.and_then(Value::as_array) else { return Vec::new(); };
    array.iter().enumerate().filter_map(|(index, entry)| {
        let obj = entry.as_object()?;
        let kind = obj.get("kind").and_then(Value::as_str).unwrap_or("text").to_string();
        let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
        if kind == "tool" {
            let name = obj.get("name").and_then(Value::as_str).unwrap_or("tool");
            return Some(SubagentStep {
                key: if id.is_empty() { format!("tool#{index}") } else { format!("tool:{id}") },
                kind,
                title: tool_label(name),
                detail: obj.get("args").map(|a| clip_chars(&a.to_string(), ARG_LIMIT)).unwrap_or_default(),
                output: clip_chars(obj.get("output").and_then(Value::as_str).unwrap_or(""), STEP_OUTPUT_LIMIT),
                is_error: obj.get("isError").and_then(Value::as_bool) == Some(true),
            });
        }
        let text = obj.get("text").and_then(Value::as_str).unwrap_or("");
        Some(SubagentStep {
            key: format!("{kind}#{index}"),
            title: if kind == "thinking" { "Thinking" } else { "Message" }.into(),
            kind,
            detail: clip_chars(text, STEP_TEXT_LIMIT),
            output: String::new(),
            is_error: false,
        })
    }).collect()
}

pub fn finish_subagent(run: &mut SubagentRun, output: &str, is_error: bool) {
    run.status = if is_error { SubagentStatus::Failed } else { SubagentStatus::Done };
    run.tokens = subagent_tokens(output);
    run.set_reply(output, is_error);
}

pub fn stop_subagent_command(id: &str) -> Option<String> {
    let clean = id.trim();
    (!clean.is_empty()).then(|| format!("/mt-stop-subagent {clean}"))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn classifies_subagent_tool_names() {
        for name in [
            "Task",
            "agent",
            "subagent",
            "dispatch_agent",
            "delegate",
            "task_agent",
            " Task ",
        ] {
            assert!(is_subagent_tool(name), "{name}");
        }
        assert!(!is_subagent_tool("bash"));
        assert!(!is_subagent_tool("read"));
    }

    #[test]
    fn extracts_label_and_prompt_from_args() {
        assert_eq!(subagent_spec(None), ("general".into(), "(no prompt provided)".into()));
        let args = json!({
            "subagent_type": "Explore",
            "description": "Find the renderer files",
            "prompt": "ignored when description exists"
        });
        assert_eq!(subagent_spec(Some(&args)), ("Explore".into(), "Find the renderer files".into()));
        let args = json!({"agent": "Plan", "task": "Plan the migration"});
        assert_eq!(subagent_spec(Some(&args)), ("Plan".into(), "Plan the migration".into()));
    }

    #[test]
    fn reads_provider_reported_tokens_only() {
        assert_eq!(subagent_tokens(""), None);
        assert_eq!(subagent_tokens("no counts here"), None);
        assert_eq!(subagent_tokens(r#"{"total_tokens": 1,234}"#), Some(1234));
        assert_eq!(subagent_tokens("tokens used: 4321"), Some(4321));
        assert_eq!(
            subagent_tokens(r#"{"usage":{"input_tokens":100,"output_tokens":23}}"#),
            Some(123)
        );
        assert_eq!(subagent_tokens(r#"{"input_tokens": 70}"#), Some(70));
    }

    #[test]
    fn trace_entries_become_steps() {
        let trace = json!([
            {"kind": "tool", "id": "t1", "name": "read_file", "args": {"path": "a.rs"}, "output": "ok", "isError": true},
            {"kind": "text", "text": "hello"},
            {"kind": "thinking", "text": "hmm"}
        ]);
        let steps = trace_steps(Some(&trace));
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].key, "tool:t1");
        assert_eq!(steps[0].title, "Read File");
        assert_eq!(steps[0].detail, r#"{"path":"a.rs"}"#);
        assert_eq!(steps[0].output, "ok");
        assert!(steps[0].is_error);
        assert_eq!(steps[1].title, "Message");
        assert_eq!(steps[1].detail, "hello");
        assert_eq!(steps[2].title, "Thinking");
    }

    #[test]
    fn finish_sets_status_tokens_and_clips_reply() {
        let mut run = SubagentRun::new("Explore", "look", SubagentStatus::Running);
        finish_subagent(&mut run, r#"{"total_tokens": 99} done"#, false);
        assert_eq!(run.status, SubagentStatus::Done);
        assert_eq!(run.tokens, Some(99));
        assert!(run.reply.contains("done"));
        assert!(!run.reply_truncated);

        let long = "字".repeat(SubagentRun::REPLY_LIMIT + 10);
        run.set_reply(&long, true);
        assert!(run.reply_truncated);
        assert!(run.reply.chars().count() <= SubagentRun::REPLY_LIMIT);
        assert!(run.reply_is_error);
    }

    #[test]
    fn stop_command_trims_and_rejects_empty() {
        assert_eq!(stop_subagent_command("  abc "), Some("/mt-stop-subagent abc".into()));
        assert_eq!(stop_subagent_command("   "), None);
    }
}
