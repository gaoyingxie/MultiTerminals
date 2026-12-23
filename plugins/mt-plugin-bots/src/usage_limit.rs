//! Provider usage-limit / rate-limit detection (Claude, Codex, Pi), persistent
//! `UsageLimitRegistry`, `BotItem` wait-state recomputation, and auto-resume scheduling.

use std::collections::HashMap;

use mt_host::agent_wire::extract_text_blocks;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::cron::{civil_from_days, days_from_civil, parse_once_ms};
use super::types::{BotAgent, BotItem, BotItemStatus};

pub const FALLBACK_RESET_DELAY_MS: u64 = 15 * 60 * 1000;
pub const MAX_AUTO_RESUME_ATTEMPTS: u32 = 3;
pub const RESUME_JITTER_MIN_MS: u64 = 5_000;
pub const RESUME_JITTER_MAX_MS: u64 = 30_000;
pub const RESUME_BACKOFF_BASE_MS: u64 = 60_000;
pub const RESUME_BACKOFF_MAX_MS: u64 = 15 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotItemWaitKind { Manual, UsageLimit }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimitStop {
    pub target_id: String,
    #[serde(default)] pub bot_id: Option<String>,
    pub agent: BotAgent,
    pub detected_at: u64,
    pub reset_at: u64,
    #[serde(default)] pub reset_estimated: bool,
    pub reason: String,
    #[serde(default)] pub resume_attempts: u32,
    #[serde(default)] pub next_resume_at: Option<u64>,
    #[serde(skip)] pub resume_in_flight: bool,
}

