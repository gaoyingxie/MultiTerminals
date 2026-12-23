//! Observability formatting + transcript search grouping + GC summary text.
//! Ported from `observability-model.ts` and `format.ts`.

use mt_plugin_bots::observability::{
    BotAttachmentsGcResult, BotObservabilitySummary, BotObservabilityTotals,
    BotTranscriptSearchHit,
};

pub fn format_cost_usd(cost_usd: f64) -> String {
    if !cost_usd.is_finite() || cost_usd <= 0.0 {
        return "$0.00".to_string();
    }
    if cost_usd < 0.01 {
        format!("${cost_usd:.4}")
    } else {
        format!("${cost_usd:.2}")
    }
}

pub fn format_success_rate(rate: f64, runs_count: Option<usize>) -> String {
    if runs_count.is_some_and(|n| n == 0) {
        return "—".to_string();
    }
    if !rate.is_finite() || rate < 0.0 {
        return "—".to_string();
    }
    let pct = (rate * 100.0).clamp(0.0, 100.0);
    let rounded = (pct * 10.0).round() / 10.0;
    if (rounded - rounded.round()).abs() < f64::EPSILON {
        format!("{}%", rounded.round() as i64)
    } else {
        format!("{rounded:.1}%")
    }
}

pub fn format_observability_duration(ms: u64) -> String {
    if ms == 0 {
        return "—".to_string();
    }
    if ms < 1_000 {
        return format!("{ms}ms");
    }
    let total_sec = ms as f64 / 1000.0;
    if total_sec < 60.0 {
        return format!("{total_sec:.1}s");
    }
    let mins = (total_sec / 60.0).floor() as u64;
    let rem_sec = (total_sec % 60.0).round() as u64;
    format!("{mins}m {rem_sec}s")
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let kb = bytes as f64 / 1024.0;
    if kb < 1024.0 {
        return if kb >= 100.0 {
            format!("{kb:.0} KB")
        } else {
            format!("{kb:.1} KB")
        };
    }
    let mb = kb / 1024.0;
    if mb < 1024.0 {
        return if mb >= 100.0 {
            format!("{mb:.0} MB")
        } else {
            format!("{mb:.2} MB")
        };
    }
    format!("{:.2} GB", mb / 1024.0)
}

pub fn format_token_count(tokens: u64) -> String {
    if tokens == 0 {
        return "0".to_string();
    }
    if tokens < 1_000 {
        return tokens.to_string();
    }
    if tokens < 10_000 {
        return format!("{:.1}K", tokens as f64 / 1_000.0);
    }
    if tokens < 1_000_000 {
        return format!("{:.0}K", (tokens as f64 / 1_000.0).round());
    }
    format!("{:.2}M", tokens as f64 / 1_000_000.0)
}

pub fn select_observability_totals(
    summary: &BotObservabilitySummary,
    window_days: u32,
) -> BotObservabilityTotals {
    if window_days == 7 {
        summary.window_7d.clone()
    } else {
        summary.window_30d.clone()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BotTranscriptSearchGroup {
    pub key: String,
    pub source: String,
    pub label: String,
    pub bot_id: Option<String>,
    pub bot_name: Option<String>,
    pub group_id: Option<String>,
    pub group_name: Option<String>,
    pub run_id: Option<String>,
    pub automation_id: Option<String>,
    pub latest_timestamp: u64,
    pub hits: Vec<BotTranscriptSearchHit>,
}

pub fn group_search_hits(hits: &[BotTranscriptSearchHit]) -> Vec<BotTranscriptSearchGroup> {
    let mut groups: Vec<BotTranscriptSearchGroup> = Vec::new();
    for hit in hits {
        let is_group = hit.source == "group";
        let key = if is_group {
            format!("group:{}", hit.group_id.as_deref().unwrap_or("unknown"))
        } else {
            format!(
                "run:{}:{}",
                hit.bot_id.as_deref().unwrap_or("unknown"),
                hit.run_id.as_deref().unwrap_or("unknown")
            )
        };
        if let Some(existing) = groups.iter_mut().find(|g| g.key == key) {
            if hit.timestamp > existing.latest_timestamp {
                existing.latest_timestamp = hit.timestamp;
            }
            existing.hits.push(hit.clone());
            continue;
        }
        let label = if is_group {
            hit.group_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| hit.group_id.clone())
                .unwrap_or_else(|| "Group chat".to_string())
        } else {
            let bot = hit
                .bot_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| hit.bot_id.clone())
                .unwrap_or_else(|| "Bot".to_string());
            let run = hit.run_id.clone().unwrap_or_else(|| "run".to_string());
            format!("{bot} · {run}")
        };
        groups.push(BotTranscriptSearchGroup {
            key,
            source: hit.source.clone(),
            label,
            bot_id: hit.bot_id.clone(),
            bot_name: hit.bot_name.clone(),
            group_id: hit.group_id.clone(),
            group_name: hit.group_name.clone(),
            run_id: hit.run_id.clone(),
            automation_id: hit.automation_id.clone(),
            latest_timestamp: hit.timestamp,
            hits: vec![hit.clone()],
        });
    }
    groups
}

