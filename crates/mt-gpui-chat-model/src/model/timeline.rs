//! Structured chat timeline helpers: per-tool state, run folding, summaries, and diff/JSON views.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::types::{ChatImage, ChatTraceEntry};
pub use crate::subagent::tool_label;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ChatToolState {
    pub id: String,
    pub name: String,
    pub args: Option<Value>,
    pub output: String,
    pub diff: String,
    pub details: Option<Value>,
    pub is_error: bool,
    pub running: bool,
    pub ended_at: Option<i64>,
    pub trace: Vec<ChatTraceEntry>,
    pub images: Vec<ChatImage>,
}

impl ChatToolState {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self { id: id.into(), name: name.into(), running: true, ..Self::default() }
    }
    pub fn label(&self) -> String { tool_label(&self.name) }
    pub fn argument_summary(&self) -> String { tool_target(self.args.as_ref()) }
    pub fn summary(&self) -> String { tool_summary(self) }
    pub fn copy_text(&self) -> String { if self.output.is_empty() { self.diff.clone() } else { self.output.clone() } }
    pub fn status_label(&self) -> &'static str {
        if self.running { "Running" } else if self.is_error { "Failed" } else { "" }
    }
}

pub const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;
pub const LIVE_TARGET_LIMIT: usize = 64;
pub const OUTPUT_PREVIEW_LIMIT: usize = 6_000;
pub const TOOL_RUN_MIN: usize = 2;
const SUMMARY_LIMIT: usize = 88;

pub fn cap_tool_output(output: &str) -> String {
    if output.len() <= MAX_TOOL_OUTPUT_BYTES { return output.into(); }
    let end = output.floor_char_boundary(MAX_TOOL_OUTPUT_BYTES);
    format!("{}\n… [truncated, {} bytes omitted]", &output[..end], output.len() - end)
}

fn first_str_key(args: Option<&Value>, keys: &[&str], first_line: bool) -> String {
    let Some(obj) = args.and_then(Value::as_object) else { return String::new(); };
    for k in keys {
        if let Some(v) = obj.get(*k).and_then(Value::as_str) {
            let s = if first_line { v.trim().split('\n').next().unwrap_or("").trim() } else { v };
            if !s.trim().is_empty() { return s.into(); }
        }
    }
    String::new()
}

pub fn tool_target(args: Option<&Value>) -> String {
    first_str_key(args, &["command", "path", "pattern", "query", "url", "file"], true)
}

pub fn tool_path(args: Option<&Value>) -> String {
    first_str_key(args, &["path", "file_path", "file", "filename"], false)
}

pub fn tool_call_text(tool: &ChatToolState) -> String {
    let args = tool.args.as_ref();
    let command = first_str_key(args, &["command"], false);
    if !command.is_empty() { return command; }
    let target = tool_target(args); if target.is_empty() { tool_path(args) } else { target }
}

