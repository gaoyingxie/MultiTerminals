//! Ported from `tests/test-chat-tool-run.ts`,
//! `test-chat-tool-summary.ts`, and `test-chat-tool-view.ts`.

use serde_json::{json, Value};

use crate::model::timeline::{
    folds_tool_run, parse_diff, pretty_json, tool_run_counts, tool_run_label, tool_run_summary,
    tool_summary, tool_target, tool_view, ChatToolState, DiffLineKind, TOOL_RUN_MIN,
};
use crate::view::state::{ChatMessage, ChatState, DisplayRow, Role};

fn tool_state(name: &str, running: bool, is_error: bool, args: Option<Value>) -> ChatToolState {
    ChatToolState {
        id: format!("{name}-id"),
        name: name.to_string(),
        args,
        running,
        is_error,
        ..ChatToolState::default()
    }
}

fn tool_msg(name: &str) -> ChatMessage {
    let mut m = ChatMessage::new(Role::Tool, "");
    m.tool = Some(tool_state(name, false, false, None));
    m
}

fn reasoning_msg() -> ChatMessage {
    ChatMessage::new(Role::Reasoning, "think about the next step")
}

// --- test-chat-tool-run.ts ---

#[test]
fn tool_run_summary_categories_and_order() {
    let mut mixed = Vec::new();
    for _ in 0..6 {
        mixed.push(tool_state("grep", false, false, None));
    }
    for _ in 0..17 {
        mixed.push(tool_state("read", false, false, None));
    }
    for _ in 0..15 {
        mixed.push(tool_state("bash", false, false, None));
    }
    let refs: Vec<&ChatToolState> = mixed.iter().collect();
    assert_eq!(
        tool_run_summary(&refs),
        "Searched 6 times, read 17 files and ran 15 commands"
    );

    let r1 = tool_state("read", false, false, None);
    let r2 = tool_state("read", false, false, None);
    assert_eq!(tool_run_summary(&[&r1, &r2]), "Read 2 files");
    assert_eq!(tool_run_summary(&[]), "Tool calls");

    let unknown = tool_state("mcp_thing", false, false, None);
    assert_eq!(tool_run_summary(&[&unknown]), "Called 1 tool");

    let upper = tool_state("BASH", false, false, None);
    assert_eq!(tool_run_summary(&[&upper]), "Ran 1 command");
}

#[test]
fn tool_run_summary_and_counts_keep_failures_and_running_visible() {
    let b_err = tool_state("bash", false, true, None);
    let b_ok = tool_state("bash", false, false, None);
    assert_eq!(tool_run_summary(&[&b_err, &b_ok]), "Ran 2 commands · 1 failed");

    let r_live = tool_state("read", true, false, None);
    let g_ok = tool_state("grep", false, false, None);
    assert_eq!(
        tool_run_summary(&[&r_live, &g_ok]),
        "Searched 1 time and read 1 file · running"
    );

    let both = tool_state("edit", true, true, None);
    assert_eq!(tool_run_summary(&[&both]), "Edited 1 file · 1 failed · running");

    let g_live = tool_state("grep", true, false, None);
    let r_ok = tool_state("read", false, false, None);
    let counts = tool_run_counts(&[&b_err, &r_ok, &g_live]);
    assert_eq!(counts.calls, 3);
    assert_eq!(counts.failed, 1);
    assert_eq!(counts.running, 1);

    assert!(!folds_tool_run(1));
    assert_eq!(TOOL_RUN_MIN, 2);
    assert!(folds_tool_run(2));
    assert!(folds_tool_run(9));
}

#[test]
fn tool_run_span_through_view_state_handles_thinking_assistant_and_subagent() {
    // Thinking between two calls stays inside the run; thinking after last call stays outside.
    let mut state = ChatState::new();
    state.set_messages(vec![
        tool_msg("read"),
        reasoning_msg(),
        tool_msg("grep"),
        reasoning_msg(),
    ]);
    let rows = state.display_rows();
    assert_eq!(rows.len(), 2, "expected ToolRun + trailing reasoning: {rows:?}");
    match &rows[0] {
        DisplayRow::ToolRun { item_indices, .. } => assert_eq!(item_indices.len(), 3),
        other => panic!("expected ToolRun, got {other:?}"),
    }
    assert!(matches!(rows[1], DisplayRow::Item { .. }));

    // Assistant row breaks a run; subagent tool (`task`) breaks a run.
    let mut state2 = ChatState::new();
    state2.set_messages(vec![
        tool_msg("read"),
        ChatMessage::new(Role::Assistant, "hi"),
        tool_msg("grep"),
    ]);
    assert!(state2
        .display_rows()
        .iter()
        .all(|r| !matches!(r, DisplayRow::ToolRun { .. })));

    let mut state3 = ChatState::new();
    state3.set_messages(vec![tool_msg("read"), reasoning_msg(), tool_msg("task")]);
    assert!(state3
        .display_rows()
        .iter()
        .all(|r| !matches!(r, DisplayRow::ToolRun { .. })));
}

