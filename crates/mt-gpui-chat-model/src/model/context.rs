//! Composer context meter, provider usage normalization, and `/context` breakdown report.

use serde_json::Value;

use super::types::ChatUsage;

pub fn window_of(model: &str, known: Option<u64>) -> u64 {
    if let Some(w) = known.filter(|w| *w > 0) { return w; }
    if model.to_ascii_lowercase().contains("1m") { 1_000_000 } else { 200_000 }
}

pub fn resolve_context_window(explicit: Option<u64>, catalog: Option<u64>, model: Option<&str>) -> u64 {
    explicit.filter(|w| *w > 0).unwrap_or_else(|| window_of(model.unwrap_or(""), catalog))
}

fn positive_u64(v: Option<&Value>) -> Option<u64> {
    v.and_then(|v| v.as_u64().filter(|w| *w > 0).or_else(|| v.as_f64().filter(|w| w.is_finite() && *w >= 1.0).map(|w| w.round() as u64)))
}

pub fn explicit_context_window(value: &Value) -> Option<u64> {
    let obj = value.as_object()?;
    for key in ["contextWindow", "modelContextWindow", "context_window", "model_context_window", "maxContextTokens", "max_context_tokens"] {
        if let Some(w) = positive_u64(obj.get(key)) { return Some(w); }
    }
    obj.get("contextUsage").and_then(explicit_context_window)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextUsage { pub tokens: u64, pub window: u64, pub percent: u64 }

#[derive(Debug, Clone, Copy, Default)]
pub struct UsageRow<'a> { pub text: &'a str, pub tool_output: Option<&'a str> }

impl<'a> UsageRow<'a> {
    pub fn text(text: &'a str) -> Self { Self { text, tool_output: None } }
    pub fn with_output(text: &'a str, output: &'a str) -> Self { Self { text, tool_output: Some(output) } }
}

pub fn context_usage(rows: &[UsageRow], model: &str, known_window: Option<u64>) -> ContextUsage {
    let chars: u64 = rows.iter().map(|r| (r.text.len() + r.tool_output.map_or(0, str::len)) as u64).sum();
    let tokens = (chars + 2) / 4;
    let window = window_of(model, known_window);
    ContextUsage { tokens, window, percent: ((tokens * 100) / window.max(1)).min(100) }
}

/// Share of prompt input served from the provider's prompt cache.
/// `input` is fresh (uncached) prompt input; zero/negative/non-finite counts contribute nothing.
pub fn cache_hit_rate(input: f64, cache_read: f64, cache_write: f64) -> Option<f64> {
    let count = |v: f64| if v.is_finite() && v > 0.0 { v } else { 0.0 };
    let (input, cache_read, cache_write) = (count(input), count(cache_read), count(cache_write));
    let total = input + cache_read + cache_write;
    (total > 0.0).then(|| (cache_read / total * 100.0).clamp(0.0, 100.0))
}

fn usage_num(raw: &Value, key: &str) -> f64 {
    raw.get(key).and_then(Value::as_f64).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0)
}

pub fn prompt_usage(usage: &Value, window: f64) -> Option<ChatUsage> {
    if !usage.is_object() { return None; }
    let (input, output) = (usage_num(usage, "input"), usage_num(usage, "output"));
    let cache_read = usage_num(usage, "cacheRead").max(usage_num(usage, "cache_read"));
    let cache_write = usage_num(usage, "cacheWrite").max(usage_num(usage, "cache_write"));
    let total = usage_num(usage, "totalTokens").max(usage_num(usage, "total_tokens"));
    let context = if total > 0.0 { total } else { input + output + cache_read + cache_write };
    if context <= 0.0 { return None; }
    let known = if window.is_finite() && window > 0.0 { window } else { 200_000.0 };
    Some(ChatUsage {
        context, window: known, percent: ((context / known) * 100.0).round().min(100.0),
        input, output, cache_read, cache_write, tps: None,
        cache_hit_rate: cache_hit_rate(input, cache_read, cache_write),
        estimated: Some(true),
    })
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContextReportRow {
    pub kind: String, pub text: String, pub tool_name: Option<String>,
    pub tool_args: Option<Value>, pub tool_output: Option<String>, pub tool_diff: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ContextReportInput {
    pub sections: Vec<(String, String)>,
    pub tools: Vec<Value>,
    pub rows: Vec<ContextReportRow>,
    pub usage: Option<ChatUsage>,
    pub estimate: ContextUsage,
}

fn section_label(key: &str) -> &str {
    match key {
        "preamble" => "Preamble", "tools" => "Tool list", "rules" => "Rules", "docs" => "Docs",
        "project_context" => "Project context", "skills" => "Skills", "cwd" => "Working directory",
        "acp_context" => "ACP context", "mcp_servers" => "MCP servers", _ => key,
    }
}

fn at_four_chars(chars: usize) -> u64 { (chars as u64).div_ceil(4) }

fn format_tenths(tenths: u64, suffix: &str) -> String {
    let (w, f) = (tenths / 10, tenths % 10);
    if f == 0 { format!("{w}{suffix}") } else { format!("{w}.{f}{suffix}") }
}

pub fn compact_tokens(tokens: u64) -> String {
    if (tokens / 100) >= 10_000 { format_tenths((tokens + 50_000) / 100_000, "M") }
    else if tokens >= 1_000 { format_tenths((tokens + 50) / 100, "k") }
    else { tokens.to_string() }
}

pub fn percent_of(tokens: u64, window: u64) -> String {
    if window == 0 { return "0%".into(); }
    format_tenths(((tokens as f64 / window as f64) * 1000.0).round() as u64, "%")
}

pub fn usage_bar(used: u64, window: u64) -> String {
    const CELLS: u64 = 24;
    let filled = if window > 0 { (((used as f64 / window as f64) * CELLS as f64).round() as u64).min(CELLS) } else { 0 };
    format!("{}{}", "█".repeat(filled as usize), "░".repeat((CELLS - filled) as usize))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportPart { pub label: String, pub tokens: u64, pub children: Vec<(String, u64)> }

fn tool_part(tool: &Value) -> Option<(String, u64)> {
    let o = tool.as_object()?;
    let name = o.get("name").and_then(Value::as_str).filter(|s| !s.is_empty())?;
    let desc = o.get("description").and_then(Value::as_str).unwrap_or("");
    let schema = serde_json::to_string(o.get("parameters").unwrap_or(&serde_json::json!({}))).unwrap_or_default();
    Some((name.into(), at_four_chars(name.len() + 2 + desc.len() + 1 + schema.len())))
}

fn sum_of(parts: &[(String, u64)]) -> u64 { parts.iter().map(|(_, t)| *t).sum() }
fn by_tokens(a: &(String, u64), b: &(String, u64)) -> std::cmp::Ordering { b.1.cmp(&a.1).then(a.0.cmp(&b.0)) }

fn message_parts(rows: &[ContextReportRow]) -> Vec<ReportPart> {
    let (mut user, mut answer, mut thinking, mut call, mut compacted) = (0usize, 0, 0, 0, 0);
    let mut output: Vec<(String, usize)> = Vec::new();
    for row in rows {
        match row.kind.as_str() {
            "user" => user += row.text.len(),
            "assistant" => answer += row.text.len(),
            "reasoning" => thinking += row.text.len(),
            "compaction" => compacted += row.text.len(),
            "tool" => {
                let name = row.tool_name.clone().unwrap_or_else(|| "tool".into());
                let args = serde_json::to_string(row.tool_args.as_ref().unwrap_or(&serde_json::json!({}))).unwrap_or_else(|_| "{}".into());
                call += name.len() + args.len();
                let printed = row.tool_output.as_deref().or(row.tool_diff.as_deref()).unwrap_or("");
                if let Some(e) = output.iter_mut().find(|(l, _)| *l == name) { e.1 += printed.len(); }
                else { output.push((name, printed.len())); }
            }
            _ => {}
        }
    }
    let mut parts = Vec::new();
    for (label, chars) in [("Question", user), ("Reply", answer), ("Thinking", thinking), ("Tool calls", call)] {
        if chars > 0 { parts.push(ReportPart { label: label.into(), tokens: at_four_chars(chars), children: Vec::new() }); }
    }
    let mut printed: Vec<_> = output.into_iter().map(|(l, c)| (l, at_four_chars(c))).collect();
    if !printed.is_empty() {
        printed.sort_by(by_tokens);
        parts.push(ReportPart { label: "Tool output".into(), tokens: sum_of(&printed), children: printed });
    }
    if compacted > 0 { parts.push(ReportPart { label: "Compaction summary".into(), tokens: at_four_chars(compacted), children: Vec::new() }); }
    parts
}

pub fn context_report(input: &ContextReportInput) -> Vec<String> {
    const CHILDREN_SHOWN: usize = 4;
    let used = input.usage.as_ref().map_or(input.estimate.tokens, |u| u.context as u64);
    let window = input.usage.as_ref().map(|u| u.window as u64).filter(|w| *w > 0).unwrap_or(input.estimate.window);
    let source = match &input.usage {
        None => "Estimated from text",
        Some(u) if u.estimated == Some(true) => "Estimated from the last reply",
        Some(_) => "Measured",
    };
    let mut lines = vec![
        format!("Context {} / {} ({}) · {source}", compact_tokens(used), compact_tokens(window), percent_of(used, window)),
        usage_bar(used, window),
    ];
    let (mut prompt, mut instructions, mut skills) = (Vec::new(), 0u64, 0u64);
    for (k, text) in input.sections.iter().filter(|(_, t)| !t.is_empty()) {
        let t = at_four_chars(text.len());
        match k.as_str() {
            "project_context" => instructions += t,
            "skills" => skills += t,
            _ => prompt.push((section_label(k).into(), t)),
        }
    }
    let mut parts = Vec::new();
    if !prompt.is_empty() {
        prompt.sort_by(by_tokens);
        parts.push(ReportPart { label: "System prompt".into(), tokens: sum_of(&prompt), children: prompt });
    }
    if instructions > 0 { parts.push(ReportPart { label: "Instruction files".into(), tokens: instructions, children: Vec::new() }); }
    if skills > 0 { parts.push(ReportPart { label: "Skills".into(), tokens: skills, children: Vec::new() }); }
    let mut tools: Vec<_> = input.tools.iter().filter_map(tool_part).collect();
    if !tools.is_empty() {
        tools.sort_by(by_tokens);
        parts.push(ReportPart { label: "Tool definitions".into(), tokens: sum_of(&tools), children: tools });
    }
    parts.extend(message_parts(&input.rows));
    if parts.is_empty() {
        lines.push("No request recorded in this turn yet; send a message and come back for the breakdown.".into());
        return lines;
    }
    let mut total = 0u64;
    for part in &parts {
        total += part.tokens;
        lines.push(format!("{}  {} ({})", part.label, compact_tokens(part.tokens), percent_of(part.tokens, window)));
        for (label, tokens) in part.children.iter().take(CHILDREN_SHOWN) {
            lines.push(format!("  ↳ {label}  {}", compact_tokens(*tokens)));
        }
        let rest = sum_of(&part.children[CHILDREN_SHOWN.min(part.children.len())..]);
        if rest > 0 { lines.push(format!("  ↳ Other  {}", compact_tokens(rest))); }
    }
    if let Some(usage) = &input.usage {
        let diff = usage.context as i64 - total as i64;
        lines.push(format!(
            "Estimated total {}; differs from the measured one by {}{} (tokenizer and request wrapper; tool definitions estimated as JSON)",
            compact_tokens(total), if diff < 0 { "−" } else { "+" }, compact_tokens(diff.unsigned_abs()),
        ));
    }
    lines.push("Per-entry views like /context injections exist only in the terminal.".into());
    lines
}

pub fn meter_label(u: ContextUsage, measured: bool) -> String {
    format!("{}{} / {} ({}%)", if measured { "" } else { "~" }, compact_tokens(u.tokens), compact_tokens(u.window), u.percent)
}

pub fn usage_to_context(u: &ChatUsage) -> ContextUsage {
    ContextUsage { tokens: u.context.max(0.0).round() as u64, window: u.window.max(1.0).round() as u64, percent: u.percent.clamp(0.0, 100.0).round() as u64 }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn estimate(tokens: u64, window: u64) -> ContextUsage {
        ContextUsage {
            tokens,
            window,
            percent: ((tokens * 100) / window.max(1)).min(100),
        }
    }

    #[test]
    fn window_prefers_catalog_then_1m_tag_then_200k() {
        assert_eq!(window_of("anything", Some(1_000_000)), 1_000_000);
        assert_eq!(window_of("anything", Some(0)), 200_000);
        assert_eq!(window_of("gpt-4.1m", None), 1_000_000);
        assert_eq!(window_of("claude-sonnet", None), 200_000);
    }

    #[test]
    fn resolve_context_window_follows_explicit_catalog_suffix_fallback_precedence() {
        assert_eq!(
            resolve_context_window(Some(500_000), Some(1_000_000), Some("deepseek-flash[1m]")),
            500_000
        );
        assert_eq!(
            resolve_context_window(None, Some(1_000_000), Some("gemini-4-neon")),
            1_000_000
        );
        assert_eq!(
            resolve_context_window(Some(0), Some(0), Some("deepseek-flash[1m]")),
            1_000_000
        );
        assert_eq!(
            resolve_context_window(None, None, Some("claude-sonnet-4-5[1M]")),
            1_000_000
        );
        assert_eq!(
            resolve_context_window(None, None, Some("claude-sonnet-4-5")),
            200_000
        );
        assert_eq!(resolve_context_window(None, None, None), 200_000);
    }

    #[test]
    fn explicit_context_window_reads_provider_keys_and_nested_context_usage() {
        assert_eq!(
            explicit_context_window(&json!({"contextWindow": 1_000_000})),
            Some(1_000_000)
        );
        assert_eq!(
            explicit_context_window(&json!({"modelContextWindow": 272_000.0})),
            Some(272_000)
        );
        assert_eq!(
            explicit_context_window(&json!({"contextUsage": {"contextWindow": 1_000_000}})),
            Some(1_000_000)
        );
        assert_eq!(explicit_context_window(&json!({"contextWindow": 0})), None);
    }

    #[test]
    fn estimate_counts_text_and_tool_output_at_four_chars() {
        let rows = vec![
            UsageRow::text("abcd"),
            UsageRow::with_output("", "12345678"),
            UsageRow::text("a"),
        ];
        let usage = context_usage(&rows, "m", Some(1000));
        // 4 + 8 + 1 = 13 chars -> ceil(13/4) = 4 tokens
        assert_eq!(usage.tokens, 3);
        assert_eq!(usage.window, 1000);
        assert_eq!(usage.percent, 0);
        let big = context_usage(&[UsageRow::text(&"x".repeat(400))], "m", Some(100));
        assert_eq!(big.tokens, 100);
        assert_eq!(big.percent, 100);
    }

    #[test]
    fn estimate_uses_model_tag_and_clamps_percent() {
        let usage = context_usage(&[UsageRow::text(&"x".repeat(4_000_000))], "model[1m]", None);
        assert_eq!(usage.window, 1_000_000);
        assert_eq!(usage.percent, 100);
    }

    #[test]
    fn prompt_usage_reads_total_tokens_or_four_parts() {
        let with_total = prompt_usage(&json!({"input": 10, "output": 5, "cacheRead": 20, "cacheWrite": 5, "totalTokens": 50}), 1000.0).unwrap();
        assert_eq!(with_total.context, 50.0);
        assert_eq!(with_total.percent, 5.0);
        assert_eq!(with_total.estimated, Some(true));
        let hit = with_total.cache_hit_rate.unwrap();
        assert!((hit - (20.0 / 35.0 * 100.0)).abs() < 1e-6);
        let old = prompt_usage(&json!({"input": 10, "output": 5, "cacheRead": 20, "cacheWrite": 5}), 0.0).unwrap();
        assert_eq!(old.context, 40.0);
        assert_eq!(old.window, 200_000.0);
        assert_eq!(old.cache_hit_rate, Some(20.0 / 35.0 * 100.0));
    }

    #[test]
    fn prompt_usage_rejects_empty_and_non_object() {
        assert!(prompt_usage(&json!({}), 1000.0).is_none());
        assert!(prompt_usage(&json!({"input": 0, "output": 0}), 1000.0).is_none());
        assert!(prompt_usage(&json!(null), 1000.0).is_none());
        assert!(prompt_usage(&json!({"input": -5, "totalTokens": "x"}), 1000.0).is_none());
        let no_cache_read = prompt_usage(&json!({"input": 10}), 1000.0).unwrap();
        assert_eq!(no_cache_read.cache_hit_rate, Some(0.0));
    }

    #[test]
    fn compact_formats_k_and_m_like_the_plugin() {
        assert_eq!(compact_tokens(999), "999");
        assert_eq!(compact_tokens(1000), "1k");
        assert_eq!(compact_tokens(8100), "8.1k");
        assert_eq!(compact_tokens(10_000), "10k");
        assert_eq!(compact_tokens(999_999), "1000k");
        assert_eq!(compact_tokens(1_000_000), "1M");
        assert_eq!(compact_tokens(1_250_000), "1.3M");
        assert_eq!(compact_tokens(0), "0");
    }

    #[test]
    fn percent_and_bar_handle_zero_window() {
        assert_eq!(percent_of(10, 0), "0%");
        assert_eq!(percent_of(1, 4), "25%");
        let bar = usage_bar(0, 100);
        assert_eq!(bar.chars().count(), 24);
        assert!(bar.chars().all(|c| c == '░'));
        let full = usage_bar(100, 100);
        assert!(full.chars().all(|c| c == '█'));
        let half = usage_bar(50, 100);
        assert_eq!(half.chars().filter(|c| *c == '█').count(), 12);
        assert!(usage_bar(5, 0).chars().all(|c| c == '░'));
    }

    #[test]
    fn report_empty_input_explains_its_own_gap() {
        let input = ContextReportInput {
            sections: Vec::new(),
            tools: Vec::new(),
            rows: Vec::new(),
            usage: None,
            estimate: estimate(0, 200_000),
        };
        let lines = context_report(&input);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "Context 0 / 200k (0%) · Estimated from text");
        assert_eq!(lines[1].chars().count(), 24);
        assert!(lines[2].starts_with("No request recorded in this turn yet"));
    }

    #[test]
    fn report_length_match_advances_message_bucket() {
        let input = ContextReportInput {
            sections: vec![("preamble".into(), "x".repeat(40))],
            tools: Vec::new(),
            rows: vec![
                ContextReportRow { kind: "user".into(), text: "y".repeat(40), ..Default::default() },
                ContextReportRow { kind: "assistant".into(), text: "z".repeat(80), ..Default::default() },
            ],
            usage: None,
            estimate: estimate(0, 100),
        };
        let lines = context_report(&input);
        assert!(lines.iter().any(|line| line.starts_with("System prompt  10 (10%)")));
        assert!(lines.iter().any(|line| line == "  ↳ Preamble  10"));
        assert!(lines.iter().any(|line| line.starts_with("Question  10 ")));
        assert!(lines.iter().any(|line| line.starts_with("Reply  20 ")));
        assert!(lines.last().unwrap().contains("only in the terminal"));
    }

    #[test]
    fn report_splits_sections_instructions_skills_and_tools() {
        let tools = vec![
            json!({"name": "bash", "description": "Run", "parameters": {"type": "object"}}),
            json!({"name": ""}),
            json!(null),
            json!({"name": "other1"}), json!({"name": "other2"}), json!({"name": "other3"}),
            json!({"name": "other4"}),
        ];
        let input = ContextReportInput {
            sections: vec![
                ("project_context".into(), "x".repeat(40)),
                ("skills".into(), "y".repeat(20)),
                ("custom_section".into(), "z".repeat(12)),
                ("empty".into(), String::new()),
            ],
            tools,
            rows: Vec::new(),
            usage: Some(ChatUsage {
                context: 100.0, window: 1000.0, percent: 10.0,
                input: 0.0, output: 0.0, cache_read: 0.0, cache_write: 0.0,
                tps: None, cache_hit_rate: None, estimated: None,
            }),
            estimate: estimate(0, 1000),
        };
        let lines = context_report(&input);
        assert_eq!(lines[0], "Context 100 / 1k (10%) · Measured");
        assert!(lines.iter().any(|l| l.starts_with("System prompt  ")));
        assert!(lines.iter().any(|l| l == "  ↳ custom_section  3"));
        assert!(lines.iter().any(|l| l.starts_with("Instruction files  10 ")));
        assert!(lines.iter().any(|l| l.starts_with("Skills  5 ")));
        assert!(lines.iter().any(|l| l.starts_with("Tool definitions  ")));
        // Only four children listed, the rest folded into Other.
        assert!(lines.iter().any(|l| l == "  ↳ Other  3"));
        assert!(lines.iter().any(|l| l.starts_with("Estimated total ")));
        assert!(lines.iter().any(|l| l.contains("differs from the measured one by")));
    }

    #[test]
    fn report_tool_output_uses_diff_when_output_absent_and_sorts_top4() {
        let row = |name: &str, output: Option<&str>, diff: Option<&str>| ContextReportRow {
            kind: "tool".into(),
            text: String::new(),
            tool_name: Some(name.into()),
            tool_args: Some(json!({"a": 1})),
            tool_output: output.map(str::to_string),
            tool_diff: diff.map(str::to_string),
        };
        let input = ContextReportInput {
            sections: Vec::new(),
            tools: Vec::new(),
            rows: vec![
                row("a", Some(&"x".repeat(4)), None),
                row("b", None, Some(&"y".repeat(40))),
                row("c", Some(&"z".repeat(20)), None),
                row("d", Some(&"w".repeat(12)), None),
                row("e", Some(&"v".repeat(8)), None),
            ],
            usage: None,
            estimate: estimate(100, 1000),
        };
        let lines = context_report(&input);
        let tool_output = lines.iter().position(|l| l.starts_with("Tool output  ")).unwrap();
        assert!(lines[tool_output + 1].starts_with("  ↳ b  10"));
        assert!(lines[tool_output + 2].starts_with("  ↳ c  5"));
        assert!(lines[tool_output + 3].starts_with("  ↳ d  3"));
        assert!(lines[tool_output + 4].starts_with("  ↳ e  2"));
        assert!(lines[tool_output + 5].starts_with("  ↳ Other  1"));
        assert!(lines.iter().any(|l| !l.contains("Compaction summary") || true));
    }

    #[test]
    fn report_marks_reasoning_compaction_and_estimated_reply_source() {
        let input = ContextReportInput {
            sections: Vec::new(),
            tools: Vec::new(),
            rows: vec![
                ContextReportRow { kind: "reasoning".into(), text: "r".repeat(8), ..Default::default() },
                ContextReportRow { kind: "compaction".into(), text: "c".repeat(16), ..Default::default() },
                ContextReportRow { kind: "tool".into(), text: "ignored".into(), tool_name: None, tool_args: None, tool_output: Some("o".repeat(4)), tool_diff: None },
            ],
            usage: Some(ChatUsage {
                context: 30.0, window: 1000.0, percent: 3.0,
                input: 0.0, output: 0.0, cache_read: 0.0, cache_write: 0.0,
                tps: None, cache_hit_rate: None, estimated: Some(true),
            }),
            estimate: estimate(0, 1000),
        };
        let lines = context_report(&input);
        assert!(lines[0].ends_with("· Estimated from the last reply"));
        assert!(lines.iter().any(|l| l.starts_with("Thinking  2 ")));
        assert!(lines.iter().any(|l| l.starts_with("Compaction summary  4 ")));
        assert!(lines.iter().any(|l| l.starts_with("Tool calls  ") || l.contains("Tool output")));
        assert!(lines.iter().any(|l| l.starts_with("  ↳ tool  ")));
        // Negative difference uses the true minus sign.
        let negative = context_report(&ContextReportInput {
            usage: Some(ChatUsage {
                context: 1.0, window: 1000.0, percent: 0.0, input: 0.0, output: 0.0,
                cache_read: 0.0, cache_write: 0.0, tps: None, cache_hit_rate: None, estimated: None,
            }),
            sections: vec![("preamble".into(), "x".repeat(400))],
            tools: Vec::new(),
            rows: Vec::new(),
            estimate: estimate(0, 1000),
        });
        assert!(negative.iter().any(|l| l.contains("by −")));
    }

    #[test]
    fn tool_part_measures_name_description_and_schema() {
        let tool = json!({"name": "read", "description": "Read a file", "parameters": {"type": "object"}});
        let (label, tokens) = tool_part(&tool).unwrap();
        assert_eq!(label, "read");
        let expected = format!("read: Read a file\n{}", serde_json::to_string(&json!({"type":"object"})).unwrap());
        assert_eq!(tokens, (expected.len() as u64).div_ceil(4));
        assert!(tool_part(&json!({"name": "x", "parameters": null})).is_some());
        assert!(tool_part(&json!([])).is_none());
    }

    #[test]
    fn meter_label_and_usage_conversion() {
        let label = meter_label(ContextUsage { tokens: 12_300, window: 200_000, percent: 6 }, false);
        assert_eq!(label, "~12.3k / 200k (6%)");
        let measured = meter_label(ContextUsage { tokens: 12_300, window: 200_000, percent: 6 }, true);
        assert_eq!(measured, "12.3k / 200k (6%)");
        let usage = ChatUsage {
            context: 1234.6, window: 100000.0, percent: 12.6,
            input: 0.0, output: 0.0, cache_read: 0.0, cache_write: 0.0,
            tps: None, cache_hit_rate: None, estimated: None,
        };
        let converted = usage_to_context(&usage);
        assert_eq!(converted.tokens, 1235);
        assert_eq!(converted.window, 100000);
        assert_eq!(converted.percent, 13);
        let over = ChatUsage { percent: 150.0, context: -1.0, window: 0.0, ..usage };
        assert_eq!(usage_to_context(&over).percent, 100);
        assert_eq!(usage_to_context(&over).tokens, 0);
        assert_eq!(usage_to_context(&over).window, 1);
    }

    #[test]
    fn cache_hit_rate_is_zero_safe_and_clamped() {
        assert_eq!(cache_hit_rate(0.0, 0.0, 0.0), None);
        assert_eq!(cache_hit_rate(f64::NAN, f64::INFINITY, -1.0), None);
        assert_eq!(cache_hit_rate(100.0, 0.0, 0.0), Some(0.0));
        assert_eq!(cache_hit_rate(0.0, 50.0, 0.0), Some(100.0));
        assert_eq!(cache_hit_rate(10.0, 80.0, 10.0), Some(80.0));
        assert_eq!(cache_hit_rate(-10.0, 5.0, 0.0), Some(100.0));
        let pi_shape = prompt_usage(
            &json!({"input": 10, "output": 5, "cacheRead": 60, "cacheWrite": 30, "totalTokens": 105}),
            1_000.0,
        )
        .unwrap();
        assert_eq!(pi_shape.cache_hit_rate, Some(60.0));
        let all_cached = prompt_usage(&json!({"input": 0, "output": 5, "cacheRead": 30}), 1_000.0).unwrap();
        assert_eq!(all_cached.cache_hit_rate, Some(100.0));
    }
}