pub fn tool_preview(tool: &ChatToolState) -> String {
    tool_call_text(tool).lines().next().unwrap_or("").split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

pub fn output_preview(output: &str) -> String {
    if output.chars().count() > OUTPUT_PREVIEW_LIMIT {
        format!("{}\n… (output truncated)", output.chars().take(OUTPUT_PREVIEW_LIMIT).collect::<String>())
    } else {
        output.into()
    }
}

fn clip_line(text: &str) -> String {
    let line = text.trim().split('\n').next().unwrap_or("").trim();
    if line.chars().count() > SUMMARY_LIMIT {
        format!("{}…", line.chars().take(SUMMARY_LIMIT).collect::<String>())
    } else {
        line.into()
    }
}

pub fn tool_summary(tool: &ChatToolState) -> String {
    let (raw, diff_trim) = (tool.output.trim(), tool.diff.trim());
    if raw.is_empty() && diff_trim.is_empty() {
        return if tool.running { "Running" } else if tool.is_error { "Failed" } else { "" }.into();
    }
    let diff = if diff_trim.is_empty() { raw } else { diff_trim };
    if diff.lines().any(|l| l.starts_with("@@ ") || is_numbered_display_diff(l)) {
        let dl: Vec<&str> = diff.split('\n').collect();
        let files = dl.iter().filter(|l| l.starts_with("diff --git ")).count().max(1);
        let adds = dl.iter().filter(|l| l.starts_with('+') && !l.starts_with("+++")).count();
        let dels = dl.iter().filter(|l| l.starts_with('-') && !l.starts_with("---")).count();
        return format!("{files} {} +{adds} −{dels}", if files == 1 { "file" } else { "files" });
    }
    let lines: Vec<&str> = raw.split('\n').filter(|l| !l.trim().is_empty()).collect();
    match tool.name.to_lowercase().as_str() {
        "read" | "read_file" => format!("{} lines", lines.len()),
        "write" | "edit" | "apply_patch" => match tool_path(tool.args.as_ref()) { p if !p.is_empty() => p, _ => clip_line(raw) },
        "grep" | "search" | "glob" | "find" => format!("{} lines of output", lines.len()),
        "bash" | "shell" | "exec" | "terminal" => clip_line(lines.last().copied().unwrap_or("")),
        _ => clip_line(lines.first().copied().unwrap_or("")),
    }
}

pub fn folds_tool_run(count: usize) -> bool { count >= TOOL_RUN_MIN }

pub fn draws_task_card(name: &str) -> bool {
    matches!(name.trim().to_ascii_lowercase().as_str(), "create_goal" | "update_goal" | "set_goal_tasks" | "update_goal_task")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ToolRunCounts { pub calls: usize, pub failed: usize, pub running: usize }

fn bucket_idx(name: &str) -> usize {
    match name.to_lowercase().as_str() {
        "grep" | "find" | "glob" | "search" => 0,
        "read" => 1,
        "ls" | "list" => 2,
        "edit" | "write" | "patch" | "apply_patch" => 3,
        "bash" | "shell" | "exec" | "terminal" => 4,
        "web_search" | "web-search" | "fetch" | "webfetch" => 5,
        "todo" | "plan" => 6,
        _ => 7,
    }
}

const BUCKET_WORDS: [(&str, &str, &str); 8] = [
    ("searched", "time", "times"),
    ("read", "file", "files"),
    ("listed", "directory", "directories"),
    ("edited", "file", "files"),
    ("ran", "command", "commands"),
    ("searched the web", "time", "times"),
    ("updated the plan", "time", "times"),
    ("called", "tool", "tools"),
];

const LIVE_VERBS: [&str; 8] = ["Searching", "Reading", "Listing", "Editing", "Running", "Searching the web", "Planning", "Calling"];
const GROUP_MAP: [usize; 8] = [0, 0, 0, 1, 2, 3, 4, 5];
const GROUP_LABELS: [&str; 6] = ["Exploring", "Editing", "Running commands", "Searching the web", "Planning", "Using tools"];

pub fn tool_run_counts(tools: &[&ChatToolState]) -> ToolRunCounts {
    let mut c = ToolRunCounts { calls: tools.len(), failed: 0, running: 0 };
    for t in tools {
        if t.is_error { c.failed += 1; }
        if t.running { c.running += 1; }
    }
    c
}

pub fn tool_run_summary(tools: &[&ChatToolState]) -> String {
    let mut counts = [0usize; 8];
    for t in tools { counts[bucket_idx(&t.name)] += 1; }
    let parts: Vec<String> = counts.iter().enumerate().filter(|(_, &n)| n > 0).map(|(i, &n)| {
        let (verb, one, many) = BUCKET_WORDS[i];
        format!("{verb} {n} {}", if n == 1 { one } else { many })
    }).collect();
    let mut sentence = match parts.len() {
        0 => "tool calls".into(),
        1 => parts[0].clone(),
        n => format!("{} and {}", parts[..n - 1].join(", "), parts[n - 1]),
    };
    if let Some(first) = sentence.chars().next() {
        sentence.replace_range(0..first.len_utf8(), &first.to_uppercase().to_string());
    }
    let rc = tool_run_counts(tools);
    if rc.failed > 0 { sentence.push_str(&format!(" · {} failed", rc.failed)); }
    if rc.running > 0 { sentence.push_str(" · running"); }
    sentence
}

pub fn tool_run_label(tools: &[&ChatToolState], open: bool) -> String {
    let Some(live) = tools.iter().rev().find(|t| t.running).copied() else { return tool_run_summary(tools); };
    let rc = tool_run_counts(tools);
    if open {
        let mut gcounts = [0usize; 6];
        for t in tools { gcounts[GROUP_MAP[bucket_idx(&t.name)]] += 1; }
        let best = gcounts.iter().enumerate().fold(0, |best, (i, &n)| if n > gcounts[best] { i } else { best });
        return format!("{} · {} steps", GROUP_LABELS[best], rc.calls);
    }
    let target = tool_target(live.args.as_ref());
    let clipped = if target.chars().count() > LIVE_TARGET_LIMIT {
        format!("{}…", target.chars().take(LIVE_TARGET_LIMIT).collect::<String>())
    } else {
        target
    };
    let mut line = format!("{}{}{clipped}", LIVE_VERBS[bucket_idx(&live.name)], if clipped.is_empty() { "" } else { " " });
    if rc.failed > 0 { line.push_str(&format!(" · {} failed", rc.failed)); }
    line
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SubagentGroupSummary { pub total: usize, pub working: usize, pub failed: usize, pub completed: usize, pub tokens: u64 }

pub fn subagent_group_summary(tools: &[&ChatToolState]) -> SubagentGroupSummary {
    let mut s = SubagentGroupSummary { total: tools.len(), ..Default::default() };
    for t in tools {
        if t.running { s.working += 1; } else if t.is_error { s.failed += 1; } else { s.completed += 1; }
        if let Some(tok) = crate::subagent::subagent_tokens(&t.output) { s.tokens += tok; }
    }
    s
}

pub fn subagent_group_label(s: &SubagentGroupSummary) -> String {
    let mut parts = vec![format!("{} subagents", s.total)];
    if s.working > 0 { parts.push(format!("{} running", s.working)); }
    if s.failed > 0 { parts.push(format!("{} failed", s.failed)); }
    if s.working == 0 && s.failed == 0 { parts.push("done".into()); }
    parts.join(" · ")
}

pub fn subagent_group_meta(s: &SubagentGroupSummary) -> String {
    if s.tokens > 0 { format!("{} tokens", s.tokens) } else { String::new() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind { Meta, Hunk, Add, Del, Context }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine { pub kind: DiffLineKind, pub text: String }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffFile { pub path: String, pub additions: usize, pub deletions: usize, pub lines: Vec<DiffLine> }

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ToolView { pub diff: Option<Vec<DiffFile>>, pub json: Option<String> }

fn clean_diff_path(value: &str) -> String {
    let mut p = value.trim();
    if p.len() >= 2 && p.starts_with('"') && p.ends_with('"') { p = &p[1..p.len() - 1]; }
    p.strip_prefix("b/").or_else(|| p.strip_prefix("a/")).unwrap_or(p).into()
}

fn is_numbered_display_diff(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('+').or_else(|| line.strip_prefix('-')) else { return false; };
    let trimmed = rest.trim_start();
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && trimmed.get(digits..).and_then(|t| t.chars().next()).is_some_and(char::is_whitespace)
}

fn new_diff_file(path: impl Into<String>) -> DiffFile {
    DiffFile { path: path.into(), additions: 0, deletions: 0, lines: Vec::new() }
}

pub fn parse_diff(text: &str) -> Option<Vec<DiffFile>> {
    let lines: Vec<&str> = text.split('\n').collect();
    let display = lines.iter().any(|l| is_numbered_display_diff(l));
    if !display && !lines.iter().any(|l| l.starts_with("@@")) { return None; }
    let mut files = if display { vec![new_diff_file("changes")] } else { Vec::new() };
    let mut in_hunk = false;
    let push_line = |files: &mut Vec<DiffFile>, kind: DiffLineKind, line: &str| {
        if let Some(f) = files.last_mut() { f.lines.push(DiffLine { kind, text: line.into() }); }
    };
    for line in lines {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let mut parts = rest.split_whitespace();
            if let (Some(_), Some(b)) = (parts.next(), parts.next()) {
                in_hunk = false;
                let b = clean_diff_path(b);
                files.push(new_diff_file(if b.is_empty() { "changes".into() } else { b }));
                push_line(&mut files, DiffLineKind::Meta, line);
                continue;
            }
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            let path = match clean_diff_path(rest).as_str() { "/dev/null" => "deleted".into(), "" => "changes".into(), p => p.into() };
            if files.is_empty() || in_hunk { files.push(new_diff_file(path)); }
            else if let Some(cur) = files.last_mut() {
                if cur.lines.iter().all(|e| e.kind == DiffLineKind::Meta) { cur.path = path; }
            }
            push_line(&mut files, DiffLineKind::Meta, line);
            continue;
        }
        if line.starts_with("--- ") {
            if files.is_empty() { files.push(new_diff_file("changes")); }
            push_line(&mut files, DiffLineKind::Meta, line);
            continue;
        }
        if line.starts_with("@@") {
            if files.is_empty() { files.push(new_diff_file("changes")); }
            in_hunk = true;
            push_line(&mut files, DiffLineKind::Hunk, line);
            continue;
        }
        let Some(file) = files.last_mut() else { continue; };
        if let Some(rest) = line.strip_prefix('+') {
            if !rest.is_empty() { file.additions += 1; file.lines.push(DiffLine { kind: DiffLineKind::Add, text: line.into() }); }
        } else if let Some(rest) = line.strip_prefix('-') {
            if !rest.is_empty() { file.deletions += 1; file.lines.push(DiffLine { kind: DiffLineKind::Del, text: line.into() }); }
        } else if line.starts_with(' ') {
            file.lines.push(DiffLine { kind: DiffLineKind::Context, text: line.into() });
        } else if line.starts_with('\\') || !line.is_empty() {
            file.lines.push(DiffLine { kind: DiffLineKind::Meta, text: line.into() });
        }
    }
    (!files.is_empty()).then_some(files)
}

pub fn pretty_json(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if !trimmed.starts_with(['{', '[']) { return None; }
    let value: Value = serde_json::from_str(trimmed).ok()?;
    (value.is_object() || value.is_array()).then(|| serde_json::to_string_pretty(&value).ok()).flatten()
}

pub fn tool_view(text: &str) -> ToolView {
    ToolView { diff: parse_diff(text), json: pretty_json(text) }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool(name: &str, args: Value) -> ChatToolState {
        let mut state = ChatToolState::new("t", name);
        state.args = Some(args);
        state
    }

    #[test]
    fn tool_target_tries_recognized_keys_in_order() {
        assert_eq!(
            tool_target(Some(&json!({"path": "src/main.rs", "command": "ls"}))),
            "ls"
        );
        assert_eq!(
            tool_target(Some(&json!({"path": "  src/a\nsecond"}))),
            "src/a"
        );
        assert_eq!(tool_target(Some(&json!({"unknown": "x"}))), "");
        assert_eq!(tool_target(None), "");
    }

    #[test]
    fn tool_label_title_cases_snake_and_kebab() {
        assert_eq!(tool_label("read_file"), "Read File");
        assert_eq!(tool_label("web-search"), "Web Search");
        assert_eq!(tool_label("  "), "Tool");
    }

    #[test]
    fn tool_summary_matches_old_rules() {
        let mut read = tool("read", json!({"path": "a.rs"}));
        read.output = "one\ntwo\n\nthree".to_string();
        read.running = false;
        assert_eq!(read.summary(), "3 lines");

        let mut edit = tool("edit", json!({"path": "src/a.rs"}));
        edit.output = "ok".to_string();
        edit.running = false;
        assert_eq!(edit.summary(), "src/a.rs");

        let mut diff = tool("edit", json!({"path": "a.rs"}));
        diff.output = "ok".to_string();
        diff.diff = "--- a/a.rs\n+++ b/a.rs\n@@ -1 +1,2 @@\n-old\n+new\n+more".to_string();
        assert_eq!(diff.summary(), "1 file +2 −1");

        let mut bash = tool("bash", json!({"command": "cargo test"}));
        bash.output = "compiling\nok\ntest result: ok".to_string();
        assert_eq!(bash.summary(), "test result: ok");

        let mut running = tool("bash", json!({}));
        assert_eq!(running.summary(), "Running");
        running.running = false;
        running.is_error = true;
        assert_eq!(running.summary(), "Failed");
    }

    #[test]
    fn tool_run_summary_buckets_and_failures() {
        let mut a = tool("grep", json!({"pattern": "x"}));
        a.is_error = true;
        let mut b = tool("read", json!({"path": "a"}));
        b.running = false;
        let mut c = tool("read", json!({"path": "b"}));
        c.running = false;
        let tools = [&a, &b, &c];
        assert_eq!(
            tool_run_summary(&tools),
            "Searched 1 time and read 2 files · 1 failed · running"
        );
        let counts = tool_run_counts(&tools);
        assert_eq!(
            counts,
            ToolRunCounts {
                calls: 3,
                failed: 1,
                running: 1
            }
        );
    }

    #[test]
    fn tool_run_label_live_and_open() {
        let mut a = tool("read", json!({"path": "main.png"}));
        a.running = false;
        let mut b = tool("bash", json!({"command": "cargo test"}));
        b.running = true;
        {
            let tools = [&a, &b];
            assert_eq!(tool_run_label(&tools, false), "Running cargo test");
            assert_eq!(tool_run_label(&tools, true), "Exploring · 2 steps");
        }
        b.running = false;
        let tools = [&a, &b];
        assert_eq!(tool_run_label(&tools, false), "Read 1 file and ran 1 command");
    }

    #[test]
    fn tool_run_min_is_two() {
        assert!(!folds_tool_run(1));
        assert!(folds_tool_run(TOOL_RUN_MIN));
        assert!(folds_tool_run(3));
    }

    #[test]
    fn parse_diff_handles_git_headers_and_display_diffs() {
        let git = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1,2 @@\n-old\n+new\n+more";
        let files = parse_diff(git).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "a.rs");
        assert_eq!(files[0].additions, 2);
        assert_eq!(files[0].deletions, 1);

        let display = " 3 const c\n-2 old\n+2 new";
        let files = parse_diff(display).unwrap();
        assert_eq!(files[0].path, "changes");
        assert_eq!(files[0].additions, 1);
        assert_eq!(files[0].deletions, 1);
        assert!(parse_diff("just text").is_none());
    }

    #[test]
    fn pretty_json_only_when_whole_output_is_one_value() {
        assert_eq!(
            pretty_json(" {\"a\":1} ").as_deref(),
            Some("{\n  \"a\": 1\n}")
        );
        assert!(pretty_json("log\n{\"a\":1}").is_none());
        assert!(pretty_json("[1,2]").is_some());
        assert!(pretty_json("\"text\"").is_none());
        let view = tool_view("{\"a\":1}");
        assert!(view.json.is_some());
        assert!(view.diff.is_none());
    }

    #[test]
    fn subagent_group_summary_counts_states_and_tokens() {
        let mut a = tool("agent", json!({"description": "one"}));
        a.running = true;
        let mut b = tool("agent", json!({"description": "two"}));
        b.running = false;
        b.is_error = true;
        let mut c = tool("agent", json!({"description": "three"}));
        c.running = false;
        c.output = "total_tokens: 1234".into();
        let tools = [&a, &b, &c];
        let summary = subagent_group_summary(&tools);
        assert_eq!(
            summary,
            SubagentGroupSummary {
                total: 3,
                working: 1,
                failed: 1,
                completed: 1,
                tokens: 1234
            }
        );
        assert_eq!(subagent_group_label(&summary), "3 subagents · 1 running · 1 failed");
        assert_eq!(subagent_group_meta(&summary), "1234 tokens");
        let done = subagent_group_summary(&[&c]);
        assert_eq!(subagent_group_label(&done), "1 subagents · done");
    }

    #[test]
    fn cap_tool_output_keeps_small_and_truncates_large_on_utf8_boundary() {
        assert_eq!(cap_tool_output("hello"), "hello");
        let exact = "a".repeat(MAX_TOOL_OUTPUT_BYTES);
        assert_eq!(cap_tool_output(&exact), exact);

        // Multi-byte UTF-8 characters crossing the 64 KB boundary must not panic.
        let big = "界".repeat(MAX_TOOL_OUTPUT_BYTES / 2);
        let capped = cap_tool_output(&big);
        assert!(capped.contains("truncated,"));
        assert!(capped.len() < MAX_TOOL_OUTPUT_BYTES + 64);
    }

}
