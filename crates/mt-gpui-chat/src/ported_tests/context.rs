//! Ported from `tests/test-chat-context.ts`.

use serde_json::json;

use crate::model::context::{
    context_report, context_usage, prompt_usage, ContextReportInput, ContextReportRow,
    ContextUsage, UsageRow,
};
use crate::model::types::ChatUsage;

fn total(context: f64, estimated: bool) -> ChatUsage {
    ChatUsage {
        context,
        window: 200_000.0,
        percent: 0.0,
        input: 0.0,
        output: 0.0,
        cache_read: 0.0,
        cache_write: 0.0,
        estimated: Some(estimated),
        cache_hit_rate: None,
        tps: None,
    }
}

fn default_estimate() -> ContextUsage {
    ContextUsage {
        tokens: 25,
        window: 200_000,
        percent: 0,
    }
}

#[test]
fn context_usage_estimation_and_window_rules() {
    assert_eq!(context_usage(&[], "Sonnet", None).tokens, 0);
    assert_eq!(context_usage(&[UsageRow::text("abcd")], "Sonnet", None).tokens, 1);
    assert_eq!(
        context_usage(&[UsageRow::with_output("", "abcdefgh")], "Sonnet", None).tokens,
        2
    );
    assert_eq!(
        context_usage(&[UsageRow::text("abcd")], "Sonnet", None).window,
        200_000
    );
    assert_eq!(
        context_usage(&[UsageRow::text("abcd")], "Flash [1m]", None).window,
        1_000_000
    );

    let s800 = "x".repeat(800);
    assert_eq!(
        context_usage(&[UsageRow::text(&s800)], "Sonnet", None).percent,
        0
    );
    let s40k = "x".repeat(40_000);
    assert_eq!(
        context_usage(&[UsageRow::text(&s40k)], "Flash [1m]", None).percent,
        1
    );
    let s2m = "x".repeat(2_000_000);
    assert_eq!(
        context_usage(&[UsageRow::text(&s2m)], "Sonnet", None).percent,
        100
    );

    let s400k = "x".repeat(400_000);
    assert_eq!(
        context_usage(&[UsageRow::text(&s400k)], "Sonnet", Some(1_000_000)).percent,
        10
    );
    assert_eq!(
        context_usage(&[UsageRow::text(&s400k)], "Flash [1m]", Some(200_000)).percent,
        50
    );
}

#[test]
fn prompt_usage_prefers_total_tokens_and_computes_cache_hit() {
    let counted = prompt_usage(
        &json!({ "input": 10, "output": 5, "cacheRead": 90, "cacheWrite": 0, "totalTokens": 120 }),
        1_000.0,
    )
    .expect("counted");
    assert_eq!(counted.context, 120.0);
    assert_eq!(counted.percent, 12.0);
    assert_eq!(counted.input, 10.0);
    assert_eq!(counted.output, 5.0);
    assert_eq!(counted.cache_hit_rate, Some(90.0));
    assert_eq!(counted.estimated, Some(true));

    let summed = prompt_usage(
        &json!({ "input": 10, "output": 5, "cacheRead": 90, "cacheWrite": 0 }),
        1_000.0,
    )
    .expect("summed");
    assert_eq!(summed.context, 105.0);

    assert!(prompt_usage(&json!(null), 1_000.0).is_none());
    assert!(prompt_usage(&json!({ "input": 0, "output": 0 }), 1_000.0).is_none());
}

