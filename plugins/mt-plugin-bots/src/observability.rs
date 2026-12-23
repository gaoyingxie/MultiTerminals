//! Bot Observability: run cost & success rollups, cross-run & cross-group
//! transcript search, and orphan `chat-attachments` garbage collection.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::transcript::{transcript_path, BotRunTranscriptLine, MAX_TRANSCRIPT_BYTES};
use super::types::{BotAccentColor, BotAutomationRun, BotAutomationRunStatus, BotItem, BotRecord};

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const DEFAULT_SUMMARY_DAYS: u32 = 30;
const MAX_SUMMARY_DAYS: u32 = 365;
const MAX_SUMMARY_RUNS: usize = 500;

pub const DEFAULT_SEARCH_LIMIT: usize = 50;
pub const MAX_SEARCH_LIMIT: usize = 200;
pub const MAX_SEARCH_FILES_PER_KIND: usize = 200;
pub const MAX_SEARCH_LINES_PER_FILE: usize = 5_000;
pub const MAX_SEARCH_FILE_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_SEARCH_LINE_BYTES: usize = 64 * 1024;

const GC_GRACE_WINDOW_MS: u64 = DAY_MS;
const GC_MAX_WALK_DEPTH: usize = 4;
const GC_ORPHANS_SAMPLE_LIMIT: usize = 25;
const MAX_REF_SCAN_FILE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotObservabilityTotals {
    pub days: u32,
    pub runs_count: usize,
    pub succeeded_count: usize,
    pub failed_count: usize,
    pub cancelled_count: usize,
    pub running_count: usize,
    pub success_rate: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotObservabilityBotRow {
    pub bot_id: String,
    pub bot_name: String,
    pub accent_color: String,
    pub runs: usize,
    pub succeeded_count: usize,
    pub failed_count: usize,
    pub cancelled_count: usize,
    pub running_count: usize,
    pub success_rate: f64,
    pub cost_usd: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_tokens: u64,
    pub total_tokens: u64,
    pub avg_duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotObservabilitySummary {
    pub days: u32,
    pub generated_at: u64,
    pub capped_at: usize,
    pub runs_count: usize,
    pub succeeded_count: usize,
    pub failed_count: usize,
    pub cancelled_count: usize,
    pub running_count: usize,
    pub success_rate: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub per_bot: Vec<BotObservabilityBotRow>,
    pub window_7d: BotObservabilityTotals,
    pub window_30d: BotObservabilityTotals,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTranscriptSearchHit {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub bot_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub group_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub automation_id: Option<String>,
    pub role: String,
    pub timestamp: u64,
    pub line_index: usize,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTranscriptSearchResponse {
    pub query: String,
    pub total_matches: usize,
    pub truncated: bool,
    pub hits: Vec<BotTranscriptSearchHit>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotAttachmentOrphanSample {
    pub relative_path: String,
    pub bytes: u64,
    pub modified_at: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotAttachmentsGcResult {
    pub dry_run: bool,
    pub root_path: String,
    pub scanned_count: usize,
    pub referenced_count: usize,
    pub grace_protected_count: usize,
    pub orphan_count: usize,
    pub orphan_bytes: u64,
    pub deleted_count: usize,
    pub deleted_bytes: u64,
    pub orphans_sample: Vec<BotAttachmentOrphanSample>,
}

/// Shared bounded JSONL line iterator enforcing max bytes, max lines, and max line length.
/// Callback returns `false` to stop early (e.g. search hit cap reached).
fn for_each_bounded_line(path: &Path, max_bytes: u64, mut f: impl FnMut(usize, &str) -> bool) {
    let Ok(file) = File::open(path) else { return };
    let mut reader = BufReader::new(file.take(max_bytes));
    let mut buf = Vec::with_capacity(512);
    for idx in 0..MAX_SEARCH_LINES_PER_FILE {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if buf.len() > MAX_SEARCH_LINE_BYTES { continue; }
        let Ok(raw) = std::str::from_utf8(&buf) else { continue };
        let trimmed = raw.trim();
        if trimmed.is_empty() { continue; }
        if !f(idx, trimmed) { break; }
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct RunUsageAccum {
    input_tokens: u64, output_tokens: u64, cache_tokens: u64, cost_usd: f64, saw_usage: bool,
}

impl RunUsageAccum {
    fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens).saturating_add(self.cache_tokens)
    }

    fn add_assign(&mut self, other: RunUsageAccum) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_tokens = self.cache_tokens.saturating_add(other.cache_tokens);
        if other.cost_usd.is_finite() && other.cost_usd > 0.0 { self.cost_usd += other.cost_usd; }
        self.saw_usage |= other.saw_usage;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NormalizedRunOutcome { Succeeded, Failed, Cancelled, Running }

fn classify_run(run: &BotAutomationRun) -> NormalizedRunOutcome {
    if run.extra.get("originalStatus").and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("cancelled") || s.eq_ignore_ascii_case("canceled"))
    {
        return NormalizedRunOutcome::Cancelled;
    }
    match run.status {
        BotAutomationRunStatus::Completed | BotAutomationRunStatus::Quiet => NormalizedRunOutcome::Succeeded,
        BotAutomationRunStatus::Failed => NormalizedRunOutcome::Failed,
        BotAutomationRunStatus::Skipped => NormalizedRunOutcome::Cancelled,
        BotAutomationRunStatus::Running => NormalizedRunOutcome::Running,
    }
}

fn json_u64_any(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> u64 {
    keys.iter().find_map(|k| obj.get(*k).and_then(Value::as_u64)).unwrap_or(0)
}

fn json_f64_any(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| obj.get(*k).and_then(Value::as_f64).filter(|v| v.is_finite() && *v >= 0.0))
}

fn extract_usage_from_object(obj: &serde_json::Map<String, Value>) -> RunUsageAccum {
    let input_tokens = json_u64_any(obj, &["inputTokens", "input_tokens"]);
    let output_tokens = json_u64_any(obj, &["outputTokens", "output_tokens"]);
    let cache_tokens = json_u64_any(obj, &["cacheTokens", "cache_tokens"])
        .saturating_add(json_u64_any(obj, &["cacheReadTokens", "cache_read_tokens", "cacheReadInputTokens", "cache_read_input_tokens", "cacheRead", "cachedInputTokens"]))
        .saturating_add(json_u64_any(obj, &["cacheWriteTokens", "cache_write_tokens", "cacheWriteInputTokens", "cache_creation_input_tokens", "cacheWrite"]));
    let cost = json_f64_any(obj, &["costUsd", "cost_usd", "totalCostUsd", "total_cost_usd"]);
    RunUsageAccum {
        input_tokens, output_tokens, cache_tokens,
        cost_usd: cost.unwrap_or(0.0),
        saw_usage: input_tokens > 0 || output_tokens > 0 || cache_tokens > 0 || cost.is_some(),
    }
}

fn read_run_transcript_usage(path: &Path) -> RunUsageAccum {
    let mut accum = RunUsageAccum::default();
    for_each_bounded_line(path, (MAX_TRANSCRIPT_BYTES as u64).saturating_mul(2), |_, trimmed| {
        if trimmed.contains("\"usage\"") {
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) {
                if obj.get("kind").and_then(Value::as_str) == Some("usage") {
                    accum.add_assign(extract_usage_from_object(&obj));
                }
            }
        }
        true
    });
    accum
}

fn load_standalone_runs_json(bots_dir: &Path) -> Vec<BotAutomationRun> {
    let Ok(raw) = fs::read_to_string(bots_dir.join("runs.json")) else { return Vec::new() };
    let Ok(val) = serde_json::from_str::<Value>(raw.strip_prefix('\u{feff}').unwrap_or(&raw)) else { return Vec::new() };
    let Some(arr) = val.as_array().or_else(|| val.get("runs").and_then(Value::as_array)) else { return Vec::new() };
    let mut out = Vec::new();
    for item in arr {
        let mut norm = item.clone();
        if let Some(obj) = norm.as_object_mut() {
            if let Some(st) = obj.get("status").and_then(Value::as_str).map(str::to_string) {
                if st.eq_ignore_ascii_case("cancelled") || st.eq_ignore_ascii_case("canceled") {
                    obj.insert("status".into(), Value::String("skipped".into()));
                    obj.insert("originalStatus".into(), Value::String(st));
                }
            }
        }
        if let Ok(run) = serde_json::from_value::<BotAutomationRun>(norm) {
            if !run.id.is_empty() && !run.bot_id.is_empty() { out.push(run); }
        }
    }
    out
}

fn resolve_run_usage(run: &BotAutomationRun, bots_by_id: &HashMap<&str, &BotRecord>, bots_dir: &Path) -> RunUsageAccum {
    let try_dir = |dir: &Path| {
        transcript_path(dir, &run.id).ok().filter(|p| p.is_file()).map(|p| read_run_transcript_usage(&p)).unwrap_or_default()
    };
    let mut u = bots_by_id.get(run.bot_id.as_str()).map(|b| try_dir(Path::new(&b.home_path))).unwrap_or_default();
    if !u.saw_usage { u = try_dir(bots_dir); }
    if u.saw_usage { return u; }
    run.extra.get("usage").and_then(Value::as_object).map(extract_usage_from_object).unwrap_or_default()
}

fn compute_window_totals(days: u32, runs: &[(&BotAutomationRun, RunUsageAccum)], cutoff_ms: u64) -> BotObservabilityTotals {
    let (mut runs_count, mut succeeded_count, mut failed_count, mut cancelled_count, mut running_count) = (0, 0, 0, 0, 0);
    let mut usage = RunUsageAccum::default();
    for (run, ru) in runs {
        if run.started_at < cutoff_ms { continue; }
        runs_count += 1;
        match classify_run(run) {
            NormalizedRunOutcome::Succeeded => succeeded_count += 1,
            NormalizedRunOutcome::Failed => failed_count += 1,
            NormalizedRunOutcome::Cancelled => cancelled_count += 1,
            NormalizedRunOutcome::Running => running_count += 1,
        }
        usage.add_assign(*ru);
    }
    let finished = succeeded_count + failed_count + cancelled_count;
    BotObservabilityTotals {
        days, runs_count, succeeded_count, failed_count, cancelled_count, running_count,
        success_rate: if finished == 0 { 0.0 } else { succeeded_count as f64 / finished as f64 },
        input_tokens: usage.input_tokens, output_tokens: usage.output_tokens,
        cache_tokens: usage.cache_tokens, total_tokens: usage.total_tokens(), cost_usd: usage.cost_usd,
    }
}

pub fn summarize_observability(
    data_dir: &Path,
    bots: &[BotRecord],
    runs: &[BotAutomationRun],
    days: Option<u32>,
    now_ms: u64,
) -> BotObservabilitySummary {
    let requested_days = days.unwrap_or(DEFAULT_SUMMARY_DAYS).clamp(1, MAX_SUMMARY_DAYS);
    let bots_dir = data_dir.join("bots");
    let mut merged: HashMap<String, BotAutomationRun> = load_standalone_runs_json(&bots_dir)
        .into_iter().map(|r| (r.id.clone(), r)).collect();
    for r in runs { merged.insert(r.id.clone(), r.clone()); }
    let mut all_runs: Vec<_> = merged.into_values().collect();
    all_runs.sort_by(|a, b| b.started_at.cmp(&a.started_at).then_with(|| a.id.cmp(&b.id)));
    all_runs.truncate(MAX_SUMMARY_RUNS);

    let bots_by_id: HashMap<&str, &BotRecord> = bots.iter().map(|b| (b.id.as_str(), b)).collect();
    let max_cutoff = now_ms.saturating_sub(u64::from(requested_days.max(30)).saturating_mul(DAY_MS));
    let enriched: Vec<(&BotAutomationRun, RunUsageAccum)> = all_runs.iter()
        .filter(|r| r.started_at >= max_cutoff)
        .map(|r| (r, resolve_run_usage(r, &bots_by_id, &bots_dir)))
        .collect();

    let cutoff_req = now_ms.saturating_sub(u64::from(requested_days).saturating_mul(DAY_MS));
    let req_totals = compute_window_totals(requested_days, &enriched, cutoff_req);
    let window_7d = compute_window_totals(7, &enriched, now_ms.saturating_sub(7 * DAY_MS));
    let window_30d = compute_window_totals(30, &enriched, now_ms.saturating_sub(30 * DAY_MS));

    struct PerBot {
        bot_id: String, bot_name: String, accent_color: String,
        runs: usize, succ: usize, fail: usize, canc: usize, running: usize,
        dur_sum: u128, dur_cnt: u64, usage: RunUsageAccum,
    }
    let mut map: HashMap<String, PerBot> = HashMap::new();
    for (run, ru) in &enriched {
        if run.started_at < cutoff_req { continue; }
        let e = map.entry(run.bot_id.clone()).or_insert_with(|| {
            let meta = bots_by_id.get(run.bot_id.as_str());
            PerBot {
                bot_id: run.bot_id.clone(),
                bot_name: meta.map(|b| b.name.clone()).unwrap_or_else(|| run.bot_id.clone()),
                accent_color: meta.map(|b| bot_accent_color_str(b.accent_color)).unwrap_or("blue").into(),
                runs: 0, succ: 0, fail: 0, canc: 0, running: 0, dur_sum: 0, dur_cnt: 0, usage: RunUsageAccum::default(),
            }
        });
        e.runs += 1;
        match classify_run(run) {
            NormalizedRunOutcome::Succeeded => { e.succ += 1; e.dur_sum += u128::from(run.duration_ms); e.dur_cnt += 1; }
            NormalizedRunOutcome::Failed => { e.fail += 1; e.dur_sum += u128::from(run.duration_ms); e.dur_cnt += 1; }
            NormalizedRunOutcome::Cancelled => e.canc += 1,
            NormalizedRunOutcome::Running => e.running += 1,
        }
        e.usage.add_assign(*ru);
    }
    let mut per_bot: Vec<BotObservabilityBotRow> = map.into_values().map(|b| {
        let fin = b.succ + b.fail + b.canc;
        BotObservabilityBotRow {
            bot_id: b.bot_id, bot_name: b.bot_name, accent_color: b.accent_color,
            runs: b.runs, succeeded_count: b.succ, failed_count: b.fail,
            cancelled_count: b.canc, running_count: b.running,
            success_rate: if fin == 0 { 0.0 } else { b.succ as f64 / fin as f64 },
            cost_usd: b.usage.cost_usd, input_tokens: b.usage.input_tokens,
            output_tokens: b.usage.output_tokens, cache_tokens: b.usage.cache_tokens,
            total_tokens: b.usage.total_tokens(),
            avg_duration_ms: if b.dur_cnt == 0 { 0 } else { (b.dur_sum / u128::from(b.dur_cnt)) as u64 },
        }
    }).collect();
    per_bot.sort_by(|a, b| b.total_tokens.cmp(&a.total_tokens).then_with(|| b.runs.cmp(&a.runs)).then_with(|| a.bot_name.cmp(&b.bot_name)));

    BotObservabilitySummary {
        days: requested_days, generated_at: now_ms, capped_at: MAX_SUMMARY_RUNS,
        runs_count: req_totals.runs_count, succeeded_count: req_totals.succeeded_count,
        failed_count: req_totals.failed_count, cancelled_count: req_totals.cancelled_count,
        running_count: req_totals.running_count, success_rate: req_totals.success_rate,
        input_tokens: req_totals.input_tokens, output_tokens: req_totals.output_tokens,
        cache_tokens: req_totals.cache_tokens, total_tokens: req_totals.total_tokens,
        cost_usd: req_totals.cost_usd, per_bot, window_7d, window_30d,
    }
}

pub fn extract_snippet(text: &str, query_lower: &str) -> Option<String> {
    let normalized = text.replace(['\r', '\n', '\t'], " ");
    let lower = normalized.to_lowercase();
    let byte_idx = lower.find(query_lower)?;
    let prefix_chars = lower[..byte_idx].chars().count();
    let match_chars = query_lower.chars().count().max(1);
    let chars: Vec<char> = normalized.chars().collect();
    let total = chars.len();
    let center = prefix_chars.min(total);
    let start = center.saturating_sub(56);
    let end = center.saturating_add(match_chars).saturating_add(96).min(total);
    let mut out = String::new();
    if start > 0 { out.push('…'); }
    out.push_str(chars[start..end].iter().collect::<String>().trim());
    if end < total { out.push('…'); }
    Some(out)
}

pub fn file_mtime_ms(meta: &fs::Metadata) -> u64 { super::store::file_mtime_ms(meta) }

fn collect_jsonl_files_newest_first(dir: &Path, limit: usize) -> Vec<(PathBuf, u64)> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<_> = entries.flatten().filter_map(|e| {
        let path = e.path();
        if !e.file_type().ok()?.is_file() || !path.extension().and_then(|x| x.to_str()).is_some_and(|x| x.eq_ignore_ascii_case("jsonl")) {
            return None;
        }
        Some((path, e.metadata().map(|m| file_mtime_ms(&m)).unwrap_or(0)))
    }).collect();
    files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    files.truncate(limit);
    files
}

fn search_run_transcript_file(
    path: &Path, bot_id: &str, bot_name: &str, run_id: &str, automation_id: Option<&str>,
    query_lower: &str, max_hits: usize, hits: &mut Vec<BotTranscriptSearchHit>,
) -> bool {
    let mut truncated = false;
    for_each_bounded_line(path, MAX_SEARCH_FILE_BYTES, |line_index, trimmed| {
        if hits.len() >= max_hits { truncated = true; return false; }
        let Ok(parsed) = serde_json::from_str::<BotRunTranscriptLine>(trimmed) else { return true };
        let (role, ts, text) = match parsed {
            BotRunTranscriptLine::Prompt { ts, text } => ("user", ts, text),
            BotRunTranscriptLine::Assistant { ts, text } => ("assistant", ts, text),
            BotRunTranscriptLine::ToolCall { ts, tool, input } => (
                "tool", ts,
                match input { Some(inp) if !inp.trim().is_empty() => format!("{tool} {inp}"), _ => tool },
            ),
            BotRunTranscriptLine::PolicyDenied { ts, tool, reason } => ("policy_denied", ts, format!("{tool}: {reason}")),
            BotRunTranscriptLine::Error { ts, message } => ("error", ts, message),
            BotRunTranscriptLine::Usage { .. } | BotRunTranscriptLine::Truncated { .. } => return true,
        };
        if let Some(snippet) = extract_snippet(&text, query_lower) {
            hits.push(BotTranscriptSearchHit {
                source: "run".into(), bot_id: Some(bot_id.into()), bot_name: Some(bot_name.into()),
                group_id: None, group_name: None, run_id: Some(run_id.into()),
                automation_id: automation_id.map(str::to_string), role: role.into(),
                timestamp: ts, line_index, snippet,
            });
        }
        true
    });
    truncated
}

pub fn search_transcripts(
    bots: &[BotRecord],
    runs: &[BotAutomationRun],
    group_hits: Vec<BotTranscriptSearchHit>,
    query: &str,
    bot_id: Option<&str>,
    group_id: Option<&str>,
    limit: Option<usize>,
) -> BotTranscriptSearchResponse {
    let trimmed_query = query.trim();
    if trimmed_query.is_empty() {
        return BotTranscriptSearchResponse { query: String::new(), total_matches: 0, truncated: false, hits: Vec::new() };
    }
    let query_lower = trimmed_query.to_lowercase();
    let max_limit = limit.unwrap_or(DEFAULT_SEARCH_LIMIT).clamp(1, MAX_SEARCH_LIMIT);
    let collect_cap = max_limit.saturating_mul(3);
    let bot_filter = bot_id.map(str::trim).filter(|s| !s.is_empty());
    let group_filter = group_id.map(str::trim).filter(|s| !s.is_empty());
    let bots_by_id: HashMap<&str, &BotRecord> = bots.iter().map(|b| (b.id.as_str(), b)).collect();
    let run_auto_map: HashMap<&str, &str> = runs.iter().map(|r| (r.id.as_str(), r.automation_id.as_str())).collect();

    let (mut hits, mut truncated, mut seen_paths) = (Vec::new(), false, HashSet::new());
    if group_filter.is_none() {
        let mut run_files = Vec::new();
        for bot in bots {
            if bot_filter.is_some_and(|f| bot.id != f) { continue; }
            for (path, mtime) in collect_jsonl_files_newest_first(&Path::new(&bot.home_path).join("runs"), MAX_SEARCH_FILES_PER_KIND) {
                if seen_paths.insert(normalize_path_key(&path)) {
                    run_files.push((path, mtime, bot.id.clone(), bot.name.clone()));
                }
            }
        }
        run_files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if run_files.len() > MAX_SEARCH_FILES_PER_KIND {
            run_files.truncate(MAX_SEARCH_FILES_PER_KIND);
            truncated = true;
        }
        for (path, _, bid, bname) in run_files {
            if hits.len() >= collect_cap { truncated = true; break; }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
            if search_run_transcript_file(&path, &bid, &bname, stem, run_auto_map.get(stem).copied(), &query_lower, collect_cap, &mut hits) {
                truncated = true;
            }
        }
    }

    for mut hit in group_hits {
        if group_filter.is_some_and(|g| hit.group_id.as_deref() != Some(g))
            || bot_filter.is_some_and(|b| hit.bot_id.as_deref() != Some(b))
        { continue; }
        if hit.bot_name.is_none() {
            if let Some(bot) = hit.bot_id.as_deref().and_then(|id| bots_by_id.get(id)) {
                hit.bot_name = Some(bot.name.clone());
            }
        }
        hits.push(hit);
    }
    hits.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then_with(|| a.line_index.cmp(&b.line_index)));
    let total_matches = hits.len();
    if hits.len() > max_limit {
        hits.truncate(max_limit);
        truncated = true;
    }
    BotTranscriptSearchResponse { query: trimmed_query.to_string(), total_matches, truncated, hits }
}

fn bot_accent_color_str(color: BotAccentColor) -> &'static str {
    match color {
        BotAccentColor::Blue => "blue", BotAccentColor::Amber => "amber",
        BotAccentColor::Green => "green", BotAccentColor::Purple => "purple",
        BotAccentColor::Rose => "rose", BotAccentColor::Teal => "teal",
    }
}

pub fn normalize_path_key(path: &Path) -> String { normalize_path_str(&path.to_string_lossy()) }

fn normalize_path_str(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix(r"\\?\").or_else(|| trimmed.strip_prefix("//?/")).unwrap_or(trimmed);
    let slashed = stripped.replace('\\', "/");
    if cfg!(windows) { slashed.to_ascii_lowercase() } else { slashed }
}

#[derive(Default)]
struct AttachmentRefs {
    full_paths: HashSet<String>,
    rel_paths: HashSet<String>,
    bare_names: HashSet<String>,
}

impl AttachmentRefs {
    fn record_path_or_string(&mut self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() { return; }
        let norm = normalize_path_str(trimmed);
        if norm.contains('/') { self.full_paths.insert(norm); }
        let lower = trimmed.to_ascii_lowercase();
        let mut cursor = 0usize;
        while let Some(pos) = lower[cursor..].find("chat-attachments") {
            let after_idx = cursor + pos + "chat-attachments".len();
            if let Some(after_sep) = trimmed[after_idx..].strip_prefix(['/', '\\']) {
                let end = after_sep.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '>' | '`')).unwrap_or(after_sep.len());
                let rel_norm = normalize_path_str(after_sep[..end].trim_end_matches(['.', ',', ';'])).trim_start_matches('/').to_string();
                if !rel_norm.is_empty() { self.rel_paths.insert(rel_norm); }
            }
            cursor = after_idx;
        }
    }

    fn record_explicit_attachment(&mut self, path: &str, name: &str) {
        let p = path.trim();
        if !p.is_empty() {
            self.record_path_or_string(p);
            self.full_paths.insert(normalize_path_str(p));
        } else {
            let n = name.trim();
            if !n.is_empty() && !n.contains(['/', '\\']) { self.bare_names.insert(normalize_path_str(n)); }
        }
    }

    fn scan_json_value(&mut self, val: &Value) {
        match val {
            Value::String(s) if s.to_ascii_lowercase().contains("chat-attachments") => self.record_path_or_string(s),
            Value::Array(arr) => for item in arr { self.scan_json_value(item); },
            Value::Object(map) => {
                let path_val = ["path", "filePath", "attachmentPath"].iter().find_map(|k| map.get(*k).and_then(Value::as_str));
                let name_val = ["name", "fileName", "filename"].iter().find_map(|k| map.get(*k).and_then(Value::as_str));
                if let Some(p) = path_val {
                    if p.to_ascii_lowercase().contains("chat-attachments") || !p.contains(['/', '\\']) {
                        self.record_explicit_attachment(p, name_val.unwrap_or(""));
                    } else {
                        self.record_path_or_string(p);
                    }
                } else if let Some(n) = name_val.filter(|_| map.contains_key("kind") || map.contains_key("size") || map.contains_key("mimeType")) {
                    self.record_explicit_attachment("", n);
                }
                for (k, v) in map {
                    if k == "attachments" {
                        if let Some(arr) = v.as_array() {
                            for entry in arr {
                                if let Some(s) = entry.as_str() {
                                    self.record_explicit_attachment(if s.contains(['/', '\\']) { s } else { "" }, s);
                                } else { self.scan_json_value(entry); }
                            }
                        }
                    } else { self.scan_json_value(v); }
                }
            }
            _ => {}
        }
    }

    fn scan_file(&mut self, path: &Path) {
        if !path.is_file() { return; }
        let len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if len == 0 { return; }
        let is_jsonl = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
        if !is_jsonl && len <= MAX_REF_SCAN_FILE_BYTES {
            if let Ok(raw) = fs::read_to_string(path) {
                let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
                if let Ok(val) = serde_json::from_str::<Value>(trimmed) { self.scan_json_value(&val); }
                else { self.record_path_or_string(trimmed); }
            }
            return;
        }
        for_each_bounded_line(path, MAX_REF_SCAN_FILE_BYTES, |_, trimmed| {
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) { self.scan_json_value(&val); }
            else if trimmed.to_ascii_lowercase().contains("chat-attachments") { self.record_path_or_string(trimmed); }
            true
        });
    }

    fn scan_dir_files(&mut self, dir: &Path, limit: usize) {
        if let Ok(entries) = fs::read_dir(dir) {
            for e in entries.flatten().take(limit) {
                if e.file_type().is_ok_and(|ft| ft.is_file()) { self.scan_file(&e.path()); }
            }
        }
    }

    fn matches_file(&self, full: &str, rel: &str, name: &str) -> bool {
        self.full_paths.contains(full) || self.rel_paths.contains(rel) || self.bare_names.contains(name)
    }
}

