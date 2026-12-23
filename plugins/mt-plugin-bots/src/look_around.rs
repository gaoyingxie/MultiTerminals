//! Proactive read-only patrol (`Look around`), `Up next` suggestion store, and RAII execution-policy registry.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use mt_host::execution_policy::{check_http_route, SessionExecutionPolicy};
use mt_host::lock::LockOrRecover;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::cron::dow_from_days;
use super::store::{encode_collection_slice, load_resilient_object, save_resilient_object, take_resilient_array};
use super::types::{BotItemPriority, BotLinkedProject, BOTS_STORE_VERSION};

pub const ALLOWED_EVERY_HOURS: &[u32] = &[2, 4, 8, 24];
pub const DEFAULT_EVERY_HOURS: u32 = 4;
pub const DEFAULT_START_HOUR: u8 = 8;
pub const DEFAULT_END_HOUR: u8 = 20;
pub const LOOK_RECENT_MS: u64 = 60 * 60 * 1000;
pub const SUGGESTION_DEDUP_WINDOW_MS: u64 = 7 * 24 * 60 * 60 * 1000;
pub const MAX_SUGGESTIONS_RETAINED: usize = 200;
pub const MAX_SUGGESTIONS_PER_RUN: usize = 3;
pub const SUGGESTIONS_FILE: &str = "suggestions.json";
pub const QUIET_REPLY_TOKEN: &str = "NO_REPLY";

const MS_PER_MINUTE: u64 = 60 * 1000;
const MS_PER_HOUR: u64 = 60 * MS_PER_MINUTE;
const MS_PER_DAY: u64 = 24 * MS_PER_HOUR;
const MAX_PROMPT_DEDUP_TITLES: usize = 50;

static SUGGESTION_SEQ: AtomicU64 = AtomicU64::new(1);

fn default_every_hours() -> u32 { DEFAULT_EVERY_HOURS }
fn default_start_hour() -> u8 { DEFAULT_START_HOUR }
fn default_end_hour() -> u8 { DEFAULT_END_HOUR }
fn default_true() -> bool { true }
fn default_suggestion_priority() -> BotItemPriority { BotItemPriority::Normal }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotLookAroundConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_every_hours")]
    pub every_hours: u32,
    #[serde(default = "default_start_hour")]
    pub start_hour: u8,
    #[serde(default = "default_end_hour")]
    pub end_hour: u8,
    #[serde(default = "default_true")]
    pub weekdays_only: bool,
    #[serde(default)]
    pub armed_at: Option<u64>,
    #[serde(default)]
    pub last_seen_at: Option<u64>,
    #[serde(default)]
    pub last_manual_run_at: Option<u64>,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Default for BotLookAroundConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            every_hours: DEFAULT_EVERY_HOURS,
            start_hour: DEFAULT_START_HOUR,
            end_hour: DEFAULT_END_HOUR,
            weekdays_only: true,
            armed_at: None,
            last_seen_at: None,
            last_manual_run_at: None,
            extra: serde_json::Map::new(),
        }
    }
}