#[test]
fn context_report_header_sections_tools_messages_and_arithmetic() {
    let empty = context_report(&ContextReportInput {
        sections: vec![],
        tools: vec![],
        rows: vec![],
        usage: None,
        estimate: default_estimate(),
    });
    assert_eq!(empty[0], "Context 25 / 200k (0%) · Estimated from text");
    assert_eq!(empty[1], "░".repeat(24));
    assert_eq!(
        empty[2],
        "No request recorded in this turn yet; send a message and come back for the breakdown."
    );

    let measured = context_report(&ContextReportInput {
        sections: vec![],
        tools: vec![],
        rows: vec![],
        usage: Some(total(1_000.0, false)),
        estimate: default_estimate(),
    });
    assert_eq!(measured[0], "Context 1k / 200k (0.5%) · Measured");

    let est_last = context_report(&ContextReportInput {
        sections: vec![],
        tools: vec![],
        rows: vec![],
        usage: Some(total(1_000.0, true)),
        estimate: default_estimate(),
    });
    assert!(est_last[0].ends_with("· Estimated from the last reply"));

    let sec = context_report(&ContextReportInput {
        sections: vec![
            ("rules".into(), "x".repeat(400)),
            ("docs".into(), "x".repeat(40)),
            ("project_context".into(), "p".repeat(400)),
            ("skills".into(), "s".repeat(80)),
        ],
        tools: vec![],
        rows: vec![],
        usage: None,
        estimate: default_estimate(),
    });
    assert_eq!(sec[2], "System prompt  110 (0.1%)");
    assert_eq!(sec[3], "  ↳ Rules  100");
    assert_eq!(sec[4], "  ↳ Docs  10");
    assert_eq!(sec[5], "Instruction files  100 (0.1%)");
    assert_eq!(sec[6], "Skills  20 (0%)");

    let tool_lines = context_report(&ContextReportInput {
        sections: vec![],
        tools: vec![json!({ "name": "bash", "description": "run", "parameters": { "type": "object" } })],
        rows: vec![],
        usage: None,
        estimate: default_estimate(),
    });
    assert_eq!(tool_lines[2], "Tool definitions  7 (0%)");
    assert_eq!(tool_lines[3], "  ↳ bash  7");

    let nameless_tool = context_report(&ContextReportInput {
        sections: vec![],
        tools: vec![json!({ "description": "x" })],
        rows: vec![],
        usage: None,
        estimate: default_estimate(),
    });
    assert_eq!(nameless_tool.len(), 3);

    let many_tools = context_report(&ContextReportInput {
        sections: vec![],
        tools: ["a", "b", "c", "d", "e", "f"]
            .into_iter()
            .map(|name| json!({ "name": name, "parameters": {} }))
            .collect(),
        rows: vec![],
        usage: None,
        estimate: default_estimate(),
    });
    assert!(many_tools.iter().any(|l| l == "  ↳ Other  4"));

    let msg_lines = context_report(&ContextReportInput {
        sections: vec![],
        tools: vec![],
        rows: vec![
            ContextReportRow {
                kind: "user".into(),
                text: "x".repeat(40),
                ..Default::default()
            },
            ContextReportRow {
                kind: "assistant".into(),
                text: "x".repeat(20),
                ..Default::default()
            },
            ContextReportRow {
                kind: "reasoning".into(),
                text: "x".repeat(8),
                ..Default::default()
            },
            ContextReportRow {
                kind: "tool".into(),
                text: "ignored".into(),
                tool_name: Some("read".into()),
                tool_args: Some(json!({ "path": "a" })),
                tool_output: Some("x".repeat(40)),
                tool_diff: None,
            },
            ContextReportRow {
                kind: "compaction".into(),
                text: "x".repeat(8),
                ..Default::default()
            },
        ],
        usage: None,
        estimate: default_estimate(),
    });
    assert_eq!(
        msg_lines[2..9].join("|"),
        "Question  10 (0%)|Reply  5 (0%)|Thinking  2 (0%)|Tool calls  4 (0%)|Tool output  10 (0%)|  ↳ read  10|Compaction summary  2 (0%)"
    );

    let diff_pos = context_report(&ContextReportInput {
        sections: vec![("rules".into(), "x".repeat(400))],
        tools: vec![],
        rows: vec![ContextReportRow {
            kind: "user".into(),
            text: "x".repeat(40),
            ..Default::default()
        }],
        usage: Some(total(1_000.0, false)),
        estimate: default_estimate(),
    });
    assert_eq!(
        diff_pos[diff_pos.len() - 2],
        "Estimated total 110; differs from the measured one by +890 (tokenizer and request wrapper; tool definitions estimated as JSON)"
    );

    let diff_neg = context_report(&ContextReportInput {
        sections: vec![("rules".into(), "x".repeat(400))],
        tools: vec![],
        rows: vec![],
        usage: Some(total(50.0, false)),
        estimate: default_estimate(),
    });
    assert!(diff_neg[diff_neg.len() - 2].contains("by −50"));

    let tail = context_report(&ContextReportInput {
        sections: vec![],
        tools: vec![],
        rows: vec![ContextReportRow {
            kind: "user".into(),
            text: "x".into(),
            ..Default::default()
        }],
        usage: None,
        estimate: default_estimate(),
    });
    assert_eq!(
        tail.last().unwrap(),
        "Per-entry views like /context injections exist only in the terminal."
    );
}