pub fn format_gc_summary_text(result: &BotAttachmentsGcResult) -> String {
    let scanned = result.scanned_count;
    let referenced = result.referenced_count;
    let grace = result.grace_protected_count;
    if result.dry_run {
        if result.orphan_count == 0 {
            return format!(
                "Scanned {scanned} file{} ({referenced} referenced, {grace} <24h protected). No cleanable orphans found.",
                if scanned == 1 { "" } else { "s" }
            );
        }
        return format!(
            "Dry run: {} orphan file{} ({}) ready to clean out of {scanned} scanned ({referenced} referenced, {grace} <24h protected).",
            result.orphan_count,
            if result.orphan_count == 1 { "" } else { "s" },
            format_bytes(result.orphan_bytes)
        );
    }
    if result.deleted_count == 0 {
        return format!(
            "No orphan files older than 24h were removed ({scanned} scanned, {referenced} referenced, {grace} <24h protected)."
        );
    }
    format!(
        "Cleaned {} orphan file{} ({} freed). Kept {referenced} referenced and {grace} <24h files.",
        result.deleted_count,
        if result.deleted_count == 1 { "" } else { "s" },
        format_bytes(result.deleted_bytes)
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetPart {
    pub text: String,
    pub r#match: bool,
}

pub fn build_snippet_parts(snippet: &str, query: &str) -> Vec<SnippetPart> {
    let trimmed = query.trim();
    if trimmed.is_empty() || snippet.is_empty() {
        return vec![SnippetPart {
            text: snippet.to_string(),
            r#match: false,
        }];
    }
    let lower_snippet = snippet.to_lowercase();
    let lower_query = trimmed.to_lowercase();
    // ASCII-lowercase keeps byte offsets aligned for the common case.
    let (haystack, needle) = if lower_snippet.len() == snippet.len() && lower_query.len() == trimmed.len() {
        (lower_snippet.as_str(), lower_query.as_str())
    } else {
        return vec![SnippetPart {
            text: snippet.to_string(),
            r#match: false,
        }];
    };
    let mut parts = Vec::new();
    let mut cursor = 0usize;
    while cursor < snippet.len() {
        let Some(rel) = haystack[cursor..].find(needle) else {
            parts.push(SnippetPart {
                text: snippet[cursor..].to_string(),
                r#match: false,
            });
            break;
        };
        let idx = cursor + rel;
        if idx > cursor {
            parts.push(SnippetPart {
                text: snippet[cursor..idx].to_string(),
                r#match: false,
            });
        }
        parts.push(SnippetPart {
            text: snippet[idx..idx + trimmed.len()].to_string(),
            r#match: true,
        });
        cursor = idx + trimmed.len();
    }
    if parts.is_empty() {
        parts.push(SnippetPart {
            text: snippet.to_string(),
            r#match: false,
        });
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_tokens_costs_durations_bytes_and_rates() {
        assert_eq!(format_token_count(0), "0");
        assert_eq!(format_token_count(840), "840");
        assert_eq!(format_token_count(1_450), "1.4K");
        assert_eq!(format_token_count(25_400), "25K");
        assert_eq!(format_token_count(1_250_000), "1.25M");
        assert_eq!(format_cost_usd(0.0), "$0.00");
        assert_eq!(format_cost_usd(0.0042), "$0.0042");
        assert_eq!(format_cost_usd(1.5), "$1.50");
        assert_eq!(format_success_rate(0.0, Some(0)), "—");
        assert_eq!(format_success_rate(1.0, Some(3)), "100%");
        assert_eq!(format_success_rate(0.875, Some(8)), "87.5%");
        assert_eq!(format_observability_duration(0), "—");
        assert_eq!(format_observability_duration(450), "450ms");
        assert_eq!(format_observability_duration(12_400), "12.4s");
        assert_eq!(format_observability_duration(135_000), "2m 15s");
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(840), "840 B");
        assert_eq!(format_bytes(1_536), "1.5 KB");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.00 MB");
        assert_eq!(format_bytes(2_147_483_648), "2.00 GB");
    }

    #[test]
    fn groups_transcript_hits_by_run_or_group_and_keeps_order() {
        let hit = |source: &str, bot: Option<&str>, group: Option<&str>, run: Option<&str>, ts: u64| {
            BotTranscriptSearchHit {
                source: source.into(),
                bot_id: bot.map(str::to_string),
                bot_name: Some("Reviewer".into()),
                group_id: group.map(str::to_string),
                group_name: group.map(|_| "Release Squad".to_string()),
                run_id: run.map(str::to_string),
                automation_id: None,
                role: "assistant".into(),
                timestamp: ts,
                line_index: 0,
                snippet: "snippet".into(),
            }
        };
        let hits = vec![
            hit("group", Some("bot_a"), Some("grp_1"), None, 300),
            hit("run", Some("bot_a"), None, Some("run_1"), 200),
            hit("run", Some("bot_a"), None, Some("run_1"), 210),
        ];
        let grouped = group_search_hits(&hits);
        assert_eq!(grouped.len(), 2);
        assert_eq!(grouped[0].key, "group:grp_1");
        assert_eq!(grouped[0].label, "Release Squad");
        assert_eq!(grouped[1].key, "run:bot_a:run_1");
        assert_eq!(grouped[1].label, "Reviewer · run_1");
        assert_eq!(grouped[1].latest_timestamp, 210);
        assert_eq!(grouped[1].hits.len(), 2);
    }

    #[test]
    fn snippet_parts_highlight_case_insensitive_matches() {
        assert_eq!(
            build_snippet_parts("Check DEPLOYMENT status", "deployment"),
            vec![
                SnippetPart { text: "Check ".into(), r#match: false },
                SnippetPart { text: "DEPLOYMENT".into(), r#match: true },
                SnippetPart { text: " status".into(), r#match: false },
            ]
        );
        assert_eq!(
            build_snippet_parts("plain", "  "),
            vec![SnippetPart { text: "plain".into(), r#match: false }]
        );
    }

    #[test]
    fn gc_summary_matches_dry_run_and_live_text() {
        let mut result = BotAttachmentsGcResult {
            dry_run: true,
            root_path: "C:/data/chat-attachments".into(),
            scanned_count: 4,
            referenced_count: 3,
            grace_protected_count: 1,
            orphan_count: 0,
            orphan_bytes: 0,
            deleted_count: 0,
            deleted_bytes: 0,
            orphans_sample: vec![],
        };
        assert!(format_gc_summary_text(&result).contains("No cleanable orphans found"));
        result.orphan_count = 2;
        result.orphan_bytes = 2048;
        assert!(format_gc_summary_text(&result).contains("Dry run: 2 orphan files (2.0 KB)"));
        result.dry_run = false;
        result.deleted_count = 2;
        result.deleted_bytes = 2048;
        assert!(format_gc_summary_text(&result).contains("Cleaned 2 orphan files (2.0 KB freed)"));
    }

    #[test]
    fn selects_seven_or_thirty_day_totals() {
        let totals = |days: u32, runs: usize| BotObservabilityTotals {
            days,
            runs_count: runs,
            succeeded_count: runs,
            failed_count: 0,
            cancelled_count: 0,
            running_count: 0,
            success_rate: 1.0,
            input_tokens: 0,
            output_tokens: 0,
            cache_tokens: 0,
            total_tokens: 0,
            cost_usd: 0.0,
        };
        let summary = BotObservabilitySummary {
            days: 30,
            generated_at: 0,
            capped_at: 500,
            runs_count: 10,
            succeeded_count: 8,
            failed_count: 2,
            cancelled_count: 0,
            running_count: 0,
            success_rate: 0.8,
            input_tokens: 0,
            output_tokens: 0,
            cache_tokens: 0,
            total_tokens: 0,
            cost_usd: 0.0,
            per_bot: vec![],
            window_7d: totals(7, 4),
            window_30d: totals(30, 10),
        };
        assert_eq!(select_observability_totals(&summary, 7).runs_count, 4);
        assert_eq!(select_observability_totals(&summary, 30).runs_count, 10);
    }
}