#[test]
fn tool_target_and_tool_run_label_live_and_finished() {
    assert_eq!(
        tool_target(Some(&json!({ "command": "git status" }))),
        "git status"
    );
    assert_eq!(
        tool_target(Some(&json!({ "path": "src/main.ts" }))),
        "src/main.ts"
    );
    assert_eq!(tool_target(Some(&json!({ "pattern": "TODO" }))), "TODO");
    assert_eq!(
        tool_target(Some(&json!({ "command": "echo a\necho b" }))),
        "echo a"
    );
    assert_eq!(tool_target(None), "");
    assert_eq!(tool_target(Some(&json!({}))), "");

    let g = tool_state("grep", false, false, Some(json!({ "pattern": "TODO" })));
    let r = tool_state("read", true, false, Some(json!({ "path": "main.png" })));
    assert_eq!(tool_run_label(&[&g, &r], false), "Reading main.png");
    assert_eq!(tool_run_label(&[&g, &r], true), "Exploring · 2 steps");

    let bash_run = tool_state(
        "bash",
        true,
        false,
        Some(json!({ "command": "git status" })),
    );
    assert_eq!(tool_run_label(&[&bash_run], false), "Running git status");

    let no_args = tool_state("read", true, false, None);
    assert_eq!(tool_run_label(&[&no_args], false), "Reading");

    let unknown_live = tool_state("mcp_thing", true, false, Some(json!({ "path": "x" })));
    assert_eq!(tool_run_label(&[&unknown_live], false), "Calling x");

    let long_target = tool_state(
        "read",
        true,
        false,
        Some(json!({ "path": "a".repeat(90) })),
    );
    assert!(tool_run_label(&[&long_target], false).ends_with('…'));

    let err_bash = tool_state("bash", false, true, None);
    assert_eq!(
        tool_run_label(&[&err_bash, &r], false),
        "Reading main.png · 1 failed"
    );

    let r_done = tool_state("read", false, false, None);
    let b_done = tool_state("bash", false, false, None);
    assert_eq!(
        tool_run_label(&[&r_done, &b_done], false),
        tool_run_summary(&[&r_done, &b_done])
    );
    assert_eq!(
        tool_run_label(&[&r_done, &b_done], true),
        tool_run_summary(&[&r_done, &b_done])
    );
    assert!(tool_run_label(&[&err_bash], false).contains("1 failed"));
}

// --- test-chat-tool-summary.ts ---

#[test]
fn tool_summary_all_oracle_cases() {
    assert_eq!(tool_summary(&tool_state("bash", true, false, None)), "Running");
    assert_eq!(tool_summary(&tool_state("bash", false, true, None)), "Failed");
    assert_eq!(tool_summary(&tool_state("bash", false, false, None)), "");

    let mut read = tool_state("read", false, false, None);
    read.output = "a\nb\nc".into();
    assert_eq!(tool_summary(&read), "3 lines");

    let mut grep = tool_state("grep", false, false, None);
    grep.output = "x:1\ny:2".into();
    assert_eq!(tool_summary(&grep), "2 lines of output");

    let mut write = tool_state("write", false, false, Some(json!({ "path": "src/a.ts" })));
    write.output = "ok".into();
    assert_eq!(tool_summary(&write), "src/a.ts");

    let mut bash = tool_state("bash", false, false, None);
    bash.output = "noise\n29 passed".into();
    assert_eq!(tool_summary(&bash), "29 passed");

    let mut edit_diff = tool_state("edit", false, false, None);
    edit_diff.output = [
        "diff --git a/src/one.ts b/src/one.ts",
        "--- a/src/one.ts",
        "+++ b/src/one.ts",
        "@@ -1,2 +1,3 @@",
        " const a = 1",
        "-const b = 2",
        "+const b = 3",
        "+const c = 4",
    ]
    .join("\n");
    assert_eq!(tool_summary(&edit_diff), "1 file +2 −1");

    let mut long_out = tool_state("other", false, false, None);
    long_out.output = "x".repeat(200);
    assert!(tool_summary(&long_out).ends_with('…'));

    let mut mystery = tool_state("mystery", false, false, None);
    mystery.output = "answer\nmore".into();
    assert_eq!(tool_summary(&mystery), "answer");

    let mut details_diff = tool_state("edit", false, false, Some(json!({ "path": "src/two.ts" })));
    details_diff.output = "Successfully replaced 1 block(s) in src/two.ts.".into();
    details_diff.diff = [" 1 const a = 1", "-1 const old", "+1 const b = 2"].join("\n");
    assert_eq!(tool_summary(&details_diff), "1 file +1 −1");
}