fn collect_attachment_references(user_data_dir: &Path, bots_dir: &Path, bots: &[BotRecord], items: &[BotItem]) -> AttachmentRefs {
    let mut refs = AttachmentRefs::default();
    for item in items {
        refs.record_path_or_string(&item.title);
        refs.record_path_or_string(&item.description);
        for upd in &item.updates {
            refs.record_path_or_string(&upd.text);
            for att in &upd.attachments { refs.record_explicit_attachment(&att.path, &att.name); }
        }
    }
    for p in [
        bots_dir.join("items.json"), bots_dir.join("registry.json"), bots_dir.join("sessions.json"),
        user_data_dir.join("chat_sessions.json"), user_data_dir.join("chat-sessions.json"), user_data_dir.join("workspace.json"),
    ] { refs.scan_file(&p); }
    for bot in bots {
        let home = Path::new(&bot.home_path);
        refs.scan_file(&home.join("sessions.json"));
        refs.scan_dir_files(&home.join("sessions"), 100);
    }
    if let Ok(entries) = fs::read_dir(bots_dir.join("groups")) {
        for e in entries.flatten() {
            if e.file_type().is_ok_and(|ft| ft.is_dir()) { refs.scan_file(&e.path().join("messages.jsonl")); }
        }
    }
    refs.scan_dir_files(&user_data_dir.join("chat_sessions"), 200);
    refs.scan_dir_files(&user_data_dir.join("chat-sessions"), 200);
    refs
}