impl UsageLimitStop {
    pub fn effective_resume_at(&self) -> u64 { self.next_resume_at.unwrap_or(self.reset_at) }
    pub fn is_exhausted(&self) -> bool { self.resume_attempts >= MAX_AUTO_RESUME_ATTEMPTS }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedUsageLimit {
    pub agent: BotAgent,
    pub reset_at: u64,
    pub reset_estimated: bool,
    pub reason: String,
}

pub fn compute_resume_jitter_ms(target_id: &str, reset_at: u64) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in target_id.as_bytes() {
        hash = (hash ^ (*byte as u64)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash = (hash ^ reset_at).wrapping_mul(0x0000_0100_0000_01b3);
    RESUME_JITTER_MIN_MS + (hash % (RESUME_JITTER_MAX_MS - RESUME_JITTER_MIN_MS + 1))
}

pub fn compute_retry_backoff_ms(attempts: u32) -> u64 {
    RESUME_BACKOFF_BASE_MS.saturating_mul(1u64 << attempts.saturating_sub(1).min(4)).min(RESUME_BACKOFF_MAX_MS)
}

#[derive(Debug, Default)]
pub struct UsageLimitRegistry {
    stops: HashMap<String, UsageLimitStop>,
}

impl UsageLimitRegistry {
    pub fn new(entries: Vec<UsageLimitStop>) -> Self {
        let mut stops = HashMap::with_capacity(entries.len());
        for mut stop in entries {
            stop.resume_in_flight = false;
            stops.insert(stop.target_id.clone(), stop);
        }
        Self { stops }
    }

    pub fn list(&self) -> Vec<UsageLimitStop> {
        let mut out: Vec<_> = self.stops.values().cloned().collect();
        out.sort_by(|a, b| a.detected_at.cmp(&b.detected_at).then_with(|| a.target_id.cmp(&b.target_id)));
        out
    }

    pub fn get(&self, target_id: &str) -> Option<&UsageLimitStop> { self.stops.get(target_id) }
    pub fn is_limited(&self, target_id: &str) -> bool { self.stops.contains_key(target_id) }

    pub fn record_stop(
        &mut self,
        target_id: &str,
        bot_id: Option<String>,
        detected: DetectedUsageLimit,
        detected_at_ms: u64,
    ) -> UsageLimitStop {
        let reset_with_jitter = detected.reset_at.saturating_add(compute_resume_jitter_ms(target_id, detected.reset_at));
        let (prev_attempts, prev_bot_id) = self.stops.get(target_id)
            .map(|p| (p.resume_attempts, p.bot_id.clone())).unwrap_or((0, None));
        let next_resume_at = if prev_attempts > 0 {
            reset_with_jitter.max(detected_at_ms.saturating_add(compute_retry_backoff_ms(prev_attempts)))
        } else {
            reset_with_jitter
        };
        let stop = UsageLimitStop {
            target_id: target_id.to_string(), bot_id: bot_id.or(prev_bot_id), agent: detected.agent,
            detected_at: detected_at_ms, reset_at: detected.reset_at, reset_estimated: detected.reset_estimated,
            reason: detected.reason, resume_attempts: prev_attempts, next_resume_at: Some(next_resume_at),
            resume_in_flight: false,
        };
        self.stops.insert(target_id.to_string(), stop.clone());
        stop
    }

    pub fn clear_stop(&mut self, target_id: &str) -> Option<UsageLimitStop> { self.stops.remove(target_id) }

    pub fn clear_for_bot(&mut self, bot_id: &str) -> usize {
        let before = self.stops.len();
        self.stops.retain(|_, s| s.bot_id.as_deref() != Some(bot_id));
        before - self.stops.len()
    }

    pub fn due_for_resume<F: Fn(&UsageLimitStop) -> bool>(&self, now_ms: u64, auto_resume_enabled: F) -> Vec<UsageLimitStop> {
        let mut due: Vec<_> = self.stops.values()
            .filter(|s| !s.resume_in_flight && !s.is_exhausted() && s.effective_resume_at() <= now_ms && auto_resume_enabled(s))
            .cloned().collect();
        due.sort_by(|a, b| a.effective_resume_at().cmp(&b.effective_resume_at()).then_with(|| a.target_id.cmp(&b.target_id)));
        due
    }

    pub fn mark_resume_started(&mut self, target_id: &str, now_ms: u64) -> Option<UsageLimitStop> {
        let stop = self.stops.get_mut(target_id)?;
        if stop.resume_in_flight || stop.is_exhausted() { return None; }
        stop.resume_attempts = stop.resume_attempts.saturating_add(1);
        stop.resume_in_flight = true;
        stop.next_resume_at = Some(now_ms.saturating_add(compute_retry_backoff_ms(stop.resume_attempts)));
        Some(stop.clone())
    }

    pub fn mark_resume_failed(&mut self, target_id: &str, now_ms: u64) -> Option<UsageLimitStop> {
        let stop = self.stops.get_mut(target_id)?;
        stop.resume_in_flight = false;
        stop.next_resume_at = Some(now_ms.saturating_add(compute_retry_backoff_ms(stop.resume_attempts)).max(stop.reset_at));
        Some(stop.clone())
    }

    pub fn mark_resume_dispatched(&mut self, target_id: &str, now_ms: u64) -> Option<UsageLimitStop> {
        let stop = self.stops.get_mut(target_id)?;
        stop.resume_in_flight = false;
        stop.next_resume_at = Some(now_ms.saturating_add(compute_retry_backoff_ms(stop.resume_attempts)));
        Some(stop.clone())
    }
}

pub fn recompute_usage_limit_waits<F: Fn(&BotItem) -> Vec<String>>(
    items: &mut [BotItem],
    resolve_targets: F,
    registry: &UsageLimitRegistry,
    now_ms: u64,
) -> Vec<String> {
    let mut changed = Vec::new();
    for item in items.iter_mut() {
        match item.status {
            BotItemStatus::Working => {
                let targets = resolve_targets(item);
                let stops: Vec<&UsageLimitStop> = targets.iter().filter_map(|t| registry.get(t)).collect();
                if !targets.is_empty() && stops.len() == targets.len() {
                    if let Some(earliest) = stops.iter().min_by_key(|s| s.reset_at) {
                        item.status = BotItemStatus::Waiting;
                        item.wait_kind = Some(BotItemWaitKind::UsageLimit);
                        item.wait_reason = Some(earliest.reason.clone());
                        item.resume_at = Some(earliest.reset_at);
                        item.waiting_check_back_at = None;
                        item.updated_at = now_ms;
                        changed.push(item.id.clone());
                    }
                }
            }
            BotItemStatus::Waiting if item.wait_kind == Some(BotItemWaitKind::UsageLimit) => {
                let targets = resolve_targets(item);
                let stops: Vec<&UsageLimitStop> = targets.iter().filter_map(|t| registry.get(t)).collect();
                if targets.is_empty() || stops.len() < targets.len() {
                    item.status = BotItemStatus::Working;
                    item.wait_kind = None;
                    item.wait_reason = None;
                    item.resume_at = None;
                    item.waiting_check_back_at = None;
                    item.updated_at = now_ms;
                    changed.push(item.id.clone());
                } else if let Some(earliest) = stops.iter().min_by_key(|s| s.reset_at) {
                    let (new_reason, new_resume) = (Some(earliest.reason.clone()), Some(earliest.reset_at));
                    if item.wait_reason != new_reason || item.resume_at != new_resume {
                        item.wait_reason = new_reason;
                        item.resume_at = new_resume;
                        item.updated_at = now_ms;
                        changed.push(item.id.clone());
                    }
                }
            }
            _ => {}
        }
    }
    changed
}

pub fn detect_usage_limit_from_json(
    agent: BotAgent,
    record: &Value,
    detected_at_ms: u64,
    local_tz_offset_secs: i64,
) -> Option<DetectedUsageLimit> {
    match agent {
        BotAgent::Claude => detect_claude_json(record, detected_at_ms, local_tz_offset_secs),
        BotAgent::Codex => detect_codex_json(record, detected_at_ms, local_tz_offset_secs),
        BotAgent::Pi => detect_pi_json(record, detected_at_ms, local_tz_offset_secs),
    }
}

pub fn detect_usage_limit_from_text(
    agent: BotAgent,
    text: &str,
    detected_at_ms: u64,
    local_tz_offset_secs: i64,
) -> Option<DetectedUsageLimit> {
    let trimmed = text.trim();
    if trimmed.is_empty() || !matches_limit_phrase(agent, trimmed) { return None; }
    let (reset_at, reset_estimated) = extract_reset_time_from_text(trimmed, detected_at_ms, local_tz_offset_secs)
        .map(|ts| (ts, false))
        .unwrap_or((detected_at_ms.saturating_add(FALLBACK_RESET_DELAY_MS), true));
    Some(DetectedUsageLimit { agent, reset_at, reset_estimated, reason: compact_reason(trimmed) })
}

fn first_reset_in(objs: &[Option<&Value>], fallback_text: &str, detected_at_ms: u64, tz: i64) -> Option<u64> {
    objs.iter().flatten().find_map(|v| extract_reset_time_from_json(v, detected_at_ms, tz))
        .or_else(|| extract_reset_time_from_text(fallback_text, detected_at_ms, tz))
}

fn detect_claude_json(record: &Value, detected_at_ms: u64, tz: i64) -> Option<DetectedUsageLimit> {
    match record.get("type").and_then(Value::as_str).unwrap_or("") {
        "rate_limit_event" => {
            let info = record.get("rate_limit_info").unwrap_or(record);
            let status = info.get("status").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
            if matches!(status.as_str(), "allowed" | "allowed_warning" | "ok") { return None; }
            let message = extract_first_str(info, &["message", "reason", "detail", "rateLimitType", "rate_limit_type"])
                .or_else(|| extract_first_str(record, &["message", "reason", "error"]))
                .unwrap_or_else(|| if status.is_empty() { "Claude usage limit reached".into() } else { format!("Claude rate limit ({status})") });
            let reset = first_reset_in(&[Some(info), Some(record)], &message, detected_at_ms, tz);
            Some(build_detected(BotAgent::Claude, reset, detected_at_ms, &message))
        }
        "result" => {
            let is_error = record.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            let subtype = record.get("subtype").and_then(Value::as_str).unwrap_or("");
            let result_text = record.get("result").and_then(Value::as_str)
                .or_else(|| record.get("error").and_then(Value::as_str)).unwrap_or("");
            if (!is_error && !subtype.contains("error") && !matches_claude_phrase(result_text))
                || (!matches_limit_phrase(BotAgent::Claude, result_text) && !matches_limit_phrase(BotAgent::Claude, subtype))
            {
                return None;
            }
            let reset = first_reset_in(&[Some(record)], result_text, detected_at_ms, tz);
            Some(build_detected(BotAgent::Claude, reset, detected_at_ms, result_text))
        }
        "error" => {
            let err_obj = record.get("error").unwrap_or(record);
            let err_type = extract_first_str(err_obj, &["type", "code", "name"]).unwrap_or_default();
            let message = extract_first_str(err_obj, &["message", "error", "detail"])
                .or_else(|| record.get("message").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_default();
            if !matches_limit_phrase(BotAgent::Claude, &format!("{err_type} {message}")) { return None; }
            let reset = first_reset_in(&[Some(err_obj)], &message, detected_at_ms, tz);
            Some(build_detected(BotAgent::Claude, reset, detected_at_ms, if message.is_empty() { &err_type } else { &message }))
        }
        "assistant" => {
            let err_tag = record.get("error").and_then(Value::as_str).unwrap_or("");
            let text = extract_text_blocks(record.get("message").and_then(|m| m.get("content")).or_else(|| record.get("content")), "\n");
            if err_tag != "rate_limit" && !matches_claude_phrase(&text) { return None; }
            let reason = if text.is_empty() { "Claude rate limit reached" } else { &text };
            let reset = first_reset_in(&[Some(record)], reason, detected_at_ms, tz);
            Some(build_detected(BotAgent::Claude, reset, detected_at_ms, reason))
        }
        _ => None,
    }
}

fn detect_codex_json(record: &Value, detected_at_ms: u64, tz: i64) -> Option<DetectedUsageLimit> {
    let method = record.get("method").and_then(Value::as_str)
        .or_else(|| record.get("type").and_then(Value::as_str)).unwrap_or("");
    let err_obj = match method {
        "turn/failed" | "turn.failed" | "error" => record.get("params")
            .and_then(|p| p.get("error").or_else(|| p.get("turn").and_then(|t| t.get("error"))).or(Some(p)))
            .or_else(|| record.get("error")).unwrap_or(record),
        "turn/completed" | "turn.completed" => {
            let turn = record.get("params").and_then(|p| p.get("turn")).unwrap_or(record);
            if turn.get("status").and_then(Value::as_str) != Some("failed") { return None; }
            turn.get("error").unwrap_or(turn)
        }
        _ => record.get("error")?,
    };
    let code_text = extract_codex_error_code(err_obj);
    let message = extract_first_str(err_obj, &["message", "additionalDetails", "additional_details", "detail"])
        .or_else(|| err_obj.get("data").and_then(|d| extract_first_str(d, &["message", "detail", "error"])))
        .unwrap_or_default();
    let status_is_429 = ["status", "httpStatusCode", "http_status_code"].iter().any(|k| err_obj.get(*k).and_then(Value::as_u64) == Some(429))
        || err_obj.get("codexErrorInfo").and_then(|c| c.get("httpStatusCode")).and_then(Value::as_u64) == Some(429);
    if !status_is_429 && !matches_limit_phrase(BotAgent::Codex, &format!("{code_text} {message}")) { return None; }
    let reset = first_reset_in(&[Some(err_obj), err_obj.get("data"), err_obj.get("codexErrorInfo"), record.get("params")], &message, detected_at_ms, tz);
    let reason = if !message.is_empty() { message } else if !code_text.is_empty() { format!("Codex {code_text}") } else { "Codex usage limit reached".into() };
    Some(build_detected(BotAgent::Codex, reset, detected_at_ms, &reason))
}

fn detect_pi_json(record: &Value, detected_at_ms: u64, tz: i64) -> Option<DetectedUsageLimit> {
    let candidate = match record.get("type").and_then(Value::as_str).unwrap_or("") {
        "error" => record.get("error").unwrap_or(record),
        "response" if record.get("success").and_then(Value::as_bool) == Some(false) => record,
        "message_end" => {
            let msg = record.get("message")?;
            if msg.get("stopReason").and_then(Value::as_str) != Some("error") && msg.get("errorMessage").is_none() { return None; }
            msg
        }
        "turn_end" | "agent_end" if record.get("error").is_some() || record.get("errorMessage").is_some() => record,
        _ => return None,
    };
    let status_is_429 = ["status", "statusCode", "status_code"].iter().any(|k| candidate.get(*k).and_then(Value::as_u64) == Some(429))
        || record.get("status").and_then(Value::as_u64) == Some(429);
    let message = extract_first_str(candidate, &["errorMessage", "message", "error", "detail", "reason"])
        .or_else(|| extract_first_str(record, &["errorMessage", "message", "error"])).unwrap_or_default();
    let code = extract_first_str(candidate, &["code", "type"]).unwrap_or_default();
    if !status_is_429 && !matches_limit_phrase(BotAgent::Pi, &format!("{code} {message}")) { return None; }
    let reset = first_reset_in(&[Some(candidate), Some(record)], &message, detected_at_ms, tz);
    let reason = if !message.is_empty() { message } else if status_is_429 { "Pi provider HTTP 429 rate limit".into() } else { "Pi usage limit reached".into() };
    Some(build_detected(BotAgent::Pi, reset, detected_at_ms, &reason))
}

fn build_detected(agent: BotAgent, explicit_reset: Option<u64>, detected_at_ms: u64, raw_reason: &str) -> DetectedUsageLimit {
    let (reset_at, reset_estimated) = match explicit_reset {
        Some(ts) if ts.saturating_add(5_000) >= detected_at_ms => (ts.max(detected_at_ms), false),
        _ => (detected_at_ms.saturating_add(FALLBACK_RESET_DELAY_MS), true),
    };
    DetectedUsageLimit { agent, reset_at, reset_estimated, reason: compact_reason(raw_reason) }
}

fn compact_reason(raw: &str) -> String {
    let single: String = raw.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
        .chars().take(240).collect();
    if single.is_empty() { "Usage limit reached".into() } else { single }
}

fn extract_first_str(obj: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| obj.get(*k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
}

fn extract_codex_error_code(err_obj: &Value) -> String {
    if let Some(s) = extract_first_str(err_obj, &["codexErrorInfo", "code", "type", "kind"]) { return s; }
    if let Some(info) = err_obj.get("codexErrorInfo") {
        if let Some(s) = info.as_str() { return s.to_string(); }
        if let Some(obj) = info.as_object() {
            return extract_first_str(info, &["type", "code", "kind"])
                .or_else(|| obj.keys().next().cloned()).unwrap_or_default();
        }
    }
    String::new()
}

fn matches_claude_phrase(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    ["you've hit your limit", "you have hit your limit", "hit your usage limit", "5-hour limit", "weekly limit", "claude ai usage limit"]
        .iter().any(|p| lower.contains(p))
}

fn matches_limit_phrase(agent: BotAgent, text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if ["rate_limit", "rate limit", "ratelimit", "usage_limit", "usage limit", "usagelimit",
        "too many requests", "quota exceeded", "insufficient_quota", "resource_exhausted", "exceeded your current quota"]
        .iter().any(|p| lower.contains(p)) || contains_http_429(&lower)
    {
        return true;
    }
    match agent {
        BotAgent::Claude => matches_claude_phrase(&lower),
        BotAgent::Codex => ["usage_limit_exceeded", "usagelimitexceeded", "plan limit", "hit your usage limit", "you've hit your usage limit"]
            .iter().any(|p| lower.contains(p)),
        BotAgent::Pi => ["retry-after", "quota", "credit balance is too low"].iter().any(|p| lower.contains(p)),
    }
}

fn contains_http_429(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    bytes.windows(3).enumerate().any(|(i, w)| {
        w == b"429"
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && (i + 3 >= bytes.len() || !bytes[i + 3].is_ascii_alphanumeric())
    })
}

fn extract_reset_time_from_json(obj: &Value, detected_at_ms: u64, tz: i64) -> Option<u64> {
    for k in ["resets_at", "resetsAt", "reset_at", "resetAt"] {
        if let Some(ts) = obj.get(k).and_then(|v| parse_timestamp_value(v, tz)) { return Some(ts); }
    }
    for k in ["retry_after_seconds", "retryAfterSeconds", "resets_in_seconds", "resetsInSeconds", "retry_after", "retryAfter"] {
        if let Some(v) = obj.get(k) {
            if let Some(secs) = parse_numeric_seconds(v) { return Some(detected_at_ms.saturating_add(secs.saturating_mul(1_000))); }
            if let Some(ts) = v.as_str().and_then(|s| parse_retry_after_value(s, detected_at_ms, tz)) { return Some(ts); }
        }
    }
    for k in ["retry_after_ms", "retryAfterMs"] {
        if let Some(ms) = obj.get(k).and_then(parse_numeric_seconds) { return Some(detected_at_ms.saturating_add(ms)); }
    }
    if let Some(headers) = obj.get("headers").and_then(Value::as_object) {
        for (k, v) in headers {
            match k.to_ascii_lowercase().as_str() {
                "retry-after-ms" => if let Some(ms) = parse_numeric_seconds(v) { return Some(detected_at_ms.saturating_add(ms)); },
                "retry-after" => {
                    if let Some(secs) = parse_numeric_seconds(v) { return Some(detected_at_ms.saturating_add(secs.saturating_mul(1_000))); }
                    if let Some(ts) = v.as_str().and_then(|s| parse_retry_after_value(s, detected_at_ms, tz)) { return Some(ts); }
                }
                "x-ratelimit-reset" | "x-ratelimit-reset-requests" => {
                    if let Some(ts) = parse_timestamp_value(v, tz) { return Some(ts); }
                }
                _ => {}
            }
        }
    }
    None
}

fn parse_timestamp_value(val: &Value, tz: i64) -> Option<u64> {
    if let Some(n) = val.as_u64() { return normalize_epoch_ms(n); }
    if let Some(f) = val.as_f64().filter(|f| f.is_finite() && *f > 0.0) { return normalize_epoch_ms(f.round() as u64); }
    let trimmed = val.as_str()?.trim();
    trimmed.parse::<u64>().ok().and_then(normalize_epoch_ms)
        .or_else(|| parse_once_ms(trimmed, tz).ok())
        .or_else(|| parse_http_date_ms(trimmed))
}

fn normalize_epoch_ms(raw: u64) -> Option<u64> {
    (raw > 0).then(|| if raw < 10_000_000_000 { raw.saturating_mul(1_000) } else { raw })
}

fn parse_numeric_seconds(val: &Value) -> Option<u64> {
    if let Some(n) = val.as_u64() { return Some(n); }
    if let Some(f) = val.as_f64().filter(|f| f.is_finite() && *f >= 0.0) { return Some(f.ceil() as u64); }
    let trimmed = val.as_str()?.trim();
    trimmed.parse::<u64>().ok()
        .or_else(|| trimmed.parse::<f64>().ok().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f.ceil() as u64))
}

fn parse_retry_after_value(raw: &str, detected_at_ms: u64, tz: i64) -> Option<u64> {
    let trimmed = raw.trim().trim_end_matches([',', '.', ';', ')']);
    trimmed.parse::<u64>().ok().map(|s| detected_at_ms.saturating_add(s.saturating_mul(1_000)))
        .or_else(|| parse_once_ms(trimmed, tz).ok())
        .or_else(|| parse_http_date_ms(trimmed))
        .or_else(|| parse_relative_duration_ms(trimmed).map(|d| detected_at_ms.saturating_add(d)))
}

pub fn extract_reset_time_from_text(text: &str, detected_at_ms: u64, tz: i64) -> Option<u64> {
    if let Some(ts) = extract_retry_after_header_in_text(text, detected_at_ms, tz) { return Some(ts); }
    if let Some(ts) = extract_iso_timestamp_in_text(text, tz) { return Some(ts); }
    let lower = text.to_ascii_lowercase();
    for marker in ["resets at ", "resets on ", "resets ", "reset at ", "try again at ", "available again at ", "available at "] {
        if let Some(pos) = lower.find(marker) {
            if let Some(ts) = parse_natural_reset_clause(text[pos + marker.len()..].trim(), detected_at_ms, tz) {
                return Some(ts);
            }
        }
    }
    for marker in ["retry in ", "try again in ", "resets in ", "retry after ", "wait "] {
        if let Some(pos) = lower.find(marker) {
            if let Some(dur) = parse_relative_duration_ms(text[pos + marker.len()..].trim()) {
                return Some(detected_at_ms.saturating_add(dur));
            }
        }
    }
    None
}

fn extract_retry_after_header_in_text(text: &str, detected_at_ms: u64, tz: i64) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    if let Some(pos) = lower.find("retry-after-ms") {
        let rest = text[pos + "retry-after-ms".len()..].trim_start_matches([':', '=', ' ']);
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(ms) = digits.parse::<u64>() { return Some(detected_at_ms.saturating_add(ms)); }
    }
    for prefix in ["retry-after", "retry_after_seconds", "retry_after"] {
        if let Some(pos) = lower.find(prefix) {
            let line = text[pos + prefix.len()..].trim_start_matches([':', '=', ' ']).lines().next().unwrap_or("").trim();
            if let Some(ts) = parse_http_date_ms(line) { return Some(ts); }
            let token: String = line.chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | 's' | 'm' | 'h')).collect();
            if let Some(ts) = parse_retry_after_value(&token, detected_at_ms, tz) { return Some(ts); }
        }
    }
    None
}