// --- test-chat-tool-view.ts ---

#[test]
fn tool_view_parse_diff_and_pretty_json_match_oracle() {
    let git_diff = [
        "diff --git a/src/one.ts b/src/one.ts",
        "index 1..2 100644",
        "--- a/src/one.ts",
        "+++ b/src/one.ts",
        "@@ -1,3 +1,4 @@",
        " const a = 1",
        "-const b = 2",
        "+const b = 3",
        "+const c = 4",
        " return a",
    ]
    .join("\n");

    let diff = parse_diff(&git_diff).expect("recognized diff");
    assert_eq!(diff.len(), 1);
    assert_eq!(diff[0].path, "src/one.ts");
    assert_eq!(diff[0].additions, 2);
    assert_eq!(diff[0].deletions, 1);
    let kinds: Vec<&str> = diff[0]
        .lines
        .iter()
        .map(|l| match l.kind {
            DiffLineKind::Meta => "meta",
            DiffLineKind::Hunk => "hunk",
            DiffLineKind::Add => "add",
            DiffLineKind::Del => "del",
            DiffLineKind::Context => "context",
        })
        .collect();
    assert_eq!(
        kinds.join(","),
        "meta,meta,meta,meta,hunk,context,del,add,add,context"
    );

    let two_files = [
        "diff --git a/a.txt b/a.txt",
        "--- a/a.txt",
        "+++ b/a.txt",
        "@@ -1 +1 @@",
        "-old",
        "+new",
        "diff --git a/b.txt b/b.txt",
        "--- a/b.txt",
        "+++ b/b.txt",
        "@@ -1 +1 @@",
        "-left",
        "+right",
    ]
    .join("\n");
    let pair = parse_diff(&two_files).expect("two files");
    assert_eq!(pair.len(), 2);
    assert_eq!(pair[1].path, "b.txt");
    assert_eq!(pair[1].additions, 1);
    assert_eq!(pair[1].deletions, 1);

    let plain = ["--- old.txt", "+++ new.txt", "@@ -1 +1 @@", "-a", "+b"].join("\n");
    let plain_diff = parse_diff(&plain).expect("plain diff");
    assert_eq!(plain_diff[0].path, "new.txt");
    assert!(plain_diff[0]
        .lines
        .iter()
        .any(|l| l.kind == DiffLineKind::Hunk));

    assert!(parse_diff("--- a\n+++ b\n").is_none());
    assert!(parse_diff("hello\nworld").is_none());

    assert_eq!(
        pretty_json(r#"{"a":1,"nested":{"b":[1,2]}}"#).as_deref(),
        Some("{\n  \"a\": 1,\n  \"nested\": {\n    \"b\": [\n      1,\n      2\n    ]\n  }\n}")
    );
    assert_eq!(pretty_json("[1,2]").as_deref(), Some("[\n  1,\n  2\n]"));
    assert_eq!(pretty_json("42"), None);
    assert_eq!(pretty_json("{oops}"), None);
    assert_eq!(pretty_json("log\n{\"a\":1}"), None);

    let view = tool_view(&git_diff);
    assert!(view.diff.is_some());
    assert!(view.json.is_none());
    let plain_view = tool_view("done");
    assert!(plain_view.diff.is_none());
    assert!(plain_view.json.is_none());
}
