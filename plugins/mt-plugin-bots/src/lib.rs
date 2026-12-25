//! MultiTerminals Bots backend core (`docs/bots.md`).
//!
//! Owns the in-memory bot registry, item ledger, automation schedules, run history,
//! per-bot home directory files, loopback HTTP dispatch (`/v1/bots/*`), and the
//! background 15-second automation scheduler.

mod api;
pub mod archive;
pub mod cron;
pub mod delivery_queue;
pub mod handoff;
mod hooks;
pub mod home_fs;
pub mod http;
pub mod import_sources;
pub mod local_tools;
pub mod look_around;
pub mod memory_history;
pub mod mcp_tools;
pub mod observability;
pub mod preamble;
pub mod projects;
pub mod recovery;
pub mod retry;
pub mod scheduler;
pub mod secret_scan;
pub mod secrets_dpapi;
mod service;
pub mod skills_manage;
pub mod skills_mount;
pub mod store;
pub mod templates;
pub mod transcript;
pub mod triggers;
pub mod types;
pub mod usage_limit;
pub mod workspaces;

pub use api::*;
#[cfg(test)] mod perf_guard;
#[cfg(test)] mod coordinator_tests;

#[cfg(test)] mod answer_delivery_tests;
#[cfg(test)] mod recovery_orphan_tests;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use mt_host::lock::LockOrRecover;
use mt_host::log::log;

use self::cron::compute_next_run;
use self::delivery_queue::{
    coalesce_deliveries, format_delivery_with_attachments, BotDeliveryKind, BotQueuedDelivery,
    BotRuntimeStateFile, DeliveryQueue,
};
use self::scheduler::{AutomationExecRequest, AutomationExecResult, AutomationRunner, SchedulerHandle};
use self::store::BotStore;
use self::types::{
    BotAccentColor, BotAgent, BotArchiveExportResult, BotArchiveImportResult,
    BotArchiveInspectResult, BotArchiveScanResult, BotAttachmentKind, BotAutomation,
    AnswerDeliveryState, AnswerDeliveryStatus,
    BotAutomationCreateInput, BotAutomationKind, BotAutomationProgressEvent, BotAutomationProgressPhase, BotAutomationRun,
    BotAutomationTrigger, BotAutomationUpdateInput, BotAutomationsFile, BotChangedEvent, BotCreateInput,
    BotExternalImportResult, BotHandoffCreateInput, BotHandoffKind,
    BotHandoffRecord, BotHandoffsFile, BotItem, BotItemAttachment, BotItemAttachmentInput,
    BotItemAuthor, BotItemCreateInput, BotItemKind, BotItemLink, BotItemLinkInput,
    BotItemLinkKind, BotItemPriority, BotItemQuestion, BotItemStatus, BotItemUpdate,
    BotItemUpdateInput, BotItemsFile, BotLookAroundUpdateInput, BotMcpServerUpsertInput,
    BotMemoryUndoResult, BotProfileFiles, BotRecord, BotRegistryFile, BotRunContinueInChatResult,
    BotScheduleKind, BotSessionRecord, BotSessionSource, BotSnapshot, BotStatus,
    BotSuggestionStartResult, BotTakeoverInput, BotTakeoverResult, BotUpdateInput, BotWakeEvent,
    BotTrigger, BotTriggerAction, BotTriggerCreateInput, BotTriggerEvaluateResult,
    BotTriggerUpdateInput, BotTriggersFile,
    BOTS_STORE_VERSION,
    normalize_bot_effort, normalize_bot_permission, validate_bot_effort, validate_bot_permission,
};
use self::usage_limit::{
    recompute_usage_limit_waits, BotItemWaitKind, DetectedUsageLimit, UsageLimitRegistry,
    UsageLimitStop, MAX_AUTO_RESUME_ATTEMPTS,
};

const DEFAULT_PERMISSION: &str = mt_host::agent_policy::DEFAULT_PERMISSION;

static GLOBAL: OnceLock<Arc<BotsService>> = OnceLock::new();
static GROUP_EXTENSION: OnceLock<Arc<dyn BotsGroupExtension>> = OnceLock::new();