fn extract_iso_timestamp_in_text(text: &str, default_tz: i64) -> Option<u64> {
    let b = text.as_bytes();
    if b.len() < 16 { return None; }
    for i in 0..=b.len() - 16 {
        if b[i..i + 4].iter().all(u8::is_ascii_digit) && b[i + 4] == b'-'
            && b[i + 5..i + 7].iter().all(u8::is_ascii_digit) && b[i + 7] == b'-'
            && b[i + 8..i + 10].iter().all(u8::is_ascii_digit) && matches!(b[i + 10], b'T' | b't' | b' ')
        {
            let slice = &text[i..];
            let end = slice.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | ':' | '.' | '+' | ' '))).unwrap_or(slice.len());
            let mut cand = slice[..end].trim().trim_end_matches('.');
            if let Some(t) = cand.find(['T', 't']) {
                if let Some(sp) = cand[t..].find(' ') { cand = &cand[..t + sp]; }
            }
            if let Ok(ms) = parse_once_ms(cand, default_tz) { return Some(ms); }
        }
    }
    None
}

fn parse_natural_reset_clause(clause: &str, detected_at_ms: u64, local_tz: i64) -> Option<u64> {
    let trimmed = clause.trim();
    if let Some(rest) = trimmed.strip_prefix("in ").or_else(|| trimmed.strip_prefix("In ")) {
        if let Some(dur) = parse_relative_duration_ms(rest) { return Some(detected_at_ms.saturating_add(dur)); }
    }
    let line = trimmed.lines().next().unwrap_or(trimmed);
    let fragment = line.split(". ").next().unwrap_or(line).trim();
    let (without_tz, tz_offset) = match (fragment.find('('), fragment.find(')')) {
        (Some(o), Some(c)) if c > o => (fragment[..o].trim(), parse_tz_offset_secs(fragment[o + 1..c].trim()).unwrap_or(local_tz)),
        _ => (fragment, local_tz),
    };
    let mut tokens: Vec<&str> = without_tz.split(|c: char| c.is_whitespace() || c == ',').filter(|s| !s.is_empty()).collect();
    let mut final_tz = tz_offset;
    if let Some(off) = tokens.last().and_then(|t| parse_tz_offset_secs(t.trim_end_matches(['.', ';', ')']))) {
        final_tz = off;
        tokens.pop();
    }
    if tokens.is_empty() { return None; }
    let (mut month_day, mut idx) = (None, 0usize);
    if tokens.len() >= 2 {
        if let (Some(m), Some(d)) = (parse_month_name(tokens[0]), parse_day_number(tokens[1])) {
            month_day = Some((m, d)); idx = 2;
        } else if let (Some(d), Some(m)) = (parse_day_number(tokens[0]), parse_month_name(tokens[1])) {
            month_day = Some((m, d)); idx = 2;
        }
    }
    if tokens.get(idx).is_some_and(|t| t.eq_ignore_ascii_case("at")) { idx += 1; }
    let time_tok = *tokens.get(idx)?;
    let (hour, minute) = if tokens.get(idx + 1).is_some_and(|t| matches!(t.trim_end_matches('.').to_ascii_lowercase().as_str(), "am" | "pm")) {
        parse_clock_hm(&format!("{time_tok}{}", tokens[idx + 1].trim_end_matches('.')))?
    } else {
        parse_clock_hm(time_tok.trim_end_matches('.'))?
    };

    let detected_secs = (detected_at_ms / 1_000) as i64;
    let (cur_year, cur_month, cur_day) = civil_from_days((detected_secs + final_tz).div_euclid(86_400));
    let to_utc = |days: i64| days * 86_400 + (hour as i64) * 3_600 + (minute as i64) * 60 - final_tz;
    let target_secs = if let Some((month, day)) = month_day {
        let mut c = to_utc(days_from_civil(cur_year, month, day));
        if c + 43_200 < detected_secs { c = to_utc(days_from_civil(cur_year + 1, month, day)); }
        c
    } else {
        let days = days_from_civil(cur_year, cur_month, cur_day);
        let c = to_utc(days);
        if c <= detected_secs { to_utc(days + 1) } else { c }
    };
    (target_secs > 0).then(|| (target_secs as u64).saturating_mul(1_000))
}