struct ScannedAttachmentFile {
    abs_path: PathBuf, relative_path: String, bytes: u64, modified_at: u64, is_referenced: bool, within_grace: bool,
}

fn walk_attachments_dir(root: &Path, dir: &Path, depth: usize, refs: &AttachmentRefs, now_ms: u64, out: &mut Vec<ScannedAttachmentFile>) {
    if depth > GC_MAX_WALK_DEPTH { return; }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() { continue; }
        let path = entry.path();
        if ft.is_dir() { walk_attachments_dir(root, &path, depth + 1, refs, now_ms, out); continue; }
        if !ft.is_file() { continue; }
        let Ok(rel) = path.strip_prefix(root) else { continue };
        let rel_display = rel.to_string_lossy().replace('\\', "/");
        let (bytes, modified_at) = entry.metadata().map(|m| (m.len(), file_mtime_ms(&m))).unwrap_or((0, 0));
        let file_name_norm = path.file_name().map(|n| normalize_path_str(&n.to_string_lossy())).unwrap_or_default();
        out.push(ScannedAttachmentFile {
            is_referenced: refs.matches_file(&normalize_path_key(&path), &normalize_path_str(&rel_display), &file_name_norm),
            within_grace: modified_at == 0 || now_ms.saturating_sub(modified_at) < GC_GRACE_WINDOW_MS,
            abs_path: path, relative_path: rel_display, bytes, modified_at,
        });
    }
}