/// Optional extension hook registered by `mt-plugin-groups` so `mt-plugin-bots`
/// has zero compile-time dependency on Bot Groups.
pub trait BotsGroupExtension: Send + Sync + 'static {
    fn list_groups_json(&self) -> Vec<serde_json::Value>;
    fn on_bot_deleted(&self, bot_id: &str) -> Vec<String>;
    fn search_group_transcripts(
        &self,
        data_dir: &Path,
        bot_id: Option<&str>,
        group_id: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Vec<observability::BotTranscriptSearchHit>;
}

pub fn register_group_extension(ext: Arc<dyn BotsGroupExtension>) {
    let _ = GROUP_EXTENSION.set(Arc::clone(&ext));
    if let Some(svc) = GLOBAL.get() {
        svc.set_group_extension(ext);
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn parse_snooze_until_ms(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || (!trimmed.contains('T') && !trimmed.contains('t')) {
        return None;
    }
    cron::parse_once_ms(trimmed, 0).ok()
}

fn format_utc_iso_ms(ms: u64) -> String {
    let total_secs = (ms / 1_000) as i64;
    let millis = ms % 1_000;
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let (year, month, day) = cron::civil_from_days(days);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

fn is_item_snoozed_at(item: &BotItem, now_ms: u64) -> bool {
    if item.status.is_terminal() {
        return false;
    }
    item.snoozed_until
        .as_deref()
        .and_then(parse_snooze_until_ms)
        .is_some_and(|until_ms| until_ms > now_ms)
}

fn sweep_expired_snoozes_locked(items: &mut [BotItem], now_ms: u64) -> usize {
    let mut cleared = 0usize;
    for item in items.iter_mut() {
        let Some(raw) = item.snoozed_until.as_deref() else {
            continue;
        };
        let expired_or_invalid = item.status.is_terminal()
            || parse_snooze_until_ms(raw).is_none_or(|until_ms| until_ms <= now_ms);
        if expired_or_invalid {
            item.snoozed_until = None;
            if !item.status.is_terminal() {
                item.updated_at = item.updated_at.max(now_ms);
            }
            cleared += 1;
        }
    }
    cleared
}

/// Store-level forward-compatibility state captured on load and re-emitted on
/// every save so downgrades never drop future-version records, unknown top-level
/// keys, or a higher schema version.
pub(crate) struct PreservedStoreMeta {
    pub registry_version: u32,
    pub registry_preserved_bots: Vec<serde_json::Value>,
    pub registry_extra: serde_json::Map<String, serde_json::Value>,
    pub items_version: u32,
    pub items_preserved: Vec<serde_json::Value>,
    pub items_extra: serde_json::Map<String, serde_json::Value>,
    pub automations_version: u32,
    pub automations_preserved: Vec<serde_json::Value>,
    pub runs_preserved: Vec<serde_json::Value>,
    pub automations_extra: serde_json::Map<String, serde_json::Value>,
    pub handoffs_version: u32,
    pub handoffs_preserved: Vec<serde_json::Value>,
    pub handoffs_extra: serde_json::Map<String, serde_json::Value>,
    pub triggers_version: u32,
    pub triggers_preserved: Vec<serde_json::Value>,
    pub triggers_extra: serde_json::Map<String, serde_json::Value>,
}

pub(crate) struct BotsInner {
    pub bots: Vec<BotRecord>,
    pub items: Vec<BotItem>,
    pub automations: Vec<BotAutomation>,
    pub runs: Vec<BotAutomationRun>,
    pub handoffs: Vec<BotHandoffRecord>,
    pub triggers: Vec<BotTrigger>,
    pub preserved: PreservedStoreMeta,
    pub in_flight: HashSet<String>,
    pub delivery_queue: DeliveryQueue,
    pub usage_limits: UsageLimitRegistry,
    pub waiting_check_back_last_by_bot: HashMap<String, u64>,
    pub pending_tidy_before: HashMap<String, String>,
}

/// Core runtime service backing all Tauri IPC commands, `/v1/bots/*` HTTP routes,
/// and the background automation scheduler.
pub struct BotsService {
    data_dir: PathBuf,
    store: BotStore,
    http_url: String,
    http_token: String,
    mt_bot_script: PathBuf,
    pub(crate) policy_registry: Arc<look_around::ActivePolicyRegistry>,
    pub(crate) runner: Arc<dyn AutomationRunner>,
    pub(crate) inner: Mutex<BotsInner>,
    scheduler: Mutex<Option<SchedulerHandle>>,
    pub(crate) shutdown_flag: Arc<AtomicBool>,
    pub(crate) shutdown_wake: Arc<(Mutex<()>, Condvar)>,
    enabled: AtomicBool,
    app_shutting_down: AtomicBool,
    active_run_sessions: Mutex<HashSet<String>>,
    group_extension: Mutex<Option<Arc<dyn BotsGroupExtension>>>,
    is_test_instance: bool,
}

impl BotsService {
    fn new_internal(
        data_dir: PathBuf,
        http_url: String,
        http_token: String,
        runner: Arc<dyn AutomationRunner>,
        is_test_instance: bool,
        enabled: bool,
    ) -> Arc<Self> {
        let store = BotStore::new(&data_dir);
        let mut registry = store.load_registry();
        let startup_now = now_ms();
        let mut dropped_cancelled_threads = false;
        let mut migrated_main = false;
        let mut normalized_runtime = false;
        for bot in &mut registry.bots {
            let before = bot.sessions.len();
            bot.sessions.retain(|session| !session.is_cancelled_task());
            if bot.sessions.len() != before {
                dropped_cancelled_threads = true;
                bot.updated_at = startup_now;
            }
            if bot.ensure_main_session(startup_now) {
                migrated_main = true;
            }
            if bot.normalize_runtime_fields() {
                normalized_runtime = true;
            }
        }
        if migrated_main || dropped_cancelled_threads || normalized_runtime {
            if let Err(err) = store.save_registry(&registry) {
                log(
                    "bots",
                    "failed to persist startup registry cleanup",
                    Some(&err),
                );
            }
        }
        let items_file = store.load_items();
        let automations_file = store.load_automations();
        let triggers_file = store.load_triggers();
        let handoffs_file = handoff::load_handoffs(store.bots_dir());
        let runtime_state = delivery_queue::load_runtime_state(store.bots_dir());

        let mt_bot_script = data_dir.join("mt-bot.mjs");

        // Reconcile mounted linked-project skills for existing bots at startup (best-effort).
        for bot in &registry.bots {
            let home = Path::new(&bot.home_path);
            if home.is_dir()
                && (!bot.linked_projects.is_empty()
                    || home.join("skills").is_dir()
                    || skills_mount::manifest_path(home).is_file())
            {
                if let Err(err) = skills_mount::sync_bot_skills_with_disabled(
                    home,
                    &bot.linked_projects,
                    &bot.disabled_skills,
                ) {
                    log(
                        "bots",
                        "startup skills mount sync failed for bot",
                        Some(&format!("{}: {err}", bot.id)),
                    );
                }
            }
        }

        Arc::new(Self {
            data_dir,
            store,
            http_url,
            http_token,
            mt_bot_script,
            policy_registry: Arc::new(look_around::ActivePolicyRegistry::new()),
            runner,
            inner: Mutex::new(BotsInner {
                bots: registry.bots,
                items: items_file.items,
                automations: automations_file.automations,
                runs: automations_file.runs,
                handoffs: handoffs_file.handoffs,
                triggers: triggers_file.triggers,
                preserved: PreservedStoreMeta {
                    registry_version: registry.version,
                    registry_preserved_bots: registry.preserved_bots,
                    registry_extra: registry.extra,
                    items_version: items_file.version,
                    items_preserved: items_file.preserved_items,
                    items_extra: items_file.extra,
                    automations_version: automations_file.version,
                    automations_preserved: automations_file.preserved_automations,
                    runs_preserved: automations_file.preserved_runs,
                    automations_extra: automations_file.extra,
                    handoffs_version: handoffs_file.version,
                    handoffs_preserved: handoffs_file.preserved_handoffs,
                    handoffs_extra: handoffs_file.extra,
                    triggers_version: triggers_file.version,
                    triggers_preserved: triggers_file.preserved_triggers,
                    triggers_extra: triggers_file.extra,
                },
                in_flight: HashSet::new(),
                delivery_queue: DeliveryQueue::new(runtime_state.queued_deliveries),
                usage_limits: UsageLimitRegistry::new(runtime_state.usage_limits),
                waiting_check_back_last_by_bot: HashMap::new(),
                pending_tidy_before: HashMap::new(),
            }),
            scheduler: Mutex::new(None),
            shutdown_flag: Arc::new(AtomicBool::new(!enabled)),
            shutdown_wake: Arc::new((Mutex::new(()), Condvar::new())),
            enabled: AtomicBool::new(enabled),
            app_shutting_down: AtomicBool::new(false),
            active_run_sessions: Mutex::new(HashSet::new()),
            group_extension: Mutex::new(None),
            is_test_instance,
        })
    }

    #[doc(hidden)]
    pub fn new_for_test(
        data_dir: PathBuf,
        runner: Arc<dyn AutomationRunner>,
    ) -> Arc<Self> {
        Self::new_internal(
            data_dir,
            "http://127.0.0.1:49999".to_string(),
            "test-token".to_string(),
            runner,
            true,
            true,
        )
    }
}

struct ToolSecretUpsert<'a> {
    data_dir: &'a Path,
    bot_id: &'a str,
    default_cred_id: String,
    existing_cred_id: Option<&'a str>,
    existing_names: &'a [String],
    incoming: Option<&'a std::collections::BTreeMap<String, String>>,
    remove_keys: &'a [String],
    replace_secrets: bool,
}

fn upsert_tool_secret_map(req: ToolSecretUpsert<'_>) -> Result<(Option<String>, Vec<String>), String> {
    let incoming_clean: std::collections::BTreeMap<String, String> = req.incoming.into_iter().flatten()
        .filter_map(|(k, v)| { let kt = k.trim(); (!kt.is_empty() && !v.is_empty()).then(|| (kt.to_string(), v.clone())) })
        .collect();
    let has_removals = req.remove_keys.iter().any(|k| !k.trim().is_empty());
    let no_change = if req.replace_secrets { req.incoming.is_none() && req.remove_keys.is_empty() } else { incoming_clean.is_empty() && !has_removals };
    if no_change {
        return Ok((req.existing_cred_id.map(str::to_string), req.existing_names.to_vec()));
    }
    let mut next_map = if req.replace_secrets {
        std::collections::BTreeMap::new()
    } else if let Some(old_id) = req.existing_cred_id {
        secrets_dpapi::read_secret_map(req.data_dir, req.bot_id, old_id)?.unwrap_or_default()
    } else {
        std::collections::BTreeMap::new()
    };
    if req.replace_secrets {
        next_map.extend(incoming_clean);
        for rk in req.remove_keys { next_map.remove(rk); next_map.remove(rk.trim()); }
    } else {
        for rk in req.remove_keys {
            let kt = rk.trim();
            if !kt.is_empty() { next_map.remove(rk); next_map.remove(kt); }
        }
        next_map.extend(incoming_clean);
    }
    if next_map.is_empty() {
        if let Some(old_id) = req.existing_cred_id { let _ = secrets_dpapi::delete_secret(req.data_dir, req.bot_id, old_id); }
        return Ok((None, Vec::new()));
    }
    let cred_id = req.existing_cred_id.map(str::to_string).unwrap_or(req.default_cred_id);
    secrets_dpapi::write_secret_map(req.data_dir, req.bot_id, &cred_id, &next_map)?;
    Ok((Some(cred_id), next_map.keys().cloned().collect()))
}

fn resolve_user_home_dir() -> Option<PathBuf> {
    let raw = mt_host::paths::home_dir();
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

pub fn abort_sessions_async(session_ids: Vec<String>) {
    if session_ids.is_empty() { return; }
    let _ = std::thread::Builder::new().name("mt-bot-group-abort".into()).spawn(move || {
        for sid in session_ids { let _ = mt_host::host_spi::close_chat_session(&sid, "bot_group_stop"); }
    });
}

fn parse_agent_hint(hint: Option<&str>) -> BotAgent {
    hint.and_then(mt_host::agent_kind::AgentKind::parse).map(BotAgent::from).unwrap_or(BotAgent::Pi)
}

fn write_skill_bundle_files(home_dir: &Path, slug: &str, files: &[(String, String)]) -> Result<(), String> {
    let skills_root = home_dir.join("skills");
    std::fs::create_dir_all(&skills_root).map_err(|e| format!("failed to create skills dir: {e}"))?;
    let skill_dir = skills_root.join(slug);
    if !skill_dir.starts_with(&skills_root) { return Err(format!("unsafe skill slug: {slug}")); }
    std::fs::create_dir_all(&skill_dir).map_err(|e| format!("failed to create skill dir '{}': {e}", skill_dir.display()))?;
    for (rel_path, content) in files {
        let mut target = skill_dir.clone();
        for comp in Path::new(rel_path).components() {
            match comp {
                std::path::Component::Normal(part) => target.push(part),
                _ => return Err(format!("refused unsafe relative skill file path '{rel_path}'")),
            }
        }
        if !target.starts_with(&skill_dir) { return Err(format!("refused skill file outside skill dir: {rel_path}")); }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("failed to create skill subdir: {e}"))?;
        }
        store::atomic_write(&target, content.as_bytes())?;
    }
    Ok(())
}

fn kind_label(kind: BotHandoffKind) -> &'static str {
    match kind { BotHandoffKind::Handoff => "handoff", BotHandoffKind::Question => "question", BotHandoffKind::Status => "status update" }
}