fn parse_clock_hm(raw: &str) -> Option<(u32, u32)> {
    let lower = raw.trim().to_ascii_lowercase();
    let (meridiem, core) = if let Some(s) = lower.strip_suffix("am") { (Some("am"), s) }
        else if let Some(s) = lower.strip_suffix("pm") { (Some("pm"), s) }
        else { (None, lower.as_str()) };
    let mut parts = core.split(':');
    let hour_raw: u32 = parts.next()?.parse().ok()?;
    let minute: u32 = match parts.next() { Some(m) => m.parse().ok()?, None => 0 };
    if minute > 59 { return None; }
    let hour = match meridiem {
        Some("am") if (1..=12).contains(&hour_raw) => if hour_raw == 12 { 0 } else { hour_raw },
        Some("pm") if (1..=12).contains(&hour_raw) => if hour_raw == 12 { 12 } else { hour_raw + 12 },
        None if hour_raw <= 23 => hour_raw,
        _ => return None,
    };
    Some((hour, minute))
}

fn parse_day_number(token: &str) -> Option<u32> {
    let d: u32 = token.trim_matches(|c: char| !c.is_ascii_digit()).parse().ok()?;
    (1..=31).contains(&d).then_some(d)
}

fn parse_month_name(token: &str) -> Option<u32> {
    match token.trim_end_matches('.').to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(1), "feb" | "february" => Some(2), "mar" | "march" => Some(3),
        "apr" | "april" => Some(4), "may" => Some(5), "jun" | "june" => Some(6),
        "jul" | "july" => Some(7), "aug" | "august" => Some(8), "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10), "nov" | "november" => Some(11), "dec" | "december" => Some(12),
        _ => None,
    }
}