impl BotLookAroundConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !ALLOWED_EVERY_HOURS.contains(&self.every_hours) {
            return Err(format!("every_hours must be one of {:?}, got {}", ALLOWED_EVERY_HOURS, self.every_hours));
        }
        if self.start_hour > 23 {
            return Err(format!("start_hour must be in 0..=23, got {}", self.start_hour));
        }
        if !(1..=24).contains(&self.end_hour) {
            return Err(format!("end_hour must be in 1..=24, got {}", self.end_hour));
        }
        if self.start_hour == self.end_hour {
            return Err(format!("start_hour and end_hour cannot be equal ({}): window would be empty", self.start_hour));
        }
        Ok(())
    }

    pub fn normalized(&self) -> Self {
        let mut out = self.clone();
        out.every_hours = match out.every_hours {
            0 => DEFAULT_EVERY_HOURS,
            1..=2 => 2,
            3..=6 => 4,
            7..=16 => 8,
            _ => 24,
        };
        out.start_hour = out.start_hour.min(23);
        out.end_hour = out.end_hour.clamp(1, 24);
        if out.start_hour == out.end_hour {
            out.end_hour = out.start_hour + 1;
        }
        out
    }

    fn window_hours(&self) -> u64 {
        if self.start_hour < self.end_hour { (self.end_hour - self.start_hour) as u64 } else { (24 - self.start_hour + self.end_hour) as u64 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotSuggestionStatus {
    #[default]
    Open,
    Started,
    Dismissed,
    #[serde(other)]
    Unknown,
}

impl BotSuggestionStatus {
    pub fn is_resolved(self) -> bool { matches!(self, Self::Started | Self::Dismissed) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotSuggestion {
    pub id: String,
    pub bot_id: String,
    pub title: String,
    #[serde(default)]
    pub rationale: String,
    pub fingerprint: String,
    #[serde(default = "default_suggestion_priority")]
    pub priority: BotItemPriority,
    #[serde(default)]
    pub status: BotSuggestionStatus,
    #[serde(default)]
    pub project_path: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub resolved_at: Option<u64>,
    #[serde(default)]
    pub started_item_id: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPolicy {
    ReadOnly,
    MemoryOnly,
}

impl ExecutionPolicy {
    pub fn refusal_message(self) -> &'static str { SessionExecutionPolicy::from(self).refusal_message() }
    pub fn check_http_route(self, method: &str, path: &str) -> Result<(), &'static str> {
        check_http_route(self.into(), method, path)
    }
}

impl From<ExecutionPolicy> for SessionExecutionPolicy {
    fn from(value: ExecutionPolicy) -> Self {
        match value {
            ExecutionPolicy::ReadOnly => SessionExecutionPolicy::ReadOnly,
            ExecutionPolicy::MemoryOnly => SessionExecutionPolicy::MemoryOnly,
        }
    }
}

impl TryFrom<SessionExecutionPolicy> for ExecutionPolicy {
    type Error = &'static str;
    fn try_from(value: SessionExecutionPolicy) -> Result<Self, Self::Error> {
        match value {
            SessionExecutionPolicy::ReadOnly => Ok(Self::ReadOnly),
            SessionExecutionPolicy::MemoryOnly => Ok(Self::MemoryOnly),
            SessionExecutionPolicy::Full => Err("SessionExecutionPolicy::Full is unrestricted and cannot be registered"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotLookAroundSessionPolicy {
    pub session_id: String,
    pub bot_id: String,
    pub mode: ExecutionPolicy,
    pub registered_at: u64,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone)]
struct RegisteredPolicyEntry {
    generation: u64,
    policy: BotLookAroundSessionPolicy,
}

#[derive(Debug, Default)]
struct RegistryState {
    next_generation: u64,
    entries: HashMap<String, RegisteredPolicyEntry>,
}

#[derive(Debug, Default)]
pub struct ActivePolicyRegistry {
    state: Mutex<RegistryState>,
}

impl ActivePolicyRegistry {
    pub fn new() -> Self { Self::default() }

    pub fn register(&self, policy: BotLookAroundSessionPolicy) -> Result<(), String> {
        self.register_with_generation(policy).map(|_| ())
    }

    pub fn register_guard(
        self: &Arc<Self>,
        session_id: impl Into<String>,
        bot_id: impl Into<String>,
        mode: ExecutionPolicy,
        registered_at: u64,
    ) -> Result<PolicyGuard, String> {
        PolicyGuard::new(Arc::clone(self), BotLookAroundSessionPolicy {
            session_id: session_id.into(),
            bot_id: bot_id.into(),
            mode,
            registered_at,
            extra: serde_json::Map::new(),
        })
    }

    pub fn unregister(&self, session_id: &str) -> Option<BotLookAroundSessionPolicy> {
        let key = session_id.trim();
        (!key.is_empty()).then(|| self.state.lock_or_recover().entries.remove(key).map(|e| e.policy)).flatten()
    }

    pub fn policy_for_session(&self, session_id: &str) -> Option<BotLookAroundSessionPolicy> {
        let key = session_id.trim();
        (!key.is_empty()).then(|| self.state.lock_or_recover().entries.get(key).map(|e| e.policy.clone())).flatten()
    }

    pub fn session_execution_policy(&self, session_id: &str) -> SessionExecutionPolicy {
        self.policy_for_session(session_id).map(|e| e.mode.into()).unwrap_or(SessionExecutionPolicy::Full)
    }

    pub fn check_http_route(&self, session_id: Option<&str>, method: &str, path: &str) -> Result<(), &'static str> {
        let policy = session_id.map(|id| self.session_execution_policy(id)).unwrap_or(SessionExecutionPolicy::Full);
        check_http_route(policy, method, path)
    }

    pub fn active_count(&self) -> usize { self.state.lock_or_recover().entries.len() }

    pub fn list_active(&self) -> Vec<BotLookAroundSessionPolicy> {
        let mut out: Vec<_> = self.state.lock_or_recover().entries.values().map(|e| e.policy.clone()).collect();
        out.sort_by(|a, b| a.registered_at.cmp(&b.registered_at).then_with(|| a.session_id.cmp(&b.session_id)));
        out
    }

    fn register_with_generation(&self, mut policy: BotLookAroundSessionPolicy) -> Result<(u64, BotLookAroundSessionPolicy), String> {
        let trimmed_session = policy.session_id.trim().to_string();
        if trimmed_session.is_empty() { return Err("session_id cannot be empty".into()); }
        let trimmed_bot = policy.bot_id.trim().to_string();
        if trimmed_bot.is_empty() { return Err("bot_id cannot be empty".into()); }
        policy.session_id = trimmed_session.clone();
        policy.bot_id = trimmed_bot;

        let mut guard = self.state.lock_or_recover();
        guard.next_generation = guard.next_generation.wrapping_add(1).max(1);
        let generation = guard.next_generation;
        guard.entries.insert(trimmed_session, RegisteredPolicyEntry { generation, policy: policy.clone() });
        Ok((generation, policy))
    }

    fn unregister_if_generation(&self, session_id: &str, generation: u64) {
        let mut guard = self.state.lock_or_recover();
        if guard.entries.get(session_id).is_some_and(|e| e.generation == generation) {
            guard.entries.remove(session_id);
        }
    }
}

#[derive(Debug)]
pub struct PolicyGuard {
    registry: Arc<ActivePolicyRegistry>,
    generation: u64,
    policy: BotLookAroundSessionPolicy,
    released: bool,
}

impl PolicyGuard {
    pub fn new(registry: Arc<ActivePolicyRegistry>, policy: BotLookAroundSessionPolicy) -> Result<Self, String> {
        let (generation, policy) = registry.register_with_generation(policy)?;
        Ok(Self { registry, generation, policy, released: false })
    }

    pub fn policy(&self) -> &BotLookAroundSessionPolicy { &self.policy }
    pub fn release(mut self) { self.unregister_once(); }

    fn unregister_once(&mut self) {
        if !self.released {
            self.released = true;
            self.registry.unregister_if_generation(&self.policy.session_id, self.generation);
        }
    }
}

impl Drop for PolicyGuard {
    fn drop(&mut self) { self.unregister_once(); }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookAroundDecision {
    Due, Disabled, NotArmed, AlreadyRunning, DeferredUntil(u64),
    SkippedRecentManual, OutsideWindow, AlreadyRanInSlot,
}

impl LookAroundDecision {
    pub fn is_due(self) -> bool { matches!(self, Self::Due) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowSlot {
    pub window_day: i64,
    pub slot_index: u32,
    pub slot_start_utc_ms: u64,
    pub slot_end_utc_ms: u64,
}

fn is_weekday(local_day: i64) -> bool { (1..=5).contains(&dow_from_days(local_day)) }
fn tz_offset_ms(tz_offset_minutes: i32) -> i128 { (tz_offset_minutes as i128) * (MS_PER_MINUTE as i128) }

pub const STAGGER_WINDOW_MINUTES: u64 = 60;

/// Deterministic per-bot minute offset (0..=59) within each scheduling hour.
pub fn bot_stagger_minute(bot_id: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bot_id.as_bytes() {
        hash = (hash ^ (*byte as u64)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash % STAGGER_WINDOW_MINUTES
}

fn active_slot_at_with_stagger(
    cfg: &BotLookAroundConfig,
    now_ms: u64,
    tz_offset_minutes: i32,
    stagger_minutes: u64,
) -> Option<WindowSlot> {
    let cfg = cfg.normalized();
    let offset_ms = tz_offset_ms(tz_offset_minutes);
    let stagger_ms = (stagger_minutes % STAGGER_WINDOW_MINUTES) * MS_PER_MINUTE;
    let local_ms = (now_ms as i128) + offset_ms;
    let local_day = local_ms.div_euclid(MS_PER_DAY as i128) as i64;
    let ms_of_day = local_ms.rem_euclid(MS_PER_DAY as i128) as u64;
    let (start_ms, end_ms) = ((cfg.start_hour as u64) * MS_PER_HOUR, (cfg.end_hour as u64) * MS_PER_HOUR);
    let window_day = if cfg.start_hour < cfg.end_hour {
        (ms_of_day >= start_ms && ms_of_day < end_ms).then_some(local_day)?
    } else if ms_of_day >= start_ms {
        local_day
    } else if ms_of_day < end_ms {
        local_day - 1
    } else {
        return None;
    };
    if cfg.weekdays_only && !is_weekday(window_day) {
        return None;
    }
    let window_start_local = (window_day as i128) * (MS_PER_DAY as i128) + (start_ms as i128);
    let window_end_local = window_start_local + ((cfg.window_hours() * MS_PER_HOUR) as i128);
    let effective_start_local = window_start_local + (stagger_ms as i128);
    if local_ms < effective_start_local || local_ms >= window_end_local {
        return None;
    }
    let every_ms = (cfg.every_hours as u64) * MS_PER_HOUR;
    let slot_index = ((local_ms - effective_start_local) as u64 / every_ms) as u32;
    let slot_start_local = effective_start_local + (slot_index as i128) * (every_ms as i128);
    let slot_end_local = (slot_start_local + (every_ms as i128)).min(window_end_local);
    Some(WindowSlot {
        window_day,
        slot_index,
        slot_start_utc_ms: (slot_start_local - offset_ms).max(0) as u64,
        slot_end_utc_ms: (slot_end_local - offset_ms).max(0) as u64,
    })
}

pub fn active_slot_at(cfg: &BotLookAroundConfig, now_ms: u64, tz_offset_minutes: i32) -> Option<WindowSlot> {
    active_slot_at_with_stagger(cfg, now_ms, tz_offset_minutes, 0)
}

pub fn active_slot_at_for_bot(
    cfg: &BotLookAroundConfig,
    bot_id: &str,
    now_ms: u64,
    tz_offset_minutes: i32,
) -> Option<WindowSlot> {
    active_slot_at_with_stagger(cfg, now_ms, tz_offset_minutes, bot_stagger_minute(bot_id))
}

fn is_due_with_stagger(
    cfg: &BotLookAroundConfig,
    now_ms: u64,
    tz_offset_minutes: i32,
    usage_limit_reset_at: Option<u64>,
    running: bool,
    stagger_minutes: u64,
) -> LookAroundDecision {
    if !cfg.enabled { return LookAroundDecision::Disabled; }
    if cfg.armed_at.is_none() { return LookAroundDecision::NotArmed; }
    if running { return LookAroundDecision::AlreadyRunning; }
    if let Some(reset_at) = usage_limit_reset_at.filter(|&t| t > now_ms) {
        return LookAroundDecision::DeferredUntil(reset_at);
    }
    if cfg.last_manual_run_at.is_some_and(|t| now_ms.saturating_sub(t) < LOOK_RECENT_MS) {
        return LookAroundDecision::SkippedRecentManual;
    }
    let cfg = cfg.normalized();
    let Some(current_slot) = active_slot_at_with_stagger(&cfg, now_ms, tz_offset_minutes, stagger_minutes) else {
        return LookAroundDecision::OutsideWindow;
    };
    if let Some(last_seen) = cfg.last_seen_at {
        if now_ms.saturating_sub(last_seen) < (cfg.every_hours as u64) * MS_PER_HOUR {
            return LookAroundDecision::AlreadyRanInSlot;
        }
        if active_slot_at_with_stagger(&cfg, last_seen, tz_offset_minutes, stagger_minutes)
            .is_some_and(|s| s.window_day == current_slot.window_day && s.slot_index == current_slot.slot_index)
        {
            return LookAroundDecision::AlreadyRanInSlot;
        }
    }
    LookAroundDecision::Due
}

pub fn is_due(
    cfg: &BotLookAroundConfig,
    now_ms: u64,
    tz_offset_minutes: i32,
    usage_limit_reset_at: Option<u64>,
    running: bool,
) -> LookAroundDecision {
    is_due_with_stagger(cfg, now_ms, tz_offset_minutes, usage_limit_reset_at, running, 0)
}

pub fn is_due_for_bot(
    cfg: &BotLookAroundConfig,
    bot_id: &str,
    now_ms: u64,
    tz_offset_minutes: i32,
    usage_limit_reset_at: Option<u64>,
    running: bool,
) -> LookAroundDecision {
    is_due_with_stagger(
        cfg,
        now_ms,
        tz_offset_minutes,
        usage_limit_reset_at,
        running,
        bot_stagger_minute(bot_id),
    )
}

#[cfg(test)]
fn next_due_at_with_stagger(
    cfg: &BotLookAroundConfig,
    now_ms: u64,
    tz_offset_minutes: i32,
    usage_limit_reset_at: Option<u64>,
    stagger_minutes: u64,
) -> Option<u64> {
    if !cfg.enabled || cfg.armed_at.is_none() { return None; }
    let cfg = cfg.normalized();
    let every_ms = (cfg.every_hours as u64) * MS_PER_HOUR;
    let offset_ms = tz_offset_ms(tz_offset_minutes);
    let stagger_ms = (stagger_minutes % STAGGER_WINDOW_MINUTES) * MS_PER_MINUTE;
    let mut candidate = now_ms.max(usage_limit_reset_at.unwrap_or(0));
    if let Some(manual_at) = cfg.last_manual_run_at {
        candidate = candidate.max(manual_at.saturating_add(LOOK_RECENT_MS));
    }
    let last_slot = cfg.last_seen_at.and_then(|last| {
        active_slot_at_with_stagger(&cfg, last, tz_offset_minutes, stagger_minutes)
    });
    if let Some(last_seen) = cfg.last_seen_at {
        candidate = candidate.max(last_seen.saturating_add(every_ms));
        if let Some(slot) = last_slot {
            candidate = candidate.max(slot.slot_end_utc_ms);
        }
    }
    let start_ms = (cfg.start_hour as u64) * MS_PER_HOUR;
    let start_with_stagger_ms = start_ms + stagger_ms;
    for _ in 0..14 {
        if let Some(slot) = active_slot_at_with_stagger(&cfg, candidate, tz_offset_minutes, stagger_minutes) {
            if last_slot.is_some_and(|p| p.window_day == slot.window_day && p.slot_index == slot.slot_index) {
                candidate = slot.slot_end_utc_ms.max(candidate.saturating_add(1));
                continue;
            }
            return Some(candidate);
        }
        let local_ms = (candidate as i128) + offset_ms;
        let local_day = local_ms.div_euclid(MS_PER_DAY as i128) as i64;
        let ms_of_day = local_ms.rem_euclid(MS_PER_DAY as i128) as u64;
        let mut next_day = if ms_of_day < start_with_stagger_ms { local_day } else { local_day + 1 };
        if cfg.weekdays_only {
            while !is_weekday(next_day) { next_day += 1; }
        }
        let next_utc = (next_day as i128) * (MS_PER_DAY as i128) + (start_with_stagger_ms as i128) - offset_ms;
        candidate = if next_utc < 0 {
            candidate.saturating_add(MS_PER_DAY)
        } else {
            u64::try_from(next_utc).ok()?.max(candidate.saturating_add(1))
        };
    }
    None
}

#[cfg(test)]
pub fn next_due_at(
    cfg: &BotLookAroundConfig,
    now_ms: u64,
    tz_offset_minutes: i32,
    usage_limit_reset_at: Option<u64>,
) -> Option<u64> {
    next_due_at_with_stagger(cfg, now_ms, tz_offset_minutes, usage_limit_reset_at, 0)
}

#[cfg(test)]
pub fn next_due_at_for_bot(
    cfg: &BotLookAroundConfig,
    bot_id: &str,
    now_ms: u64,
    tz_offset_minutes: i32,
    usage_limit_reset_at: Option<u64>,
) -> Option<u64> {
    next_due_at_with_stagger(
        cfg,
        now_ms,
        tz_offset_minutes,
        usage_limit_reset_at,
        bot_stagger_minute(bot_id),
    )
}

pub fn compute_fingerprint(title: &str, project_path: Option<&str>) -> String {
    let norm_title = normalize_text_for_fingerprint(title);
    let norm_project = project_path.map(normalize_project_path).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(norm_title.as_bytes());
    hasher.update([0u8]);
    hasher.update(norm_project.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

pub fn resolve_fingerprint(explicit: Option<&str>, title: &str, project_path: Option<&str>) -> String {
    explicit.map(str::trim).filter(|s| !s.is_empty()).map(str::to_lowercase)
        .unwrap_or_else(|| compute_fingerprint(title, project_path))
}

fn normalize_text_for_fingerprint(raw: &str) -> String {
    let (mut out, mut need_space) = (String::with_capacity(raw.len()), false);
    for ch in raw.to_lowercase().chars() {
        if ch.is_alphanumeric() {
            if need_space && !out.is_empty() { out.push(' '); }
            out.push(ch);
            need_space = false;
        } else {
            need_space = true;
        }
    }
    out
}

fn normalize_project_path(raw: &str) -> String {
    let mut normalized = raw.trim().replace('\\', "/").to_lowercase();
    while normalized.len() > 1 && normalized.ends_with('/') && !normalized.ends_with(":/") {
        normalized.pop();
    }
    normalized
}

fn dedup_reference_ts(s: &BotSuggestion) -> u64 {
    s.resolved_at.unwrap_or(s.updated_at).max(s.created_at)
}

#[cfg(test)]
fn priority_rank(priority: BotItemPriority) -> u8 {
    match priority {
        BotItemPriority::Urgent => 0, BotItemPriority::High => 1,
        BotItemPriority::Normal => 2, BotItemPriority::Low => 3,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordSuggestionInput {
    pub bot_id: String,
    pub title: String,
    #[serde(default)]
    pub rationale: String,
    #[serde(default)]
    pub fingerprint: Option<String>,
    #[serde(default = "default_suggestion_priority")]
    pub priority: BotItemPriority,
    #[serde(default)]
    pub project_path: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordSuggestionResult {
    Added(Box<BotSuggestion>),
    Deduplicated(String),
}

#[derive(Debug, Clone)]
pub struct SuggestionStore {
    path: PathBuf,
    version: u32,
    suggestions: Vec<BotSuggestion>,
    preserved_suggestions: Vec<serde_json::Value>,
    extra: serde_json::Map<String, serde_json::Value>,
}

impl SuggestionStore {
    pub fn open(bot_home: impl Into<PathBuf>) -> Self {
        Self::open_file(bot_home.into().join(SUGGESTIONS_FILE))
    }

    pub fn open_file(path: PathBuf) -> Self {
        let Some(mut obj) = load_resilient_object(&path, SUGGESTIONS_FILE, BOTS_STORE_VERSION, None) else {
            return Self {
                path, version: BOTS_STORE_VERSION,
                suggestions: Vec::new(), preserved_suggestions: Vec::new(), extra: serde_json::Map::new(),
            };
        };
        let decoded = take_resilient_array::<BotSuggestion>(&mut obj.map, "suggestions", SUGGESTIONS_FILE);
        Self {
            path,
            version: obj.version.max(BOTS_STORE_VERSION),
            suggestions: decoded.items,
            preserved_suggestions: decoded.preserved_raw,
            extra: obj.map,
        }
    }

    pub fn path(&self) -> &Path { &self.path }
    pub fn list_all(&self) -> &[BotSuggestion] { &self.suggestions }
    pub fn get(&self, id: &str) -> Option<&BotSuggestion> { self.suggestions.iter().find(|s| s.id == id) }

    #[cfg(test)]
    pub fn preserved_count(&self) -> usize { self.preserved_suggestions.len() }

    #[cfg(test)]
    pub fn list_open_suggestions(&self) -> Vec<BotSuggestion> {
        let mut open: Vec<_> = self.suggestions.iter().filter(|s| s.status == BotSuggestionStatus::Open).cloned().collect();
        open.sort_by(|a, b| priority_rank(a.priority).cmp(&priority_rank(b.priority)).then_with(|| b.created_at.cmp(&a.created_at)).then_with(|| a.id.cmp(&b.id)));
        open
    }

    pub fn record_suggestion(&mut self, input: RecordSuggestionInput, now_ms: u64) -> Result<RecordSuggestionResult, String> {
        let bot_id = input.bot_id.trim().to_string();
        if bot_id.is_empty() { return Err("suggestion bot_id cannot be empty".into()); }
        let title = input.title.trim().to_string();
        if title.is_empty() { return Err("suggestion title cannot be empty".into()); }
        let project_path = input.project_path.map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
        let fingerprint = resolve_fingerprint(input.fingerprint.as_deref(), &title, project_path.as_deref());

        let duplicate = self.suggestions.iter()
            .filter(|s| {
                s.bot_id == bot_id && s.fingerprint == fingerprint
                    && matches!(s.status, BotSuggestionStatus::Open | BotSuggestionStatus::Started | BotSuggestionStatus::Dismissed)
                    && now_ms.saturating_sub(dedup_reference_ts(s)) < SUGGESTION_DEDUP_WINDOW_MS
            })
            .max_by_key(|s| dedup_reference_ts(s));
        if let Some(existing) = duplicate {
            return Ok(RecordSuggestionResult::Deduplicated(existing.id.clone()));
        }

        let seq = SUGGESTION_SEQ.fetch_add(1, Ordering::Relaxed);
        let suggestion = BotSuggestion {
            id: format!("sug-{now_ms:x}-{seq:x}"),
            bot_id, title,
            rationale: input.rationale.trim().to_string(),
            fingerprint,
            priority: input.priority,
            status: BotSuggestionStatus::Open,
            project_path,
            created_at: now_ms, updated_at: now_ms,
            resolved_at: None, started_item_id: None,
            extra: input.extra,
        };
        self.suggestions.push(suggestion.clone());
        self.enforce_retention_cap();
        self.save()?;
        Ok(RecordSuggestionResult::Added(Box::new(suggestion)))
    }

    pub fn start_suggestion(&mut self, id: &str, started_item_id: impl Into<String>, now_ms: u64) -> Result<BotSuggestion, String> {
        let item_id = started_item_id.into().trim().to_string();
        if item_id.is_empty() { return Err("started_item_id cannot be empty".into()); }
        let target = self.suggestions.iter_mut().find(|s| s.id == id)
            .ok_or_else(|| format!("suggestion not found: {id}"))?;
        target.status = BotSuggestionStatus::Started;
        target.started_item_id = Some(item_id);
        target.resolved_at = Some(now_ms);
        target.updated_at = now_ms;
        let updated = target.clone();
        self.save()?;
        Ok(updated)
    }

    pub fn dismiss_suggestion(&mut self, id: &str, now_ms: u64) -> Result<BotSuggestion, String> {
        let target = self.suggestions.iter_mut().find(|s| s.id == id)
            .ok_or_else(|| format!("suggestion not found: {id}"))?;
        target.status = BotSuggestionStatus::Dismissed;
        target.resolved_at = Some(now_ms);
        target.updated_at = now_ms;
        let updated = target.clone();
        self.save()?;
        Ok(updated)
    }

    pub fn prune_expired(&mut self, now_ms: u64) -> Result<usize, String> {
        let before = self.suggestions.len();
        self.suggestions.retain(|s| !s.status.is_resolved() || now_ms.saturating_sub(dedup_reference_ts(s)) < SUGGESTION_DEDUP_WINDOW_MS);
        self.enforce_retention_cap();
        let removed = before.saturating_sub(self.suggestions.len());
        if removed > 0 { self.save()?; }
        Ok(removed)
    }

    fn enforce_retention_cap(&mut self) {
        if self.suggestions.len() <= MAX_SUGGESTIONS_RETAINED { return; }
        let mut indexed: Vec<(usize, bool, u64)> = self.suggestions.iter().enumerate()
            .map(|(idx, s)| (idx, s.status == BotSuggestionStatus::Open, dedup_reference_ts(s)))
            .collect();
        indexed.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)).then_with(|| b.0.cmp(&a.0)));
        let mut keep = vec![false; self.suggestions.len()];
        for (idx, _, _) in indexed.into_iter().take(MAX_SUGGESTIONS_RETAINED) { keep[idx] = true; }
        let mut pos = 0;
        self.suggestions.retain(|_| { let r = keep[pos]; pos += 1; r });
    }

    pub fn save(&self) -> Result<(), String> {
        let encoded = encode_collection_slice(&self.suggestions, &self.preserved_suggestions)?;
        save_resilient_object(&self.path, self.version.max(BOTS_STORE_VERSION), &self.extra, &[("suggestions", encoded)])
    }
}

pub fn build_look_around_prompt<S1: AsRef<str>, S2: AsRef<str>>(
    bot_name: &str,
    linked_projects: &[BotLinkedProject],
    existing_open_titles: &[S1],
    existing_dismissed_titles: &[S2],
) -> String {
    let display_name = if bot_name.trim().is_empty() { "Bot" } else { bot_name.trim() };
    let mut out = String::new();
    let _ = writeln!(out, "## Look Around Patrol ({display_name})");
    out.push_str(
        "You are running in **enforced read-only mode** (`Look around`).\n\
         - You may ONLY inspect repository/project state (read files, `git status/log/diff`, `gh pr/issue/run` read queries, `rg`).\n\
         - Editing files, running mutating commands, spawning workers, modifying memory/automations, or creating items directly are blocked by the host.\n\n\
         ### Linked Projects to Inspect\n",
    );
    if linked_projects.is_empty() {
        out.push_str("- (No linked projects attached. Inspect only your bot workspace context; if nothing is actionable, reply `NO_REPLY`.)\n\n");
    } else {
        for project in linked_projects {
            let (name, path) = (project.name.trim(), project.path.trim());
            let _ = if name.is_empty() { writeln!(out, "- `{path}`") } else { writeln!(out, "- **{name}**: `{path}`") };
        }
        out.push('\n');
    }
    let write_titles = |out: &mut String, heading: &str, titles: Vec<&str>| {
        if !titles.is_empty() {
            out.push_str(heading);
            for title in titles { let _ = writeln!(out, "- {title}"); }
            out.push('\n');
        }
    };
    write_titles(
        &mut out,
        "### Already Open Suggestions (`Up next` — do NOT repeat)\n",
        existing_open_titles.iter().map(|s| s.as_ref().trim()).filter(|s| !s.is_empty()).take(MAX_PROMPT_DEDUP_TITLES).collect(),
    );
    write_titles(
        &mut out,
        "### Recently Dismissed Suggestions (do NOT re-suggest)\n",
        existing_dismissed_titles.iter().map(|s| s.as_ref().trim()).filter(|s| !s.is_empty()).take(MAX_PROMPT_DEDUP_TITLES).collect(),
    );
    let _ = write!(
        out,
        "### Output Rules\n\
         1. Observe current state and propose **at most {MAX_SUGGESTIONS_PER_RUN}** high-signal, concrete, actionable suggestions.\n\
         2. Avoid repeating or rephrasing any existing open or dismissed suggestions listed above.\n\
         3. Skip low-value nitpicks or speculative chores.\n\
         4. If there is nothing genuinely worth surfacing right now, reply with exactly `{QUIET_REPLY_TOKEN}`.\n"
    );
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::cron::days_from_civil;
    use std::fs;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    /// Build a UTC epoch ms from a *local* calendar timestamp and `tz_offset_minutes`.
    fn utc_ms_from_local(
        year: i64,
        month: u32,
        day: u32,
        hour: u64,
        minute: u64,
        second: u64,
        tz_offset_minutes: i32,
    ) -> u64 {
        let days = days_from_civil(year, month, day);
        let local_ms = (days as i128) * (MS_PER_DAY as i128)
            + (hour as i128) * (MS_PER_HOUR as i128)
            + (minute as i128) * (MS_PER_MINUTE as i128)
            + (second as i128) * 1000;
        let utc_ms = local_ms - tz_offset_ms(tz_offset_minutes);
        u64::try_from(utc_ms).expect("test timestamp must be >= 1970-01-01 UTC")
    }

    fn armed_cfg() -> BotLookAroundConfig {
        BotLookAroundConfig {
            enabled: true,
            every_hours: 4,
            start_hour: 8,
            end_hour: 20,
            weekdays_only: true,
            armed_at: Some(1_700_000_000_000),
            last_seen_at: None,
            last_manual_run_at: None,
            extra: serde_json::Map::new(),
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let seq = SUGGESTION_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-look-around-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    // ---- Config validation, normalization & serde ----

    #[test]
    fn config_defaults_and_validation() {
        let cfg = BotLookAroundConfig::default();
        assert!(!cfg.enabled);
        assert_eq!(cfg.every_hours, 4);
        assert_eq!(cfg.start_hour, 8);
        assert_eq!(cfg.end_hour, 20);
        assert!(cfg.weekdays_only);
        assert!(cfg.armed_at.is_none());
        assert!(cfg.validate().is_ok());

        for hours in [2, 4, 8, 24] {
            let mut c = cfg.clone();
            c.every_hours = hours;
            assert!(c.validate().is_ok(), "every_hours={hours} should be valid");
        }
        for bad_hours in [0, 1, 3, 6, 12, 48] {
            let mut c = cfg.clone();
            c.every_hours = bad_hours;
            assert!(
                c.validate().is_err(),
                "every_hours={bad_hours} should be rejected"
            );
        }

        let mut bad_start = cfg.clone();
        bad_start.start_hour = 24;
        assert!(bad_start.validate().is_err());

        let mut bad_end_zero = cfg.clone();
        bad_end_zero.end_hour = 0;
        assert!(bad_end_zero.validate().is_err());

        let mut bad_end_high = cfg.clone();
        bad_end_high.end_hour = 25;
        assert!(bad_end_high.validate().is_err());

        let mut empty_window = cfg.clone();
        empty_window.start_hour = 10;
        empty_window.end_hour = 10;
        assert!(empty_window.validate().is_err());

        // Midnight-wrapping window is valid.
        let mut wrap = cfg;
        wrap.start_hour = 22;
        wrap.end_hour = 6;
        assert!(wrap.validate().is_ok());
    }

    #[test]
    fn config_normalized_clamps_invalid_values_and_roundtrips_extra() {
        let raw = serde_json::json!({
            "enabled": true,
            "everyHours": 0,
            "startHour": 30,
            "endHour": 0,
            "futureFlag": "keep-me"
        });
        let parsed: BotLookAroundConfig = serde_json::from_value(raw).unwrap();
        assert_eq!(
            parsed.extra.get("futureFlag"),
            Some(&serde_json::json!("keep-me"))
        );

        let norm = parsed.normalized();
        assert!(norm.validate().is_ok());
        assert_eq!(norm.every_hours, 4);
        assert_eq!(norm.start_hour, 23);
        assert_eq!(norm.end_hour, 1);

        // Equal hours normalize to a 1-hour non-empty window.
        let eq = BotLookAroundConfig {
            every_hours: 1,
            start_hour: 14,
            end_hour: 14,
            ..Default::default()
        }
        .normalized();
        assert!(eq.validate().is_ok());
        assert_eq!(eq.every_hours, 2);
        assert_eq!(eq.start_hour, 14);
        assert_eq!(eq.end_hour, 15);

        let big = BotLookAroundConfig {
            every_hours: 99,
            ..Default::default()
        }
        .normalized();
        assert_eq!(big.every_hours, 24);

        let serialized = serde_json::to_value(&norm).unwrap();
        assert_eq!(serialized["futureFlag"], "keep-me");
    }

    // ---- Scheduler gating: disabled, unarmed, running, manual cooldown, usage limit ----

    #[test]
    fn disabled_unarmed_and_running_gating() {
        // Monday 2025-01-06 10:00 UTC
        let mon_10 = utc_ms_from_local(2025, 1, 6, 10, 0, 0, 0);

        let mut cfg = armed_cfg();
        cfg.enabled = false;
        assert_eq!(
            is_due(&cfg, mon_10, 0, None, false),
            LookAroundDecision::Disabled
        );
        assert_eq!(next_due_at(&cfg, mon_10, 0, None), None);

        cfg.enabled = true;
        cfg.armed_at = None;
        assert_eq!(
            is_due(&cfg, mon_10, 0, None, false),
            LookAroundDecision::NotArmed
        );
        assert_eq!(next_due_at(&cfg, mon_10, 0, None), None);

        cfg.armed_at = Some(mon_10 - MS_PER_HOUR);
        assert_eq!(
            is_due(&cfg, mon_10, 0, None, true),
            LookAroundDecision::AlreadyRunning
        );
        assert_eq!(
            is_due(&cfg, mon_10, 0, None, false),
            LookAroundDecision::Due
        );
    }

    #[test]
    fn manual_look_now_cooldown_skips_for_60_minutes() {
        let mon_10 = utc_ms_from_local(2025, 1, 6, 10, 0, 0, 0);
        let mut cfg = armed_cfg();
        cfg.last_manual_run_at = Some(mon_10);

        // 59m 59s later -> still skipped.
        let just_before = mon_10 + LOOK_RECENT_MS - 1;
        assert_eq!(
            is_due(&cfg, just_before, 0, None, false),
            LookAroundDecision::SkippedRecentManual
        );
        assert_eq!(
            next_due_at(&cfg, just_before, 0, None),
            Some(mon_10 + LOOK_RECENT_MS)
        );

        // Exactly 60m later -> due.
        let exact = mon_10 + LOOK_RECENT_MS;
        assert_eq!(is_due(&cfg, exact, 0, None, false), LookAroundDecision::Due);
    }

    #[test]
    fn usage_limit_defers_and_advances_to_next_valid_window() {
        let cfg = armed_cfg();
        // Monday 2025-01-06 10:00 UTC
        let mon_10 = utc_ms_from_local(2025, 1, 6, 10, 0, 0, 0);
        let mon_11 = utc_ms_from_local(2025, 1, 6, 11, 0, 0, 0);
        let mon_22 = utc_ms_from_local(2025, 1, 6, 22, 0, 0, 0);
        let tue_08 = utc_ms_from_local(2025, 1, 7, 8, 0, 0, 0);

        // Reset falls inside window -> deferred until mon_11.
        assert_eq!(
            is_due(&cfg, mon_10, 0, Some(mon_11), false),
            LookAroundDecision::DeferredUntil(mon_11)
        );
        assert_eq!(next_due_at(&cfg, mon_10, 0, Some(mon_11)), Some(mon_11));
        assert_eq!(
            is_due(&cfg, mon_11, 0, Some(mon_11), false),
            LookAroundDecision::Due
        );

        // Reset falls outside window (22:00) -> next_due_at rolls to Tuesday 08:00.
        assert_eq!(
            is_due(&cfg, mon_10, 0, Some(mon_22), false),
            LookAroundDecision::DeferredUntil(mon_22)
        );
        assert_eq!(next_due_at(&cfg, mon_10, 0, Some(mon_22)), Some(tue_08));
    }

    // ---- Weekdays, weekends, timezones & window boundaries ----

    #[test]
    fn weekday_and_weekend_filtering_respects_timezone_offset() {
        let cfg = armed_cfg(); // Mon-Fri, 08:00..20:00

        // Saturday 2025-01-04 10:00 UTC -> OutsideWindow; next due is Monday 2025-01-06 08:00 UTC.
        let sat_10 = utc_ms_from_local(2025, 1, 4, 10, 0, 0, 0);
        let sun_10 = utc_ms_from_local(2025, 1, 5, 10, 0, 0, 0);
        let mon_08 = utc_ms_from_local(2025, 1, 6, 8, 0, 0, 0);

        assert_eq!(
            is_due(&cfg, sat_10, 0, None, false),
            LookAroundDecision::OutsideWindow
        );
        assert_eq!(
            is_due(&cfg, sun_10, 0, None, false),
            LookAroundDecision::OutsideWindow
        );
        assert_eq!(next_due_at(&cfg, sat_10, 0, None), Some(mon_08));
        assert_eq!(next_due_at(&cfg, sun_10, 0, None), Some(mon_08));

        // With weekdays_only = false, Saturday 10:00 is Due.
        let mut all_days = cfg.clone();
        all_days.weekdays_only = false;
        assert_eq!(
            is_due(&all_days, sat_10, 0, None, false),
            LookAroundDecision::Due
        );

        // Timezone shift: Sunday 2025-01-05 23:30 UTC is already Monday 08:30 in UTC+9 (+540m).
        let sun_2330_utc = utc_ms_from_local(2025, 1, 5, 23, 30, 0, 0);
        assert_eq!(
            is_due(&cfg, sun_2330_utc, 0, None, false),
            LookAroundDecision::OutsideWindow
        );
        assert_eq!(
            is_due(&cfg, sun_2330_utc, 540, None, false),
            LookAroundDecision::Due
        );
    }

    #[test]
    fn non_wrapping_window_exact_boundaries() {
        let cfg = armed_cfg(); // [08:00, 20:00), UTC+8 (+480m)
        let tz = 480;
        let mon_0759 = utc_ms_from_local(2025, 1, 6, 7, 59, 59, tz);
        let mon_0800 = utc_ms_from_local(2025, 1, 6, 8, 0, 0, tz);
        let mon_1959 = utc_ms_from_local(2025, 1, 6, 19, 59, 59, tz);
        let mon_2000 = utc_ms_from_local(2025, 1, 6, 20, 0, 0, tz);
        let tue_0800 = utc_ms_from_local(2025, 1, 7, 8, 0, 0, tz);

        assert_eq!(
            is_due(&cfg, mon_0759, tz, None, false),
            LookAroundDecision::OutsideWindow
        );
        assert_eq!(next_due_at(&cfg, mon_0759, tz, None), Some(mon_0800));
        assert_eq!(
            is_due(&cfg, mon_0800, tz, None, false),
            LookAroundDecision::Due
        );
        assert_eq!(
            is_due(&cfg, mon_1959, tz, None, false),
            LookAroundDecision::Due
        );
        assert_eq!(
            is_due(&cfg, mon_2000, tz, None, false),
            LookAroundDecision::OutsideWindow
        );
        assert_eq!(next_due_at(&cfg, mon_2000, tz, None), Some(tue_0800));
    }

    #[test]
    fn midnight_wrapping_window_and_weekday_continuity() {
        let mut cfg = armed_cfg();
        cfg.start_hour = 22;
        cfg.end_hour = 6;
        cfg.every_hours = 4;
        cfg.weekdays_only = true;

        // Friday 2025-01-03 22:00..Saturday 06:00 is Friday's overnight shift.
        let fri_2159 = utc_ms_from_local(2025, 1, 3, 21, 59, 59, 0);
        let fri_2200 = utc_ms_from_local(2025, 1, 3, 22, 0, 0, 0);
        let sat_0200 = utc_ms_from_local(2025, 1, 4, 2, 0, 0, 0);
        let sat_0600 = utc_ms_from_local(2025, 1, 4, 6, 0, 0, 0);
        let sat_2300 = utc_ms_from_local(2025, 1, 4, 23, 0, 0, 0);
        let sun_0200 = utc_ms_from_local(2025, 1, 5, 2, 0, 0, 0);
        let mon_0200 = utc_ms_from_local(2025, 1, 6, 2, 0, 0, 0);
        let mon_2200 = utc_ms_from_local(2025, 1, 6, 22, 0, 0, 0);

        assert_eq!(
            is_due(&cfg, fri_2159, 0, None, false),
            LookAroundDecision::OutsideWindow
        );
        assert_eq!(
            is_due(&cfg, fri_2200, 0, None, false),
            LookAroundDecision::Due
        );
        // Saturday 02:00 belongs to Friday's window (slot 1 of [22:00, 06:00)).
        let slot_sat02 = active_slot_at(&cfg, sat_0200, 0).expect("in Friday overnight window");
        assert_eq!(slot_sat02.slot_index, 1);
        assert_eq!(
            is_due(&cfg, sat_0200, 0, None, false),
            LookAroundDecision::Due
        );

        // Saturday 06:00 is outside; Saturday night & Sunday night shifts are skipped -> Mon 22:00.
        assert_eq!(
            is_due(&cfg, sat_0600, 0, None, false),
            LookAroundDecision::OutsideWindow
        );
        assert_eq!(
            is_due(&cfg, sat_2300, 0, None, false),
            LookAroundDecision::OutsideWindow
        );
        assert_eq!(
            is_due(&cfg, sun_0200, 0, None, false),
            LookAroundDecision::OutsideWindow
        );
        assert_eq!(
            is_due(&cfg, mon_0200, 0, None, false),
            LookAroundDecision::OutsideWindow
        );
        assert_eq!(next_due_at(&cfg, sat_0600, 0, None), Some(mon_2200));
        assert_eq!(next_due_at(&cfg, mon_0200, 0, None), Some(mon_2200));
    }

    #[test]
    fn every_hours_slot_dedup_for_2_4_8_24() {
        let mon_08 = utc_ms_from_local(2025, 1, 6, 8, 0, 0, 0);

        // every_hours = 2: ran at 08:00 -> blocked at 09:59, due at 10:00.
        let mut c2 = armed_cfg();
        c2.every_hours = 2;
        c2.last_seen_at = Some(mon_08);
        assert_eq!(
            is_due(&c2, mon_08 + 2 * MS_PER_HOUR - 1, 0, None, false),
            LookAroundDecision::AlreadyRanInSlot
        );
        assert_eq!(
            is_due(&c2, mon_08 + 2 * MS_PER_HOUR, 0, None, false),
            LookAroundDecision::Due
        );

        // every_hours = 4: ran late in slot 0 (11:30) -> at 12:05 (slot 1), still < 4h elapsed -> blocked until 15:30!
        let mut c4 = armed_cfg();
        c4.every_hours = 4;
        let mon_1130 = utc_ms_from_local(2025, 1, 6, 11, 30, 0, 0);
        let mon_1205 = utc_ms_from_local(2025, 1, 6, 12, 5, 0, 0);
        let mon_1530 = utc_ms_from_local(2025, 1, 6, 15, 30, 0, 0);
        c4.last_seen_at = Some(mon_1130);
        assert_eq!(
            is_due(&c4, mon_1205, 0, None, false),
            LookAroundDecision::AlreadyRanInSlot
        );
        assert_eq!(next_due_at(&c4, mon_1205, 0, None), Some(mon_1530));
        assert_eq!(
            is_due(&c4, mon_1530, 0, None, false),
            LookAroundDecision::Due
        );

        // every_hours = 8: ran at 08:00 -> blocked at 15:59, due at 16:00.
        let mut c8 = armed_cfg();
        c8.every_hours = 8;
        c8.last_seen_at = Some(mon_08);
        assert_eq!(
            is_due(&c8, mon_08 + 8 * MS_PER_HOUR - 1, 0, None, false),
            LookAroundDecision::AlreadyRanInSlot
        );
        assert_eq!(
            is_due(&c8, mon_08 + 8 * MS_PER_HOUR, 0, None, false),
            LookAroundDecision::Due
        );

        // every_hours = 24: ran at Mon 08:00 -> blocked all Monday, due Tue 08:00.
        let mut c24 = armed_cfg();
        c24.every_hours = 24;
        c24.last_seen_at = Some(mon_08);
        let mon_19 = utc_ms_from_local(2025, 1, 6, 19, 0, 0, 0);
        let tue_08 = utc_ms_from_local(2025, 1, 7, 8, 0, 0, 0);
        assert_eq!(
            is_due(&c24, mon_19, 0, None, false),
            LookAroundDecision::AlreadyRanInSlot
        );
        assert_eq!(next_due_at(&c24, mon_19, 0, None), Some(tue_08));
        assert_eq!(
            is_due(&c24, tue_08, 0, None, false),
            LookAroundDecision::Due
        );
    }

    #[test]
    fn next_due_at_satisfies_exact_earliest_due_invariant() {
        let base_times = [
            utc_ms_from_local(2025, 1, 3, 19, 30, 0, 0), // Friday evening
            utc_ms_from_local(2025, 1, 4, 3, 0, 0, 0),   // Saturday early morning
            utc_ms_from_local(2025, 1, 5, 15, 0, 0, 0),  // Sunday afternoon
            utc_ms_from_local(2025, 1, 6, 9, 15, 0, 0),  // Monday morning
        ];
        let tz_offsets = [-300, 0, 480];

        let configs = [
            armed_cfg(),
            BotLookAroundConfig {
                start_hour: 22,
                end_hour: 6,
                every_hours: 4,
                last_seen_at: Some(utc_ms_from_local(2025, 1, 3, 22, 30, 0, 0)),
                ..armed_cfg()
            },
            BotLookAroundConfig {
                start_hour: 0,
                end_hour: 24,
                every_hours: 8,
                weekdays_only: false,
                last_manual_run_at: Some(utc_ms_from_local(2025, 1, 6, 9, 0, 0, 0)),
                ..armed_cfg()
            },
        ];

        for cfg in &configs {
            for &tz in &tz_offsets {
                for &now in &base_times {
                    let limit = Some(now + 20 * MS_PER_MINUTE);
                    let next = next_due_at(cfg, now, tz, limit)
                        .expect("enabled & armed config must yield a future due timestamp");
                    assert!(next >= now);
                    assert_eq!(
                        is_due(cfg, next, tz, limit, false),
                        LookAroundDecision::Due,
                        "next_due_at must be Due (tz={tz}, now={now}, next={next})"
                    );
                    if next > now {
                        assert_ne!(
                            is_due(cfg, next - 1, tz, limit, false),
                            LookAroundDecision::Due,
                            "next_due_at must be the EARLIEST Due timestamp"
                        );
                    }
                }
            }
        }
    }

    // ---- ActivePolicyRegistry & RAII PolicyGuard ----

    #[test]
    fn policy_registry_register_lookup_unregister_and_http_checks() {
        let reg = ActivePolicyRegistry::new();
        assert_eq!(reg.active_count(), 0);
        assert_eq!(
            reg.session_execution_policy("sess-1"),
            SessionExecutionPolicy::Full
        );
        assert!(reg
            .check_http_route(Some("sess-1"), "POST", "/v1/orch/spawn")
            .is_ok());

        // Blank ids rejected.
        assert!(reg
            .register(BotLookAroundSessionPolicy {
                session_id: "   ".into(),
                bot_id: "bot-1".into(),
                mode: ExecutionPolicy::ReadOnly,
                registered_at: 100,
                extra: serde_json::Map::new(),
            })
            .is_err());

        reg.register(BotLookAroundSessionPolicy {
            session_id: "sess-ro".into(),
            bot_id: "bot-1".into(),
            mode: ExecutionPolicy::ReadOnly,
            registered_at: 100,
            extra: serde_json::Map::new(),
        })
        .unwrap();

        reg.register(BotLookAroundSessionPolicy {
            session_id: "sess-mem".into(),
            bot_id: "bot-2".into(),
            mode: ExecutionPolicy::MemoryOnly,
            registered_at: 200,
            extra: serde_json::Map::new(),
        })
        .unwrap();

        assert_eq!(reg.active_count(), 2);
        assert_eq!(
            reg.policy_for_session("sess-ro").unwrap().mode,
            ExecutionPolicy::ReadOnly
        );
        assert!(reg
            .check_http_route(Some("sess-ro"), "POST", "/v1/bots/suggestions")
            .is_ok());
        assert!(reg
            .check_http_route(Some("sess-ro"), "POST", "/v1/bots/items/create")
            .is_err());
        assert!(reg
            .check_http_route(Some("sess-mem"), "POST", "/v1/bots/memory/append")
            .is_ok());
        assert!(reg
            .check_http_route(Some("sess-mem"), "POST", "/v1/bots/suggestions")
            .is_err());

        let removed = reg.unregister("sess-ro").unwrap();
        assert_eq!(removed.bot_id, "bot-1");
        assert!(reg.policy_for_session("sess-ro").is_none());
        assert_eq!(reg.active_count(), 1);
    }

    #[test]
    fn policy_guard_drops_automatically_including_on_panic() {
        let reg = Arc::new(ActivePolicyRegistry::new());
        {
            let guard = reg
                .register_guard("sess-scoped", "bot-1", ExecutionPolicy::ReadOnly, 500)
                .unwrap();
            assert_eq!(guard.policy().session_id, "sess-scoped");
            assert!(reg.policy_for_session("sess-scoped").is_some());
        }
        assert!(reg.policy_for_session("sess-scoped").is_none());

        // Panic unwinding must still clean up the policy via Drop.
        let reg_clone = Arc::clone(&reg);
        let unwind = catch_unwind(AssertUnwindSafe(move || {
            let _guard = reg_clone
                .register_guard("sess-panic", "bot-1", ExecutionPolicy::MemoryOnly, 600)
                .unwrap();
            assert!(reg_clone.policy_for_session("sess-panic").is_some());
            panic!("simulated runner crash");
        }));
        assert!(unwind.is_err());
        assert!(reg.policy_for_session("sess-panic").is_none());
        assert_eq!(reg.active_count(), 0);
    }

    #[test]
    fn policy_guard_generation_prevents_stale_drop_evicting_new_registration() {
        let reg = Arc::new(ActivePolicyRegistry::new());
        let old_guard = reg
            .register_guard("sess-reused", "bot-1", ExecutionPolicy::ReadOnly, 100)
            .unwrap();
        let new_guard = reg
            .register_guard("sess-reused", "bot-1", ExecutionPolicy::MemoryOnly, 200)
            .unwrap();

        // Dropping the superseded guard must NOT remove the newer entry.
        drop(old_guard);
        let current = reg
            .policy_for_session("sess-reused")
            .expect("newer registration must survive stale drop");
        assert_eq!(current.mode, ExecutionPolicy::MemoryOnly);
        assert_eq!(current.registered_at, 200);

        new_guard.release();
        assert!(reg.policy_for_session("sess-reused").is_none());
    }

    // ---- Fingerprinting ----

    #[test]
    fn fingerprint_normalizes_case_whitespace_punctuation_and_paths() {
        let fp1 = compute_fingerprint("Fix: auth-token   expiry bug!", Some(r"C:\Projects\App\"));
        let fp2 = compute_fingerprint("  fix auth token expiry bug  ", Some("c:/projects/app"));
        assert_eq!(fp1, fp2);
        assert_eq!(fp1.len(), 64);
        assert!(fp1.chars().all(|c| c.is_ascii_hexdigit()));

        // Different project path yields a distinct fingerprint.
        let fp3 = compute_fingerprint("Fix auth token expiry bug", Some("c:/projects/other"));
        assert_ne!(fp1, fp3);

        // No project vs project yields distinct fingerprints.
        let fp_none = compute_fingerprint("Fix auth token expiry bug", None);
        assert_ne!(fp1, fp_none);

        // Unicode / CJK characters are preserved rather than stripped to empty.
        let zh1 = compute_fingerprint("修复：登录接口超时！", None);
        let zh2 = compute_fingerprint("修复 登录接口超时", None);
        let zh3 = compute_fingerprint("修复 缓存穿透", None);
        assert_eq!(zh1, zh2);
        assert_ne!(zh1, zh3);
    }

    // ---- SuggestionStore dedup, lifecycle, pruning & resilience ----

    #[test]
    fn suggestion_dedup_across_open_started_dismissed_and_after_7_days() {
        let dir = temp_dir("dedup");
        let mut store = SuggestionStore::open(&dir);
        let t0 = 1_700_000_000_000u64;

        let make_input = |title: &str| RecordSuggestionInput {
            bot_id: "bot-1".into(),
            title: title.into(),
            rationale: "CI failing on main".into(),
            fingerprint: None,
            priority: BotItemPriority::High,
            project_path: Some(r"C:\Repo\Core".into()),
            extra: serde_json::Map::new(),
        };

        // 1) Initial insert succeeds.
        let first = match store.record_suggestion(make_input("Fix CI build!"), t0).unwrap() {
            RecordSuggestionResult::Added(s) => s,
            other => panic!("expected Added, got {other:?}"),
        };

        // 2) Normalized duplicate while Open -> silently deduplicated.
        assert_eq!(
            store
                .record_suggestion(make_input("  fix   ci build "), t0 + MS_PER_HOUR)
                .unwrap(),
            RecordSuggestionResult::Deduplicated(first.id.clone())
        );

        // 3) Mark Started -> still deduplicated within 7 days.
        store
            .start_suggestion(&first.id, "item-42", t0 + 2 * MS_PER_HOUR)
            .unwrap();
        assert_eq!(
            store
                .record_suggestion(make_input("Fix CI build"), t0 + 3 * MS_PER_DAY)
                .unwrap(),
            RecordSuggestionResult::Deduplicated(first.id.clone())
        );

        // 4) After >= 7 days from Started resolved_at -> allowed to re-report!
        let after_7d = t0 + 2 * MS_PER_HOUR + SUGGESTION_DEDUP_WINDOW_MS;
        let second = match store
            .record_suggestion(make_input("Fix CI build"), after_7d)
            .unwrap()
        {
            RecordSuggestionResult::Added(s) => s,
            other => panic!("expected re-added after 7d, got {other:?}"),
        };
        assert_ne!(second.id, first.id);

        // 5) Dismiss -> deduplicated within 7 days of dismissal, allowed after 7 days.
        let dismiss_at = after_7d + MS_PER_HOUR;
        store.dismiss_suggestion(&second.id, dismiss_at).unwrap();
        assert_eq!(
            store
                .record_suggestion(
                    make_input("Fix CI build"),
                    dismiss_at + SUGGESTION_DEDUP_WINDOW_MS - 1
                )
                .unwrap(),
            RecordSuggestionResult::Deduplicated(second.id.clone())
        );
        let third = store
            .record_suggestion(
                make_input("Fix CI build"),
                dismiss_at + SUGGESTION_DEDUP_WINDOW_MS,
            )
            .unwrap();
        assert!(matches!(third, RecordSuggestionResult::Added(_)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn suggestion_explicit_fingerprint_and_open_ordering() {
        let dir = temp_dir("ordering");
        let mut store = SuggestionStore::open(&dir);
        let t0 = 1_700_000_000_000u64;

        let added = |store: &mut SuggestionStore,
                     title: &str,
                     fp: Option<&str>,
                     priority: BotItemPriority,
                     ts: u64| {
            store
                .record_suggestion(
                    RecordSuggestionInput {
                        bot_id: "bot-1".into(),
                        title: title.into(),
                        rationale: "why".into(),
                        fingerprint: fp.map(String::from),
                        priority,
                        project_path: None,
                        extra: serde_json::Map::new(),
                    },
                    ts,
                )
                .unwrap()
        };

        let s_low = match added(&mut store, "Low task", Some("KEY-1"), BotItemPriority::Low, t0) {
            RecordSuggestionResult::Added(s) => s,
            _ => panic!("expected Added"),
        };
        // Same explicit fingerprint (different case) deduplicates even with a different title.
        assert_eq!(
            added(&mut store, "Totally different title", Some("  key-1 "), BotItemPriority::Urgent, t0 + 10),
            RecordSuggestionResult::Deduplicated(s_low.id.clone())
        );

        let _s_norm_old = added(&mut store, "Normal old", None, BotItemPriority::Normal, t0 + 1);
        let _s_norm_new = added(&mut store, "Normal new", None, BotItemPriority::Normal, t0 + 5);
        let _s_urgent = added(&mut store, "Urgent fix", None, BotItemPriority::Urgent, t0 + 2);

        // Reload from disk to verify atomic persistence round-trip.
        let reloaded = SuggestionStore::open(&dir);
        let open = reloaded.list_open_suggestions();
        let titles: Vec<&str> = open.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, vec!["Urgent fix", "Normal new", "Normal old", "Low task"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn suggestion_store_prune_expired_and_200_cap() {
        let dir = temp_dir("prune");
        let mut store = SuggestionStore::open(&dir);
        let t0 = 1_700_000_000_000u64;

        // Insert 205 open suggestions; store automatically caps to 200.
        for i in 0..205u64 {
            store
                .record_suggestion(
                    RecordSuggestionInput {
                        bot_id: "bot-1".into(),
                        title: format!("Task number {i}"),
                        rationale: String::new(),
                        fingerprint: Some(format!("fp-{i}")),
                        priority: BotItemPriority::Normal,
                        project_path: None,
                        extra: serde_json::Map::new(),
                    },
                    t0 + i * 1000,
                )
                .unwrap();
        }
        assert_eq!(store.list_all().len(), MAX_SUGGESTIONS_RETAINED);

        // Dismiss the first two records at t0, then prune after 8 days.
        let id0 = store.list_all()[0].id.clone();
        let id1 = store.list_all()[1].id.clone();
        store.dismiss_suggestion(&id0, t0 + 100).unwrap();
        store
            .dismiss_suggestion(&id1, t0 + 5 * MS_PER_DAY)
            .unwrap();

        let pruned = store.prune_expired(t0 + 8 * MS_PER_DAY).unwrap();
        assert_eq!(pruned, 1);
        assert!(store.get(&id0).is_none(), "expired dismissed entry pruned");
        assert!(
            store.get(&id1).is_some(),
            "dismissed entry within 7d window kept"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn suggestion_store_resilient_loading_preserves_corrupt_entries_and_extra() {
        let dir = temp_dir("resilient");
        let file = dir.join(SUGGESTIONS_FILE);

        // Mix of: valid entry with extra field, entry with future unknown status, and malformed entry.
        let payload = serde_json::json!({
            "version": 1,
            "futureRootKey": { "flag": true },
            "suggestions": [
                {
                    "id": "sug-valid",
                    "botId": "bot-1",
                    "title": "Valid suggestion",
                    "rationale": "looks good",
                    "fingerprint": "fp-valid",
                    "priority": "high",
                    "status": "open",
                    "createdAt": 1000,
                    "updatedAt": 1000,
                    "customMeta": 7
                },
                {
                    "id": "sug-future-status",
                    "botId": "bot-1",
                    "title": "Future status suggestion",
                    "fingerprint": "fp-future",
                    "status": "snoozed_v2",
                    "createdAt": 2000,
                    "updatedAt": 2000
                },
                {
                    "id": 99999,
                    "broken": "missing required string fields"
                }
            ]
        });
        fs::write(&file, serde_json::to_string_pretty(&payload).unwrap()).unwrap();

        let mut store = SuggestionStore::open(&dir);
        assert_eq!(store.list_all().len(), 2);
        assert_eq!(store.preserved_count(), 1);
        assert_eq!(
            store.get("sug-valid").unwrap().extra.get("customMeta"),
            Some(&serde_json::json!(7))
        );
        assert_eq!(
            store.get("sug-future-status").unwrap().status,
            BotSuggestionStatus::Unknown
        );

        // Mutating and saving must preserve the malformed/future record AND top-level extra key.
        store.dismiss_suggestion("sug-valid", 3000).unwrap();
        let on_disk: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(on_disk["futureRootKey"]["flag"], true);
        let arr = on_disk["suggestions"].as_array().unwrap();
        assert_eq!(arr.len(), 3);
        assert!(arr.iter().any(|v| v.get("broken").is_some()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn suggestion_store_quarantines_unparseable_json_and_recovers() {
        let dir = temp_dir("corrupt-json");
        let file = dir.join(SUGGESTIONS_FILE);
        fs::write(&file, "{ not valid json").unwrap();

        let mut store = SuggestionStore::open(&dir);
        assert!(store.list_all().is_empty());

        // Original corrupt file should be quarantined as `suggestions.json.bad-*`.
        let quarantined = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("suggestions.json.bad-")
            });
        assert!(quarantined, "corrupt file must be quarantined");

        // Subsequent writes recover cleanly.
        store
            .record_suggestion(
                RecordSuggestionInput {
                    bot_id: "bot-1".into(),
                    title: "Fresh suggestion".into(),
                    rationale: String::new(),
                    fingerprint: None,
                    priority: BotItemPriority::Normal,
                    project_path: None,
                    extra: serde_json::Map::new(),
                },
                10_000,
            )
            .unwrap();
        assert_eq!(SuggestionStore::open(&dir).list_all().len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    // ---- Prompt builder ----

    #[test]
    fn build_look_around_prompt_includes_policy_projects_dedup_and_no_reply() {
        let projects = vec![
            BotLinkedProject {
                project_id: "p1".into(),
                name: "MultiTerminals".into(),
                path: r"C:\Users\alice\projects\MultiTerminals".into(),
            },
            BotLinkedProject {
                project_id: "p2".into(),
                name: "Docs".into(),
                path: r"C:\Users\alice\projects\Docs".into(),
            },
        ];
        let prompt = build_look_around_prompt(
            "Repo Watcher",
            &projects,
            &["Fix flaky PTY test", "  "],
            &["Upgrade unrelated theme colors"],
        );

        assert!(prompt.contains("Repo Watcher"));
        assert!(prompt.contains("read-only"));
        assert!(prompt.contains("at most 3"));
        assert!(prompt.contains("NO_REPLY"));
        assert!(prompt.contains("**MultiTerminals**: `C:\\Users\\alice\\projects\\MultiTerminals`"));
        assert!(prompt.contains("**Docs**: `C:\\Users\\alice\\projects\\Docs`"));
        assert!(prompt.contains("Fix flaky PTY test"));
        assert!(prompt.contains("Upgrade unrelated theme colors"));
    }

    #[test]
    fn build_look_around_prompt_handles_empty_projects_and_titles() {
        let empty_open: Vec<String> = Vec::new();
        let empty_dismissed: Vec<String> = Vec::new();
        let prompt = build_look_around_prompt("", &[], &empty_open, &empty_dismissed);

        assert!(prompt.contains("Look Around Patrol (Bot)"));
        assert!(prompt.contains("No linked projects attached"));
        assert!(!prompt.contains("Already Open Suggestions"));
        assert!(!prompt.contains("Recently Dismissed Suggestions"));
        assert!(prompt.contains("NO_REPLY"));
    }

    #[test]
    fn execution_policy_conversions_and_refusals() {
        assert_eq!(
            SessionExecutionPolicy::from(ExecutionPolicy::ReadOnly),
            SessionExecutionPolicy::ReadOnly
        );
        assert_eq!(
            SessionExecutionPolicy::from(ExecutionPolicy::MemoryOnly),
            SessionExecutionPolicy::MemoryOnly
        );
        assert_eq!(
            ExecutionPolicy::try_from(SessionExecutionPolicy::ReadOnly),
            Ok(ExecutionPolicy::ReadOnly)
        );
        assert_eq!(
            ExecutionPolicy::try_from(SessionExecutionPolicy::MemoryOnly),
            Ok(ExecutionPolicy::MemoryOnly)
        );
        assert!(ExecutionPolicy::try_from(SessionExecutionPolicy::Full).is_err());
        assert!(!ExecutionPolicy::ReadOnly.refusal_message().is_empty());
        assert!(!ExecutionPolicy::MemoryOnly.refusal_message().is_empty());
    }

    #[test]
    fn suggestion_start_and_dismiss_error_validation() {
        let dir = temp_dir("errors");
        let mut store = SuggestionStore::open(&dir);

        assert!(store.dismiss_suggestion("missing", 100).is_err());
        assert!(store.start_suggestion("missing", "item-1", 100).is_err());

        let added = match store
            .record_suggestion(
                RecordSuggestionInput {
                    bot_id: "bot-1".into(),
                    title: "Check stale branches".into(),
                    rationale: String::new(),
                    fingerprint: None,
                    priority: BotItemPriority::Normal,
                    project_path: None,
                    extra: serde_json::Map::new(),
                },
                100,
            )
            .unwrap()
        {
            RecordSuggestionResult::Added(s) => s,
            _ => panic!("expected Added"),
        };

        assert!(store.start_suggestion(&added.id, "   ", 200).is_err());
        let started = store.start_suggestion(&added.id, " item-9 ", 200).unwrap();
        assert_eq!(started.status, BotSuggestionStatus::Started);
        assert_eq!(started.started_item_id.as_deref(), Some("item-9"));
        assert_eq!(started.resolved_at, Some(200));

        // Blank title / bot_id rejected.
        assert!(store
            .record_suggestion(
                RecordSuggestionInput {
                    bot_id: "bot-1".into(),
                    title: "   ".into(),
                    rationale: String::new(),
                    fingerprint: None,
                    priority: BotItemPriority::Normal,
                    project_path: None,
                    extra: serde_json::Map::new(),
                },
                300,
            )
            .is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_24h_window_and_negative_timezone_offset() {
        // UTC-5 (-300m), full day [0, 24), every 4h, weekdays only.
        let mut cfg = armed_cfg();
        cfg.start_hour = 0;
        cfg.end_hour = 24;
        cfg.every_hours = 4;
        cfg.weekdays_only = true;
        let tz = -300;

        // Friday 2025-01-03 23:30 local (Saturday 04:30 UTC) -> still Friday locally -> Due!
        let fri_2330_est = utc_ms_from_local(2025, 1, 3, 23, 30, 0, tz);
        assert_eq!(
            is_due(&cfg, fri_2330_est, tz, None, false),
            LookAroundDecision::Due
        );

        // 30 minutes later: Saturday 00:00 local -> OutsideWindow -> next due Monday 00:00 local.
        let sat_0000_est = utc_ms_from_local(2025, 1, 4, 0, 0, 0, tz);
        let mon_0000_est = utc_ms_from_local(2025, 1, 6, 0, 0, 0, tz);
        assert_eq!(
            is_due(&cfg, sat_0000_est, tz, None, false),
            LookAroundDecision::OutsideWindow
        );
        assert_eq!(next_due_at(&cfg, sat_0000_est, tz, None), Some(mon_0000_est));
    }

    #[test]
    fn suggestion_bot_id_scoping_allows_same_fingerprint_for_different_bots() {
        let dir = temp_dir("bot-scope");
        let mut store = SuggestionStore::open(&dir);
        let t0 = 1_700_000_000_000u64;

        let r1 = store
            .record_suggestion(
                RecordSuggestionInput {
                    bot_id: "bot-a".into(),
                    title: "Update lockfile".into(),
                    rationale: String::new(),
                    fingerprint: None,
                    priority: BotItemPriority::Normal,
                    project_path: None,
                    extra: serde_json::Map::new(),
                },
                t0,
            )
            .unwrap();
        let r2 = store
            .record_suggestion(
                RecordSuggestionInput {
                    bot_id: "bot-b".into(),
                    title: "Update lockfile".into(),
                    rationale: String::new(),
                    fingerprint: None,
                    priority: BotItemPriority::Normal,
                    project_path: None,
                    extra: serde_json::Map::new(),
                },
                t0 + 1000,
            )
            .unwrap();

        assert!(matches!(r1, RecordSuggestionResult::Added(_)));
        assert!(matches!(r2, RecordSuggestionResult::Added(_)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clock_skew_future_last_seen_and_manual_run_fail_safe() {
        let mon_10 = utc_ms_from_local(2025, 1, 6, 10, 0, 0, 0);
        let mut cfg = armed_cfg();
        cfg.last_manual_run_at = Some(mon_10 + 30_000);
        assert_eq!(
            is_due(&cfg, mon_10, 0, None, false),
            LookAroundDecision::SkippedRecentManual
        );

        cfg.last_manual_run_at = None;
        cfg.last_seen_at = Some(mon_10 + 30_000);
        assert_eq!(
            is_due(&cfg, mon_10, 0, None, false),
            LookAroundDecision::AlreadyRanInSlot
        );
    }

    // ---- Deterministic per-bot minute stagger ----

    #[test]
    fn bot_stagger_minute_is_stable_and_spread_across_bots() {
        let first = bot_stagger_minute("bot-alpha");
        assert_eq!(first, bot_stagger_minute("bot-alpha"));
        assert!(first < STAGGER_WINDOW_MINUTES);
        assert!(bot_stagger_minute("") < STAGGER_WINDOW_MINUTES);

        let mut distinct = std::collections::HashSet::new();
        for i in 0..32 {
            distinct.insert(bot_stagger_minute(&format!("bot-{i}")));
        }
        assert!(
            distinct.len() >= 20,
            "expected staggered minutes to spread across bots, got {} distinct",
            distinct.len()
        );
    }

    #[test]
    fn staggered_bot_due_only_after_its_offset_within_window() {
        let cfg = armed_cfg(); // Mon-Fri [08:00, 20:00), every 4h
        let bot_a = "bot-stagger-a";
        let bot_b = "bot-stagger-b";
        let offset_a = bot_stagger_minute(bot_a);
        let offset_b = bot_stagger_minute(bot_b);
        // Pick two bot ids with distinct offsets if this pair happens to collide.
        let (mut id_a, mut off_a, mut id_b, mut off_b) = if offset_a != offset_b {
            (bot_a.to_string(), offset_a, bot_b.to_string(), offset_b)
        } else {
            let mut found = None;
            for i in 0..64 {
                let id = format!("bot-spread-{i}");
                let off = bot_stagger_minute(&id);
                if off != offset_a {
                    found = Some((id, off));
                    break;
                }
            }
            let (id, off) = found.expect("expected two bots with different stagger minutes");
            (bot_a.to_string(), offset_a, id, off)
        };
        if off_a > off_b {
            std::mem::swap(&mut id_a, &mut id_b);
            std::mem::swap(&mut off_a, &mut off_b);
        }
        assert!(off_b > off_a);

        let mon_base = utc_ms_from_local(2025, 1, 6, 8, 0, 0, 0);
        let due_a = mon_base + off_a * MS_PER_MINUTE;
        let due_b = mon_base + off_b * MS_PER_MINUTE;

        // Before a bot's offset minute it is outside the staggered window.
        assert_eq!(
            is_due_for_bot(&cfg, &id_a, due_a.saturating_sub(1), 0, None, false),
            LookAroundDecision::OutsideWindow
        );
        assert_eq!(
            next_due_at_for_bot(&cfg, &id_a, mon_base + 1_000, 0, None),
            Some(due_a)
        );
        if off_a > 0 {
            assert_eq!(
                is_due_for_bot(&cfg, &id_a, mon_base, 0, None, false),
                LookAroundDecision::OutsideWindow
            );
        }

        // At its own offset minute it becomes due; a later-offset bot is not due yet.
        assert_eq!(
            is_due_for_bot(&cfg, &id_a, due_a, 0, None, false),
            LookAroundDecision::Due
        );
        assert_eq!(
            is_due_for_bot(&cfg, &id_b, due_a, 0, None, false),
            LookAroundDecision::OutsideWindow
        );
        assert_eq!(
            is_due_for_bot(&cfg, &id_b, due_b, 0, None, false),
            LookAroundDecision::Due
        );

        // Existing manual cooldown semantics still apply on the staggered grid.
        let mut cooling = cfg.clone();
        cooling.last_manual_run_at = Some(due_a);
        assert_eq!(
            is_due_for_bot(&cooling, &id_a, due_a + 30_000, 0, None, false),
            LookAroundDecision::SkippedRecentManual
        );
        assert_eq!(
            is_due_for_bot(&cooling, &id_a, due_a + LOOK_RECENT_MS, 0, None, false),
            LookAroundDecision::Due
        );

        // Usage-limit deferral wins over the staggered window.
        let reset_at = due_a + 30 * MS_PER_MINUTE;
        assert_eq!(
            is_due_for_bot(&cfg, &id_a, due_a + 1_000, 0, Some(reset_at), false),
            LookAroundDecision::DeferredUntil(reset_at)
        );

        // Same-slot dedup after a run, then the next staggered slot becomes due.
        let mut ran = cfg.clone();
        ran.last_seen_at = Some(due_a + 5_000);
        assert_eq!(
            is_due_for_bot(&ran, &id_a, due_a + 5 * MS_PER_MINUTE, 0, None, false),
            LookAroundDecision::AlreadyRanInSlot
        );
        let next_slot = due_a + 4 * MS_PER_HOUR + 10_000;
        assert_eq!(
            is_due_for_bot(&ran, &id_a, next_slot, 0, None, false),
            LookAroundDecision::Due
        );

        // Still bounded by the workday/week window.
        let mon_evening = utc_ms_from_local(2025, 1, 6, 21, 0, 0, 0);
        assert_eq!(
            is_due_for_bot(&cfg, &id_a, mon_evening, 0, None, false),
            LookAroundDecision::OutsideWindow
        );
        let tue_start = utc_ms_from_local(2025, 1, 7, 8, 0, 0, 0) + off_a * MS_PER_MINUTE;
        assert_eq!(
            next_due_at_for_bot(&cfg, &id_a, mon_evening, 0, None),
            Some(tue_start)
        );
    }

    #[test]
    fn next_due_at_for_bot_is_earliest_due_across_timezones_and_windows() {
        let base_times = [
            utc_ms_from_local(2025, 1, 4, 3, 0, 0, 0),
            utc_ms_from_local(2025, 1, 6, 7, 59, 0, 0),
            utc_ms_from_local(2025, 1, 6, 9, 15, 0, 0),
        ];
        let configs = [
            armed_cfg(),
            BotLookAroundConfig { start_hour: 22, end_hour: 6, every_hours: 4, ..armed_cfg() },
        ];
        let bot_ids = ["bot-0", "bot-7", "bot-zzz"];

        for cfg in &configs {
            for &tz in &[-300, 0, 480] {
                for &now in &base_times {
                    for bot_id in bot_ids {
                        let limit = Some(now + 20 * MS_PER_MINUTE);
                        let next = next_due_at_for_bot(cfg, bot_id, now, tz, limit)
                            .expect("enabled & armed config must yield a future due timestamp");
                        assert!(next >= now);
                        assert_eq!(
                            is_due_for_bot(cfg, bot_id, next, tz, limit, false),
                            LookAroundDecision::Due,
                            "bot={bot_id} tz={tz} now={now} next={next}"
                        );
                        if next > now {
                            assert_ne!(
                                is_due_for_bot(cfg, bot_id, next - 1, tz, limit, false),
                                LookAroundDecision::Due,
                                "next_due_at_for_bot must be earliest due for bot={bot_id} tz={tz} now={now}"
                            );
                        }
                    }
                }
            }
        }
    }
}