fn prune_empty_attachment_subdirs(root: &Path, dir: &Path, depth: usize) {
    if depth > GC_MAX_WALK_DEPTH { return; }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            let sub = entry.path();
            prune_empty_attachment_subdirs(root, &sub, depth + 1);
            if sub != root && fs::read_dir(&sub).ok().is_some_and(|mut rd| rd.next().is_none()) {
                let _ = fs::remove_dir(&sub);
            }
        }
    }
}

pub fn run_attachments_gc(
    user_data_dir: &Path, bots_dir: &Path, bots: &[BotRecord], items: &[BotItem], dry_run: bool, now_ms: u64,
) -> BotAttachmentsGcResult {
    let root = user_data_dir.join("chat-attachments");
    let root_path = root.to_string_lossy().to_string();
    let mut res = BotAttachmentsGcResult {
        dry_run, root_path, scanned_count: 0, referenced_count: 0, grace_protected_count: 0,
        orphan_count: 0, orphan_bytes: 0, deleted_count: 0, deleted_bytes: 0, orphans_sample: Vec::new(),
    };
    if !root.is_dir() { return res; }
    let refs = collect_attachment_references(user_data_dir, bots_dir, bots, items);
    let mut scanned = Vec::new();
    walk_attachments_dir(&root, &root, 0, &refs, now_ms, &mut scanned);
    scanned.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    res.scanned_count = scanned.len();
    for file in scanned {
        if file.is_referenced { res.referenced_count += 1; continue; }
        if file.within_grace { res.grace_protected_count += 1; continue; }
        res.orphan_count += 1;
        res.orphan_bytes = res.orphan_bytes.saturating_add(file.bytes);
        if res.orphans_sample.len() < GC_ORPHANS_SAMPLE_LIMIT {
            res.orphans_sample.push(BotAttachmentOrphanSample {
                relative_path: file.relative_path, bytes: file.bytes, modified_at: file.modified_at,
            });
        }
        if !dry_run && fs::remove_file(&file.abs_path).is_ok() {
            res.deleted_count += 1;
            res.deleted_bytes = res.deleted_bytes.saturating_add(file.bytes);
        }
    }
    if !dry_run && res.deleted_count > 0 { prune_empty_attachment_subdirs(&root, &root, 0); }
    res
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use std::time::UNIX_EPOCH;

    use crate::look_around::BotLookAroundConfig;
    use crate::transcript::TranscriptWriter;
    use crate::types::{
        BotAccentColor, BotAgent, BotAttachmentKind, BotAutomationTrigger, BotItemAttachment,
        BotItemKind, BotItemPriority, BotItemStatus, BotItemUpdate, BotStatus,
    };

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let uniq = format!(
                "mt-obs-test-{label}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            let path = std::env::temp_dir().join(uniq);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn sample_bot(id: &str, name: &str, home_path: &Path) -> BotRecord {
        BotRecord {
            id: id.to_string(),
            name: name.to_string(),
            folder: id.to_string(),
            home_path: home_path.to_string_lossy().to_string(),
            role: "Tester".to_string(),
            avatar: String::new(),
            accent_color: BotAccentColor::Blue,
            status: BotStatus::Active,
            agent: BotAgent::Claude,
            provider: None,
            model: None,
            effort: None,
            permission: "acceptEdits".to_string(),
            linked_projects: Vec::new(),
            sessions: Vec::new(),
            active_session_id: None,
            main_session_id: None,
            auto_resume_on_limit: true,
            look_around: BotLookAroundConfig::default(),
            terminal_session_ids: Vec::new(),
            imported_from: None,
            disabled_skills: Vec::new(),
            created_at: 1_000,
            updated_at: 1_000,
            extra: serde_json::Map::new(),
        }
    }

    fn sample_run(
        id: &str,
        bot_id: &str,
        status: BotAutomationRunStatus,
        started_at: u64,
        duration_ms: u64,
    ) -> BotAutomationRun {
        BotAutomationRun {
            id: id.to_string(),
            automation_id: "auto_1".to_string(),
            bot_id: bot_id.to_string(),
            trigger: BotAutomationTrigger::Schedule,
            status,
            started_at,
            finished_at: Some(started_at + duration_ms),
            duration_ms,
            summary: Some("ok".to_string()),
            error: None,
            session_id: None,
            item_id: None,
            attempts: 1,
            retried_reason: None,
            activity: Vec::new(),
            has_transcript: true,
            kind: None,
            extra: serde_json::Map::new(),
        }
    }

    #[test]
    fn observability_summary_rolls_up_runs_and_transcript_usage() {
        let tmp = TempDir::new("summary");
        let data_dir = tmp.path.join("data");
        let bots_dir = data_dir.join("bots");
        let home_a = bots_dir.join("bot_a");
        let home_b = bots_dir.join("bot_b");
        fs::create_dir_all(home_a.join("runs")).unwrap();
        fs::create_dir_all(home_b.join("runs")).unwrap();

        let bot_a = sample_bot("bot_a", "Reviewer", &home_a);
        let bot_b = sample_bot("bot_b", "Deployer", &home_b);
        let now = 100 * DAY_MS;

        // 2 runs inside 7d for bot_a, 1 run at 15d (inside 30d, outside 7d) for bot_b,
        // and 1 ancient run at 45d (outside 30d).
        let run_1 = sample_run("run_1", "bot_a", BotAutomationRunStatus::Completed, now - 2 * DAY_MS, 2_000);
        let run_2 = sample_run("run_2", "bot_a", BotAutomationRunStatus::Failed, now - 3 * DAY_MS, 4_000);
        let run_3 = sample_run("run_3", "bot_b", BotAutomationRunStatus::Quiet, now - 15 * DAY_MS, 1_500);
        let run_old = sample_run("run_old", "bot_b", BotAutomationRunStatus::Completed, now - 45 * DAY_MS, 9_000);

        // Write transcript Usage lines (including one with cache tokens).
        {
            let mut w1 = TranscriptWriter::open(&home_a, "run_1").unwrap();
            w1.append(&BotRunTranscriptLine::Usage {
                ts: now - 2 * DAY_MS,
                input_tokens: 1_000,
                output_tokens: 250,
                cache_tokens: 0,
                cost_usd: Some(0.025),
            });
            let mut w2 = TranscriptWriter::open(&home_a, "run_2").unwrap();
            w2.append(&BotRunTranscriptLine::Usage {
                ts: now - 3 * DAY_MS,
                input_tokens: 500,
                output_tokens: 100,
                cache_tokens: 0,
                cost_usd: Some(0.010),
            });
        }
        // Write a raw JSONL Usage line with cacheReadTokens for run_3.
        fs::write(
            home_b.join("runs").join("run_3.jsonl"),
            r#"{"kind":"usage","ts":1,"inputTokens":400,"outputTokens":80,"cacheReadTokens":300,"costUsd":0.005}"#.to_string() + "\n",
        )
        .unwrap();

        // Also test standalone `runs.json` cancelled run outside memory list.
        fs::write(
            bots_dir.join("runs.json"),
            serde_json::json!([
                {
                    "id": "run_cancelled_disk",
                    "automationId": "auto_2",
                    "botId": "bot_b",
                    "trigger": "manual",
                    "status": "cancelled",
                    "startedAt": now - DAY_MS,
                    "durationMs": 0
                }
            ])
            .to_string(),
        )
        .unwrap();

        let summary_30 = summarize_observability(
            &data_dir,
            &[bot_a.clone(), bot_b.clone()],
            &[run_1, run_2, run_3, run_old],
            Some(30),
            now,
        );

        assert_eq!(summary_30.days, 30);
        // run_1, run_2, run_3, run_cancelled_disk (run_old is 45d > 30d)
        assert_eq!(summary_30.runs_count, 4);
        assert_eq!(summary_30.succeeded_count, 2);
        assert_eq!(summary_30.failed_count, 1);
        assert_eq!(summary_30.cancelled_count, 1);
        assert!((summary_30.success_rate - 0.5).abs() < 1e-6);
        assert_eq!(summary_30.input_tokens, 1_900);
        assert_eq!(summary_30.output_tokens, 430);
        assert_eq!(summary_30.cache_tokens, 300);
        assert_eq!(summary_30.total_tokens, 2_630);
        assert!((summary_30.cost_usd - 0.04).abs() < 1e-6);

        // 7d window only includes run_1, run_2, run_cancelled_disk (not run_3 at 15d).
        assert_eq!(summary_30.window_7d.runs_count, 3);
        assert_eq!(summary_30.window_7d.input_tokens, 1_500);
        assert_eq!(summary_30.window_7d.cache_tokens, 0);
        assert!((summary_30.window_7d.cost_usd - 0.035).abs() < 1e-6);

        // Per-bot sorted by total_tokens descending -> bot_a first (1,850), bot_b second (780)
        assert_eq!(summary_30.per_bot.len(), 2);
        assert_eq!(summary_30.per_bot[0].bot_id, "bot_a");
        assert_eq!(summary_30.per_bot[0].runs, 2);
        assert_eq!(summary_30.per_bot[0].avg_duration_ms, 3_000);
        assert!((summary_30.per_bot[0].success_rate - 0.5).abs() < 1e-6);
        assert_eq!(summary_30.per_bot[1].bot_id, "bot_b");
        assert_eq!(summary_30.per_bot[1].cancelled_count, 1);
    }

    #[test]
    fn transcript_search_matches_runs_and_merges_group_hits_case_insensitively() {
        let tmp = TempDir::new("search");
        let data_dir = tmp.path.join("data");
        let bots_dir = data_dir.join("bots");
        let home_a = bots_dir.join("bot_a");
        fs::create_dir_all(home_a.join("runs")).unwrap();

        let bot_a = sample_bot("bot_a", "Alpha", &home_a);
        let run_1 = sample_run("run_alpha", "bot_a", BotAutomationRunStatus::Completed, 10_000, 500);

        {
            let mut w = TranscriptWriter::open(&home_a, "run_alpha").unwrap();
            w.append(&BotRunTranscriptLine::Prompt {
                ts: 10_001,
                text: "Check the DEPLOYMENT pipeline status".into(),
            });
            w.append(&BotRunTranscriptLine::Assistant {
                ts: 10_005,
                text: "All staging checks passed cleanly.".into(),
            });
        }

        let group_hit = BotTranscriptSearchHit {
            source: "group".to_string(),
            bot_id: Some("bot_a".to_string()),
            bot_name: None,
            group_id: Some("grp_1".to_string()),
            group_name: Some("Release Squad".to_string()),
            run_id: None,
            automation_id: None,
            role: "assistant".to_string(),
            timestamp: 20_000,
            line_index: 0,
            snippet: "Deployment to production finished with zero alerts.".to_string(),
        };

        // Cross-source search
        let res = search_transcripts(
            std::slice::from_ref(&bot_a),
            std::slice::from_ref(&run_1),
            vec![group_hit.clone()],
            "deployment",
            None,
            None,
            Some(20),
        );
        assert_eq!(res.total_matches, 2);
        assert_eq!(res.hits[0].source, "group");
        assert_eq!(res.hits[0].group_id.as_deref(), Some("grp_1"));
        assert_eq!(res.hits[0].bot_name.as_deref(), Some("Alpha"));
        assert_eq!(res.hits[0].line_index, 0);
        assert_eq!(res.hits[1].source, "run");
        assert_eq!(res.hits[1].run_id.as_deref(), Some("run_alpha"));
        assert_eq!(res.hits[1].role, "user");
        assert_eq!(res.hits[1].line_index, 0);

        // Filter to group only
        let grp_only = search_transcripts(
            &[bot_a],
            &[run_1],
            vec![group_hit],
            "deployment",
            None,
            Some("grp_1"),
            None,
        );
        assert_eq!(grp_only.hits.len(), 1);
        assert_eq!(grp_only.hits[0].source, "group");
    }

    #[test]
    fn attachments_gc_protects_referenced_and_recent_files_and_cleans_old_orphans() {
        let tmp = TempDir::new("gc");
        let user_data = tmp.path.join("user_data");
        let bots_dir = user_data.join("bots");
        let bot_home = bots_dir.join("bot_1");
        let att_root = user_data.join("chat-attachments");
        fs::create_dir_all(bot_home.clone()).unwrap();
        fs::create_dir_all(bots_dir.join("groups").join("grp_1")).unwrap();
        fs::create_dir_all(user_data.join("chat_sessions")).unwrap();
        fs::create_dir_all(att_root.join("sess_1")).unwrap();
        fs::create_dir_all(att_root.join("sess_2")).unwrap();
        fs::create_dir_all(att_root.join("sess_3")).unwrap();

        // 1. Referenced by Bot items.json
        let ref_item_path = att_root.join("sess_1").join("item-ref.png");
        fs::write(&ref_item_path, b"item-bytes").unwrap();

        // 2. Referenced by group messages.jsonl
        let ref_group_path = att_root.join("sess_1").join("group-ref.txt");
        fs::write(&ref_group_path, b"group-bytes").unwrap();

        // 3. Referenced by chat_sessions metadata on disk
        let ref_chat_path = att_root.join("sess_2").join("chat-ref.pdf");
        fs::write(&ref_chat_path, b"chat-bytes").unwrap();

        // 4. Unreferenced BUT modified within last 24h (grace window!)
        let recent_orphan = att_root.join("sess_2").join("recent-orphan.png");
        fs::write(&recent_orphan, b"recent-orphan").unwrap();

        // 5. Unreferenced AND older than 24h -> MUST be reported & deleted when dry_run=false
        let old_orphan = att_root.join("sess_3").join("stale-orphan.bin");
        fs::write(&old_orphan, b"stale-orphan-payload").unwrap();

        let now = SystemTime::now();
        let old_time = now - Duration::from_secs(48 * 3600);
        // Backdate ALL files to 48h ago EXCEPT `recent_orphan`, proving referenced files
        // are protected by references even when old, and `recent_orphan` is protected by 24h grace!
        for p in [&ref_item_path, &ref_group_path, &ref_chat_path, &old_orphan] {
            let f = fs::OpenOptions::new().write(true).open(p).unwrap();
            f.set_modified(old_time).unwrap();
        }
        let now_ms = now.duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;

        let item = BotItem {
            id: "item_1".to_string(),
            bot_id: "bot_1".to_string(),
            session_id: None,
            title: "Review screenshot".to_string(),
            description: String::new(),
            status: BotItemStatus::NeedsYou,
            priority: BotItemPriority::Normal,
            question: None,
            owner_answer: None,
            answer_delivery: None,
            artifacts: Vec::new(),
            updates: vec![BotItemUpdate {
                id: "upd_1".to_string(),
                author: crate::types::BotItemAuthor::Owner,
                text: "See screenshot".to_string(),
                status: None,
                created_at: 1_000,
                attachments: vec![BotItemAttachment {
                    kind: BotAttachmentKind::Image,
                    name: "item-ref.png".to_string(),
                    path: ref_item_path.to_string_lossy().to_string(),
                    size: 10,
                }],
            }],
            created_at: 1_000,
            updated_at: 1_000,
            resolved_at: None,
            source_bot_id: None,
            source_bot_name: None,
            wait_kind: None,
            wait_reason: None,
            resume_at: None,
            snoozed_until: None,
            waiting_check_back_at: None,
            links: Vec::new(),
            kind: BotItemKind::Task,
            extra: serde_json::Map::new(),
        };

        fs::write(
            bots_dir.join("groups").join("grp_1").join("messages.jsonl"),
            serde_json::json!({
                "id": "gm_1",
                "sequence": 1,
                "author": "owner",
                "text": format!("Check {}", ref_group_path.to_string_lossy()),
                "hopCount": 0,
                "createdAt": 2000
            })
            .to_string()
                + "\n",
        )
        .unwrap();

        fs::write(
            user_data.join("chat_sessions").join("sess_2.json"),
            serde_json::json!({
                "sessionId": "sess_2",
                "attachments": [ref_chat_path.to_string_lossy()]
            })
            .to_string(),
        )
        .unwrap();

        let bot = sample_bot("bot_1", "Alpha", &bot_home);

        // Dry run first
        let dry = run_attachments_gc(
            &user_data,
            &bots_dir,
            std::slice::from_ref(&bot),
            std::slice::from_ref(&item),
            true,
            now_ms,
        );
        assert!(dry.dry_run);
        assert_eq!(dry.scanned_count, 5);
        assert_eq!(dry.referenced_count, 3);
        assert_eq!(dry.grace_protected_count, 1);
        assert_eq!(dry.orphan_count, 1);
        assert_eq!(dry.orphan_bytes, 20);
        assert_eq!(dry.deleted_count, 0);
        assert_eq!(dry.orphans_sample.len(), 1);
        assert_eq!(dry.orphans_sample[0].relative_path, "sess_3/stale-orphan.bin");
        assert!(old_orphan.exists());

        // Real GC run
        let live = run_attachments_gc(&user_data, &bots_dir, &[bot], &[item], false, now_ms);
        assert!(!live.dry_run);
        assert_eq!(live.orphan_count, 1);
        assert_eq!(live.deleted_count, 1);
        assert_eq!(live.deleted_bytes, 20);
        assert!(!old_orphan.exists(), "old orphan must be deleted");
        assert!(ref_item_path.exists(), "item-referenced file must survive");
        assert!(ref_group_path.exists(), "group-referenced file must survive");
        assert!(ref_chat_path.exists(), "chat_sessions-referenced file must survive");
        assert!(recent_orphan.exists(), "<24h file must survive grace window");
    }

    #[test]
    fn observability_summary_caps_at_500_runs_and_empty_search_returns_empty() {
        let tmp = TempDir::new("cap500");
        let data_dir = tmp.path.join("data");
        let home = data_dir.join("bots").join("bot_1");
        fs::create_dir_all(&home).unwrap();
        let bot = sample_bot("bot_1", "Alpha", &home);
        let now = 100 * DAY_MS;
        let runs: Vec<BotAutomationRun> = (0..550)
            .map(|i| {
                sample_run(
                    &format!("run_{i}"),
                    "bot_1",
                    BotAutomationRunStatus::Completed,
                    now - (i as u64) * 1_000,
                    100,
                )
            })
            .collect();

        let summary = summarize_observability(&data_dir, std::slice::from_ref(&bot), &runs, Some(7), now);
        assert_eq!(summary.capped_at, MAX_SUMMARY_RUNS);
        assert_eq!(summary.runs_count, MAX_SUMMARY_RUNS);
        assert_eq!(summary.window_7d.runs_count, MAX_SUMMARY_RUNS);

        let empty_search = search_transcripts(&[bot], &runs, Vec::new(), "   ", None, None, None);
        assert_eq!(empty_search.total_matches, 0);
        assert!(empty_search.hits.is_empty());
    }

    #[test]
    fn attachments_gc_protects_sessions_json_and_bare_filename_refs() {
        let tmp = TempDir::new("gc_sessions");
        let user_data = tmp.path.join("user_data");
        let bots_dir = user_data.join("bots");
        let bot_home = bots_dir.join("bot_1");
        let att_root = user_data.join("chat-attachments");
        fs::create_dir_all(&bot_home).unwrap();
        fs::create_dir_all(att_root.join("sess_a")).unwrap();

        let sess_ref = att_root.join("sess_a").join("session-ref.png");
        let orphan = att_root.join("sess_a").join("old-unreferenced.png");
        fs::write(&sess_ref, b"keep-me").unwrap();
        fs::write(&orphan, b"delete-me").unwrap();

        let now = SystemTime::now();
        let old_time = now - Duration::from_secs(72 * 3600);
        for p in [&sess_ref, &orphan] {
            let f = fs::OpenOptions::new().write(true).open(p).unwrap();
            f.set_modified(old_time).unwrap();
        }
        let now_ms = now.duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;

        fs::write(
            bots_dir.join("sessions.json"),
            serde_json::json!([
                {
                    "id": "bs_1",
                    "attachments": [
                        { "name": "session-ref.png", "kind": "image", "size": 7 }
                    ]
                }
            ])
            .to_string(),
        )
        .unwrap();

        let bot = sample_bot("bot_1", "Alpha", &bot_home);
        let res = run_attachments_gc(&user_data, &bots_dir, &[bot], &[], false, now_ms);
        assert_eq!(res.scanned_count, 2);
        assert_eq!(res.referenced_count, 1);
        assert_eq!(res.orphan_count, 1);
        assert_eq!(res.deleted_count, 1);
        assert!(sess_ref.exists());
        assert!(!orphan.exists());
    }
}