fn parse_tz_offset_secs(raw: &str) -> Option<i64> {
    let upper = raw.trim().to_ascii_uppercase();
    match upper.as_str() {
        "UTC" | "GMT" | "Z" | "EUROPE/LONDON" => return Some(0),
        "ASIA/SHANGHAI" | "ASIA/CHONGQING" | "ASIA/HONG_KONG" | "ASIA/SINGAPORE" | "ASIA/TAIPEI" | "HKT" | "SGT" | "CST+8" => return Some(8 * 3_600),
        "ASIA/TOKYO" | "ASIA/SEOUL" | "JST" | "KST" => return Some(9 * 3_600),
        "ASIA/KOLKATA" | "IST" => return Some(5 * 3_600 + 1_800),
        "BST" | "EUROPE/BERLIN" | "EUROPE/PARIS" | "CET" => return Some(3_600),
        "CEST" => return Some(2 * 3_600),
        "AMERICA/NEW_YORK" | "EST" | "CDT" => return Some(-5 * 3_600),
        "EDT" => return Some(-4 * 3_600),
        "AMERICA/CHICAGO" | "MDT" => return Some(-6 * 3_600),
        "AMERICA/DENVER" | "MST" | "PDT" => return Some(-7 * 3_600),
        "AMERICA/LOS_ANGELES" | "PST" => return Some(-8 * 3_600),
        "AUSTRALIA/SYDNEY" | "AEST" => return Some(10 * 3_600),
        "AEDT" => return Some(11 * 3_600),
        _ => {}
    }
    let rest = upper.strip_prefix("UTC").or_else(|| upper.strip_prefix("GMT")).unwrap_or(&upper);
    let (sign, digits) = if let Some(s) = rest.strip_prefix('+') { (1i64, s) } else { (-1i64, rest.strip_prefix('-')?) };
    let mut parts = digits.split(':');
    let h: i64 = parts.next()?.parse().ok()?;
    let m: i64 = match parts.next() { Some(ms) => ms.parse().ok()?, None => 0 };
    (h <= 14 && m <= 59).then_some(sign * (h * 3_600 + m * 60))
}