fn resolve_bot_id_for_target(bots: &[BotRecord], target_id: &str, workers: &[mt_host::host_spi::HostWorkerRecord]) -> Option<String> {
    let find_bot = |sid: &str| bots.iter().find(|b| {
        b.active_session_id.as_deref() == Some(sid) || b.sessions.iter().any(|s| s.id == sid || s.session_id == sid)
    }).map(|b| b.id.clone());
    find_bot(target_id).or_else(|| workers.iter().find(|w| w.id == target_id).and_then(|w| find_bot(&w.parent_session_id)))
}

fn auto_resume_allowed_for_stop(bots: &[BotRecord], stop: &UsageLimitStop) -> bool {
    stop.bot_id.as_deref().is_some_and(|bid| {
        bots.iter().find(|b| b.id == bid).is_some_and(|b| b.status == BotStatus::Active && b.auto_resume_on_limit)
    })
}

fn active_targets_for_item(
    item: &BotItem, bots: &[BotRecord], workers: &[mt_host::host_spi::HostWorkerRecord], usage_limits: &UsageLimitRegistry,
) -> Vec<String> {
    let sid = item.session_id.as_deref().filter(|s| !s.is_empty()).or_else(|| {
        bots.iter().find(|b| b.id == item.bot_id).and_then(|b| {
            b.active_session_id.as_deref().or_else(|| b.sessions.last().map(|s| s.session_id.as_str()))
        })
    });
    let Some(sid) = sid.filter(|s| !s.is_empty()) else { return Vec::new() };
    let mut targets: Vec<String> = workers.iter().filter(|w| {
        let linked = w.bot_item_id.as_deref() == Some(item.id.as_str())
            || item.links.iter().any(|l| l.kind == BotItemLinkKind::Worker && l.r#ref == w.id);
        (w.parent_session_id == sid || linked) && (w.status.is_active() || usage_limits.is_limited(&w.id))
    }).map(|w| w.id.clone()).collect();
    if targets.is_empty() || usage_limits.is_limited(sid) { targets.push(sid.to_string()); }
    targets
}

fn recompute_items_for_limits_locked(inner: &mut BotsInner, workers: &[mt_host::host_spi::HostWorkerRecord], now: u64) -> bool {
    let (bots_ref, limits_ref) = (&inner.bots, &inner.usage_limits);
    !recompute_usage_limit_waits(&mut inner.items, |item| active_targets_for_item(item, bots_ref, workers, limits_ref), limits_ref, now).is_empty()
}

fn escalate_exhausted_items_locked(inner: &mut BotsInner, stop: &UsageLimitStop, workers: &[mt_host::host_spi::HostWorkerRecord], now: u64) -> bool {
    let (mut dirty, bots_ref, limits_ref) = (false, &inner.bots, &inner.usage_limits);
    for item in &mut inner.items {
        let targeted = matches!(item.status, BotItemStatus::Working | BotItemStatus::Waiting)
            && (item.wait_kind == Some(BotItemWaitKind::UsageLimit) || item.status == BotItemStatus::Working)
            && active_targets_for_item(item, bots_ref, workers, limits_ref).iter().any(|t| t == &stop.target_id);
        if !targeted { continue; }
        let msg = format!("Auto-resume failed after {MAX_AUTO_RESUME_ATTEMPTS} attempts due to provider usage limit ({}). Please verify quota or resume manually.", stop.reason);
        item.status = BotItemStatus::NeedsYou;
        item.wait_kind = None; item.wait_reason = None; item.resume_at = None; item.waiting_check_back_at = None;
        item.question = Some(BotItemQuestion { prompt: msg.clone(), options: vec!["Retry now".into(), "Keep waiting".into()] });
        item.updated_at = now;
        item.updates.push(BotItemUpdate {
            id: mt_host::mint_id("upd"), author: BotItemAuthor::Bot, text: msg,
            status: Some(BotItemStatus::NeedsYou), created_at: now, attachments: Vec::new(),
        });
        dirty = true;
    }
    dirty
}

pub const WAITING_CHECK_BACK_AFTER_MS: u64 = 3 * 24 * 60 * 60 * 1000;
pub const WAITING_CHECK_BACK_THROTTLE_MS: u64 = 15 * 60 * 1000;
pub const MAX_ITEM_ATTACHMENTS: usize = 8;
pub const MAX_ITEM_ATTACHMENT_BYTES: u64 = 10 * 1024 * 1024;

pub fn resolve_item_attachments(inputs: &[BotItemAttachmentInput]) -> Result<Vec<BotItemAttachment>, String> {
    if inputs.len() > MAX_ITEM_ATTACHMENTS {
        return Err(format!("too many attachments: {} (max {MAX_ITEM_ATTACHMENTS})", inputs.len()));
    }
    let mut out = Vec::with_capacity(inputs.len());
    for entry in inputs {
        let (raw_path, explicit_name) = match entry {
            BotItemAttachmentInput::Path(p) => (p.as_str(), None),
            BotItemAttachmentInput::Object { path, name, .. } => (path.as_str(), name.as_deref()),
        };
        let trimmed = raw_path.trim();
        if trimmed.is_empty() { return Err("attachment path cannot be empty".into()); }
        let path = Path::new(trimmed);
        if !path.is_absolute() { return Err(format!("attachment path must be absolute: {trimmed}")); }
        let meta = std::fs::metadata(path).map_err(|_| format!("attachment file does not exist: {trimmed}"))?;
        if !meta.is_file() { return Err(format!("attachment path is not a file: {trimmed}")); }
        let size = meta.len();
        if size > MAX_ITEM_ATTACHMENT_BYTES { return Err(format!("attachment '{trimmed}' exceeds 10 MiB limit ({size} bytes)")); }
        let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
        let kind = match ext.as_str() { "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => BotAttachmentKind::Image, _ => BotAttachmentKind::File };
        let name = explicit_name.map(str::trim).filter(|s| !s.is_empty())
            .and_then(|s| s.rsplit(['/', '\\']).next()).filter(|s| !s.is_empty()).map(ToOwned::to_owned)
            .or_else(|| path.file_name().map(|f| f.to_string_lossy().to_string()).filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "attachment".into());
        out.push(BotItemAttachment { kind, name, path: trimmed.into(), size });
    }
    Ok(out)
}

fn clean_opt(val: Option<String>) -> Option<String> { val.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) }

fn derive_avatar(name: &str) -> String {
    let initials: String = name.split_whitespace().filter_map(|w| w.chars().next()).take(2).collect::<String>().to_ascii_uppercase();
    if initials.is_empty() { "BT".into() } else { initials }
}

fn default_soul_markdown(name: &str, role: &str) -> String {
    let role_line = if role.is_empty() { "Local AI teammate in MultiTerminals." } else { role };
    format!("# {name}\n\n## Role\n{role_line}\n\n## Operating Principles\n- Be concise, accurate, and grounded in local repository state.\n- Record recurring findings in `MEMORY.md` and dated notes in `memory/`.\n- Use work items to track multi-step tasks and ask clear decision questions when blocked.\n")
}

fn default_memory_markdown(name: &str) -> String {
    format!("# Memory — {name}\n\n## Key Context\n- (No notes recorded yet.)\n")
}
#[cfg(test)]
mod tests;