fn parse_http_date_ms(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    let without_dow = trimmed.find(',').map(|i| trimmed[i + 1..].trim()).unwrap_or(trimmed);
    let parts: Vec<&str> = without_dow.split_whitespace().collect();
    if parts.len() < 5 { return None; }
    let (day, month, year) = (parts[0].parse::<u32>().ok()?, parse_month_name(parts[1])?, parts[2].parse::<i64>().ok()?);
    let mut hms = parts[3].split(':');
    let (hour, minute, second) = (hms.next()?.parse::<u32>().ok()?, hms.next()?.parse::<u32>().ok()?, hms.next()?.parse::<u32>().ok()?);
    let tz_offset = parse_tz_offset_secs(parts[4].trim_end_matches(['.', ';', ')']))?;
    if !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 59 { return None; }
    let utc_secs = days_from_civil(year, month, day) * 86_400 + (hour as i64) * 3_600 + (minute as i64) * 60 + (second as i64) - tz_offset;
    (utc_secs > 0).then(|| (utc_secs as u64).saturating_mul(1_000))
}

fn parse_relative_duration_ms(raw: &str) -> Option<u64> {
    let tokens: Vec<&str> = raw.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';')).filter(|t| !t.is_empty()).collect();
    let (mut total_ms, mut matched, mut i) = (0u64, false, 0usize);
    while i < tokens.len() {
        let tok = tokens[i].trim_end_matches(['.', ')', ']']);
        if tok.eq_ignore_ascii_case("and") { i += 1; continue; }
        let num_len = tok.bytes().take_while(u8::is_ascii_digit).count();
        if num_len == 0 { if matched { break; } else { return None; } }
        let n: u64 = tok[..num_len].parse().ok()?;
        let suffix = tok[num_len..].to_ascii_lowercase();
        let unit_ms = if !suffix.is_empty() {
            unit_to_ms(&suffix)
        } else if let Some(next) = tokens.get(i + 1) {
            let u = unit_to_ms(&next.trim_end_matches(['.', ',', ';', ')', ']']).to_ascii_lowercase());
            if u.is_some() { i += 1; }
            u
        } else { None };
        let Some(mult) = unit_ms else { if matched { break; } else { return None; } };
        total_ms = total_ms.saturating_add(n.saturating_mul(mult));
        matched = true;
        i += 1;
    }
    (matched && total_ms > 0).then_some(total_ms)
}

fn unit_to_ms(unit: &str) -> Option<u64> {
    match unit {
        "ms" | "msec" | "millisecond" | "milliseconds" => Some(1),
        "s" | "sec" | "secs" | "second" | "seconds" => Some(1_000),
        "m" | "min" | "mins" | "minute" | "minutes" => Some(60_000),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(3_600_000),
        "d" | "day" | "days" => Some(86_400_000),
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{BotItemPriority, BotItemStatus};
    use serde_json::json;

    // 2026-04-20T14:00:00Z
    fn fixed_now_ms() -> u64 {
        parse_once_ms("2026-04-20T14:00:00Z", 0).unwrap()
    }

    fn make_item(id: &str, status: BotItemStatus, session_id: Option<&str>) -> BotItem {
        BotItem {
            id: id.into(),
            bot_id: "bot1".into(),
            session_id: session_id.map(str::to_string),
            title: format!("Item {id}"),
            description: String::new(),
            status,
            priority: BotItemPriority::Normal,
            question: None,
            owner_answer: None,
            answer_delivery: None,
            artifacts: Vec::new(),
            updates: Vec::new(),
            created_at: 100,
            updated_at: 100,
            resolved_at: None,
            source_bot_id: None,
            source_bot_name: None,
            wait_kind: None,
            wait_reason: None,
            resume_at: None,
            links: Vec::new(),
            kind: crate::types::BotItemKind::Task,
            snoozed_until: None,
            waiting_check_back_at: None,
            extra: serde_json::Map::new(),
        }
    }

    #[test]
    fn claude_rate_limit_event_and_text_parsing() {
        let now = fixed_now_ms();
        let expected_5pm_utc = parse_once_ms("2026-04-20T17:00:00Z", 0).unwrap();

        // Allowed warning must NOT trigger a stop.
        let allowed = json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "allowed_warning",
                "resetsAt": expected_5pm_utc / 1000
            }
        });
        assert!(detect_usage_limit_from_json(BotAgent::Claude, &allowed, now, 0).is_none());

        // Rejected event with epoch seconds resetsAt.
        let rejected = json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "rejected",
                "resetsAt": expected_5pm_utc / 1000,
                "message": "You've hit your limit · resets 5pm (UTC)"
            }
        });
        let hit = detect_usage_limit_from_json(BotAgent::Claude, &rejected, now, 0).unwrap();
        assert_eq!(hit.agent, BotAgent::Claude);
        assert_eq!(hit.reset_at, expected_5pm_utc);
        assert!(!hit.reset_estimated);

        // Text-only Claude phrasing with clock + timezone.
        let text_hit = detect_usage_limit_from_text(
            BotAgent::Claude,
            "You've hit your limit · resets 5pm (UTC)",
            now,
            0,
        )
        .unwrap();
        assert_eq!(text_hit.reset_at, expected_5pm_utc);
        assert!(!text_hit.reset_estimated);

        // Time-of-day already past in UTC rolls forward to next day (10am UTC -> Apr 21 10:00Z).
        let next_day_hit = detect_usage_limit_from_text(
            BotAgent::Claude,
            "You've hit your limit · resets 10:30am (UTC)",
            now,
            0,
        )
        .unwrap();
        assert_eq!(
            next_day_hit.reset_at,
            parse_once_ms("2026-04-21T10:30:00Z", 0).unwrap()
        );
        assert!(!next_day_hit.reset_estimated);

        // Asia/Shanghai timezone conversion: 2026-04-20 14:00Z = 22:00 CST; 23:30 CST = 15:30Z.
        let cn_hit = detect_usage_limit_from_text(
            BotAgent::Claude,
            "You've hit your limit · resets 11:30pm (Asia/Shanghai)",
            now,
            0,
        )
        .unwrap();
        assert_eq!(
            cn_hit.reset_at,
            parse_once_ms("2026-04-20T15:30:00Z", 0).unwrap()
        );

        // Unparseable reset time falls back to detected_at + 15min.
        let fallback = detect_usage_limit_from_text(
            BotAgent::Claude,
            "You've hit your limit. Please try again later.",
            now,
            0,
        )
        .unwrap();
        assert_eq!(fallback.reset_at, now + FALLBACK_RESET_DELAY_MS);
        assert!(fallback.reset_estimated);
    }

    #[test]
    fn codex_turn_failed_usage_limit_and_retry_after_parsing() {
        let now = fixed_now_ms();
        let reset_ts_secs = (now / 1_000) + 1_800; // +30m

        let by_resets_at = json!({
            "method": "turn/failed",
            "params": {
                "error": {
                    "codexErrorInfo": "usageLimitExceeded",
                    "message": "You have reached your Codex usage limit.",
                    "resets_at": reset_ts_secs
                }
            }
        });
        let hit = detect_usage_limit_from_json(BotAgent::Codex, &by_resets_at, now, 0).unwrap();
        assert_eq!(hit.agent, BotAgent::Codex);
        assert_eq!(hit.reset_at, reset_ts_secs * 1_000);
        assert!(!hit.reset_estimated);

        let by_retry_after = json!({
            "method": "turn/failed",
            "params": {
                "error": {
                    "code": "rate_limit",
                    "message": "Too many requests",
                    "retry_after_seconds": 120
                }
            }
        });
        let hit2 = detect_usage_limit_from_json(BotAgent::Codex, &by_retry_after, now, 0).unwrap();
        assert_eq!(hit2.reset_at, now + 120_000);
        assert!(!hit2.reset_estimated);

        // Non-limit failure must NOT trigger a stop.
        let unrelated = json!({
            "method": "turn/failed",
            "params": {
                "error": {
                    "code": "invalid_request",
                    "message": "Unknown tool name"
                }
            }
        });
        assert!(detect_usage_limit_from_json(BotAgent::Codex, &unrelated, now, 0).is_none());
    }

    #[test]
    fn pi_429_retry_after_and_quota_parsing() {
        let now = fixed_now_ms();

        // Structured error with HTTP 429 and Retry-After header.
        let pi_429 = json!({
            "type": "error",
            "status": 429,
            "message": "Too Many Requests",
            "headers": {
                "Retry-After": "95"
            }
        });
        let hit = detect_usage_limit_from_json(BotAgent::Pi, &pi_429, now, 0).unwrap();
        assert_eq!(hit.agent, BotAgent::Pi);
        assert_eq!(hit.reset_at, now + 95_000);
        assert!(!hit.reset_estimated);

        // Pi message_end error with HTTP-date Retry-After in errorMessage.
        let pi_http_date = json!({
            "type": "message_end",
            "message": {
                "stopReason": "error",
                "errorMessage": "HTTP 429 Too Many Requests (Retry-After: Mon, 20 Apr 2026 14:45:00 GMT)"
            }
        });
        let hit_date = detect_usage_limit_from_json(BotAgent::Pi, &pi_http_date, now, 0).unwrap();
        assert_eq!(
            hit_date.reset_at,
            parse_once_ms("2026-04-20T14:45:00Z", 0).unwrap()
        );
        assert!(!hit_date.reset_estimated);

        // Quota error without explicit reset time falls back to +15min.
        let pi_quota = detect_usage_limit_from_text(
            BotAgent::Pi,
            "Error: RESOURCE_EXHAUSTED: You exceeded your current quota.",
            now,
            0,
        )
        .unwrap();
        assert_eq!(pi_quota.reset_at, now + FALLBACK_RESET_DELAY_MS);
        assert!(pi_quota.reset_estimated);
    }

    #[test]
    fn recompute_waits_all_limited_protects_manual_and_recovers_on_partial() {
        let now = fixed_now_ms();
        let mut reg = UsageLimitRegistry::default();

        let mut working_multi = make_item("item-multi", BotItemStatus::Working, Some("s1"));
        let mut manual_wait = make_item("item-manual", BotItemStatus::Waiting, Some("s1"));
        manual_wait.wait_kind = Some(BotItemWaitKind::Manual);
        manual_wait.wait_reason = Some("Waiting for stakeholder".into());
        let legacy_manual_wait = make_item("item-legacy", BotItemStatus::Waiting, Some("s1"));
        // legacy_manual_wait.wait_kind is None -> must also be treated as manual and never overwritten.

        let mut items = vec![working_multi.clone(), manual_wait, legacy_manual_wait];

        // Map item-multi to two active workers w1 and w2.
        let resolve = |item: &BotItem| -> Vec<String> {
            if item.id == "item-multi" {
                vec!["w1".into(), "w2".into()]
            } else {
                vec!["s1".into()]
            }
        };

        // Only w1 is limited -> item-multi MUST stay Working.
        reg.record_stop(
            "w1",
            Some("bot1".into()),
            DetectedUsageLimit {
                agent: BotAgent::Claude,
                reset_at: now + 600_000,
                reset_estimated: false,
                reason: "w1 limit".into(),
            },
            now,
        );
        reg.record_stop(
            "s1",
            Some("bot1".into()),
            DetectedUsageLimit {
                agent: BotAgent::Claude,
                reset_at: now + 600_000,
                reset_estimated: false,
                reason: "s1 limit".into(),
            },
            now,
        );
        let changed = recompute_usage_limit_waits(&mut items, resolve, &reg, now);
        assert!(changed.is_empty());
        assert_eq!(items[0].status, BotItemStatus::Working);
        assert_eq!(items[1].status, BotItemStatus::Waiting);
        assert_eq!(items[1].wait_kind, Some(BotItemWaitKind::Manual));
        assert_eq!(items[2].status, BotItemStatus::Waiting);
        assert_eq!(items[2].wait_kind, None);

        // Now w2 ALSO hits limit -> ALL targets for item-multi are limited -> Waiting(UsageLimit).
        reg.record_stop(
            "w2",
            Some("bot1".into()),
            DetectedUsageLimit {
                agent: BotAgent::Claude,
                reset_at: now + 300_000, // earlier than w1
                reset_estimated: false,
                reason: "w2 limit".into(),
            },
            now,
        );
        let changed2 = recompute_usage_limit_waits(&mut items, resolve, &reg, now + 10);
        assert_eq!(changed2, vec!["item-multi".to_string()]);
        assert_eq!(items[0].status, BotItemStatus::Waiting);
        assert_eq!(items[0].wait_kind, Some(BotItemWaitKind::UsageLimit));
        assert_eq!(items[0].resume_at, Some(now + 300_000));
        assert_eq!(items[0].wait_reason.as_deref(), Some("w2 limit"));
        // Manual waits stay completely untouched.
        assert_eq!(items[1].wait_kind, Some(BotItemWaitKind::Manual));
        assert_eq!(
            items[1].wait_reason.as_deref(),
            Some("Waiting for stakeholder")
        );
        assert_eq!(items[2].wait_kind, None);

        // Partial recovery: w2 clears while w1 is still limited -> item-multi switches back to Working!
        reg.clear_stop("w2");
        reg.clear_stop("s1");
        let changed3 = recompute_usage_limit_waits(&mut items, resolve, &reg, now + 20);
        assert_eq!(changed3, vec!["item-multi".to_string()]);
        assert_eq!(items[0].status, BotItemStatus::Working);
        assert_eq!(items[0].wait_kind, None);
        assert_eq!(items[0].wait_reason, None);
        assert_eq!(items[0].resume_at, None);
        // Manual waits STILL stay Waiting even after s1 cleared!
        assert_eq!(items[1].status, BotItemStatus::Waiting);
        assert_eq!(items[1].wait_kind, Some(BotItemWaitKind::Manual));
        assert_eq!(items[2].status, BotItemStatus::Waiting);
        assert_eq!(items[2].wait_kind, None);

        working_multi.status = BotItemStatus::Done;
        let mut done_items = vec![working_multi];
        assert!(recompute_usage_limit_waits(&mut done_items, |_| vec!["w1".into()], &reg, now).is_empty());
    }

    #[test]
    fn registry_due_jitter_in_flight_backoff_and_max_attempts() {
        let now = fixed_now_ms();
        let reset_at = now + 60_000;
        let mut reg = UsageLimitRegistry::default();
        let stop = reg.record_stop(
            "s1",
            Some("bot1".into()),
            DetectedUsageLimit {
                agent: BotAgent::Pi,
                reset_at,
                reset_estimated: false,
                reason: "429".into(),
            },
            now,
        );
        let eff = stop.effective_resume_at();
        assert!(eff >= reset_at + RESUME_JITTER_MIN_MS);
        assert!(eff <= reset_at + RESUME_JITTER_MAX_MS);

        // Not due right at reset_at before jitter elapses.
        assert!(reg.due_for_resume(reset_at, |_| true).is_empty());
        // Not due when auto_resume is disabled for this bot.
        assert!(reg.due_for_resume(eff, |_| false).is_empty());
        // Due once jitter elapses and auto_resume is enabled.
        assert_eq!(reg.due_for_resume(eff, |_| true).len(), 1);

        // Attempt 1: mark in flight -> blocks concurrent ticks.
        let a1 = reg.mark_resume_started("s1", eff).unwrap();
        assert_eq!(a1.resume_attempts, 1);
        assert!(reg.due_for_resume(eff + 10_000, |_| true).is_empty());

        // Attempt 1 fails -> backoff 1m.
        let f1 = reg.mark_resume_failed("s1", eff).unwrap();
        assert_eq!(f1.effective_resume_at(), eff + 60_000);
        assert!(reg.due_for_resume(eff + 59_999, |_| true).is_empty());
        assert_eq!(reg.due_for_resume(eff + 60_000, |_| true).len(), 1);

        // Attempt 2 fails -> backoff 2m.
        let t2 = eff + 60_000;
        reg.mark_resume_started("s1", t2).unwrap();
        let f2 = reg.mark_resume_failed("s1", t2).unwrap();
        assert_eq!(f2.resume_attempts, 2);
        assert_eq!(f2.effective_resume_at(), t2 + 120_000);

        // Attempt 3 fails -> exhausted (resume_attempts == 3) -> no longer due!
        let t3 = t2 + 120_000;
        reg.mark_resume_started("s1", t3).unwrap();
        let f3 = reg.mark_resume_failed("s1", t3).unwrap();
        assert_eq!(f3.resume_attempts, 3);
        assert!(f3.is_exhausted());
        assert!(reg.due_for_resume(t3 + 3_600_000, |_| true).is_empty());
    }
}
