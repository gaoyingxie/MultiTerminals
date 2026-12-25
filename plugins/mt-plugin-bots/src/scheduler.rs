//! Background automation scheduler for MultiTerminals Bots.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mt_host::execution_policy::SessionExecutionPolicy;
use mt_host::lock::LockOrRecover;
use mt_host::log::log;

use super::cron::{compute_next_run, local_offset_secs};
use super::look_around::{
    self, build_look_around_prompt, ExecutionPolicy as GuardExecutionPolicy, SuggestionStore,
};
use super::preamble::{automation_rules, memory_tidy_up_rules};
use super::retry::{classify_error, sleep_interruptible, RetryPolicy};
use super::transcript;
use super::types::{
    BotAutomation, BotAutomationKind, BotAutomationProgressEvent, BotAutomationProgressPhase,
    BotAutomationRun, BotAutomationRunStatus, BotAutomationTrigger, BotRecord, BotScheduleKind,
    BotStatus, BotTrigger,
};
use super::{memory_history, now_ms, BotsInner, BotsService};

pub const CATCHUP_GRACE_MS: u64 = 15 * 60 * 1000;
pub const MAX_RUNS_HISTORY: usize = 100;
pub const TICK_INTERVAL_SECS: u64 = 15;
pub const LOOK_AROUND_AUTOMATION_PREFIX: &str = "look_around:";

pub type ProgressCallback = Arc<dyn Fn(BotAutomationProgressEvent) + Send + Sync>;

pub fn look_around_automation_id(bot_id: &str) -> String { format!("{LOOK_AROUND_AUTOMATION_PREFIX}{bot_id}") }

fn execution_policy_for_automation(automation: &BotAutomation) -> SessionExecutionPolicy {
    if automation.id.starts_with(LOOK_AROUND_AUTOMATION_PREFIX) { SessionExecutionPolicy::ReadOnly }
    else if automation.kind == BotAutomationKind::TidyUp { SessionExecutionPolicy::MemoryOnly }
    else { SessionExecutionPolicy::Full }
}

fn run_kind_for_automation(automation: &BotAutomation) -> String {
    if automation.id.starts_with(LOOK_AROUND_AUTOMATION_PREFIX) { "look_around" }
    else if automation.id.starts_with(super::triggers::TRIGGER_AUTOMATION_PREFIX) { "trigger" }
    else if automation.kind == BotAutomationKind::TidyUp { "tidy_up" }
    else { "automation" }.to_string()
}

#[derive(Clone)]
pub struct AutomationExecRequest {
    pub bot: BotRecord,
    pub automation: BotAutomation,
    pub run_id: String,
    pub run_session_id: String,
    pub execution_policy: SessionExecutionPolicy,
    pub prompt: String,
    pub attempt: u32,
    pub max_attempts: u32,
    pub progress: Option<ProgressCallback>,
}

impl std::fmt::Debug for AutomationExecRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutomationExecRequest")
            .field("bot_id", &self.bot.id)
            .field("automation_id", &self.automation.id)
            .field("run_id", &self.run_id)
            .field("run_session_id", &self.run_session_id)
            .field("execution_policy", &self.execution_policy)
            .field("attempt", &self.attempt)
            .field("max_attempts", &self.max_attempts)
            .finish()
    }
}

impl AutomationExecRequest {
    pub fn emit_progress(
        &self,
        phase: BotAutomationProgressPhase,
        status_line: Option<String>,
        text_preview: Option<String>,
        next_retry_at: Option<u64>,
    ) {
        if let Some(cb) = &self.progress {
            cb(BotAutomationProgressEvent {
                run_id: self.run_id.clone(), automation_id: self.automation.id.clone(),
                bot_id: self.bot.id.clone(), phase, attempt: self.attempt, max_attempts: self.max_attempts,
                status_line, text_preview, next_retry_at, ts: now_ms(),
            });
        }
    }
}

#[derive(Debug, Clone)]
pub struct AutomationExecResult {
    pub reply_text: String,
    pub session_id: Option<String>,
    pub activity: Vec<String>,
    pub has_transcript: bool,
}

pub trait AutomationRunner: Send + Sync + 'static {
    fn execute(&self, req: AutomationExecRequest) -> Result<AutomationExecResult, String>;
}

pub struct SchedulerHandle {
    stop: Arc<AtomicBool>,
    wake: Arc<(Mutex<()>, Condvar)>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl SchedulerHandle {
    pub fn start(service: Weak<BotsService>, stop: Arc<AtomicBool>, wake: Arc<(Mutex<()>, Condvar)>) -> Self {
        let (stop_bg, wake_bg) = (Arc::clone(&stop), Arc::clone(&wake));
        let handle = thread::Builder::new().name("mt-bots-scheduler".into()).spawn(move || {
            let mut startup_recovery_done = false;
            if let Some(svc) = service.upgrade() {
                if !svc.is_shutting_down() {
                    startup_recovery_done = super::recovery::run_startup_recovery_once(&svc, now_ms());
                    let now = now_ms();
                    for item in prepare_startup_catchup(&svc, now) { spawn_execution(Arc::clone(&svc), item); }
                    svc.process_due_usage_limit_resumes(now);
                    svc.sweep_expired_snoozes(now);
                    svc.sweep_waiting_check_backs(now);
                }
            } else { return; }

            let tick = Duration::from_secs(TICK_INTERVAL_SECS);
            let (mut last_trigger_sweep, mut last_recovery_sweep) = (Instant::now(), Instant::now());
            while !stop_bg.load(Ordering::Acquire) {
                {
                    let (lock, cvar) = &*wake_bg;
                    let _ = cvar.wait_timeout(lock.lock_or_recover(), tick);
                }
                if stop_bg.load(Ordering::Acquire) { break; }
                let Some(svc) = service.upgrade() else { break };
                if svc.is_shutting_down() { break; }
                let now = now_ms();
                if !startup_recovery_done {
                    // Deferred at boot because orchestration backend was not ready yet: retry on ticks
                    // until confirmed ready, then run startup recovery once.
                    startup_recovery_done = super::recovery::run_startup_recovery_once(&svc, now);
                    if startup_recovery_done {
                        last_recovery_sweep = Instant::now();
                    }
                }
                for item in prepare_due_tick(&svc, now) { spawn_execution(Arc::clone(&svc), item); }
                for item in prepare_due_look_around(&svc, now) { spawn_execution(Arc::clone(&svc), item); }
                svc.process_due_usage_limit_resumes(now);
                svc.sweep_expired_snoozes(now);
                if startup_recovery_done && last_recovery_sweep.elapsed() >= Duration::from_secs(super::recovery::RECOVERY_SWEEP_INTERVAL_SECS) {
                    last_recovery_sweep = Instant::now();
                    svc.rehome_orphaned_deliveries();
                    svc.flush_delivery_queue();
                    svc.sweep_orphaned_items(now);
                }
                if last_trigger_sweep.elapsed() >= Duration::from_secs(super::triggers::TRIGGER_SWEEP_INTERVAL_SECS) {
                    last_trigger_sweep = Instant::now();
                    svc.evaluate_due_triggers(now);
                }
            }
        });
        let join = handle.map_err(|e| log("bots", "failed to spawn scheduler thread", Some(&e.to_string()))).ok();
        Self { stop, wake, thread: Mutex::new(join) }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        let (lock, cvar) = &*self.wake;
        let guard = lock.lock_or_recover();
        cvar.notify_all();
        drop(guard);
        if let Some(h) = self.thread.lock_or_recover().take() { let _ = h.join(); }
    }
}

pub fn is_quiet_reply(text: &str) -> bool {
    let stripped = text.trim()
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, '`' | '\'' | '"' | '*' | '_' | '.' | '!' | '?' | ':' | ';' | '-' | '(' | ')' | '[' | ']'))
        .trim();
    stripped.eq_ignore_ascii_case("NO_REPLY")
}

pub(crate) struct PendingDispatch {
    pub req: AutomationExecRequest,
}

fn make_running_run(
    run_id: &str,
    automation_id: &str,
    bot_id: &str,
    trigger: BotAutomationTrigger,
    started_at: u64,
    kind: String,
) -> BotAutomationRun {
    BotAutomationRun {
        id: run_id.to_string(), automation_id: automation_id.to_string(), bot_id: bot_id.to_string(),
        trigger, status: BotAutomationRunStatus::Running, started_at, finished_at: None,
        duration_ms: 0, summary: None, error: None, session_id: None, item_id: None,
        attempts: 1, retried_reason: None, activity: Vec::new(), has_transcript: false,
        kind: Some(kind), extra: serde_json::Map::new(),
    }
}

fn make_dispatch(
    bot: BotRecord,
    automation: BotAutomation,
    run_id: String,
    execution_policy: SessionExecutionPolicy,
    prompt: String,
) -> PendingDispatch {
    let run_session_id = format!("botrun_{run_id}");
    PendingDispatch {
        req: AutomationExecRequest {
            bot, automation, run_id, run_session_id, execution_policy, prompt,
            attempt: 1, max_attempts: RetryPolicy::default().max_attempts, progress: None,
        },
    }
}

fn commit_runs_and_prune(inner: &mut BotsInner, new_runs: Vec<BotAutomationRun>) {
    let mut evicted_bots = HashSet::new();
    for run in new_runs {
        if let Some(evicted) = push_run_capped_returning_evicted(&mut inner.runs, run) {
            evicted_bots.insert(evicted.bot_id);
        }
    }
    prune_evicted_transcripts(&inner.bots, &inner.runs, &evicted_bots);
}

pub(crate) fn build_automation_prompt(automation: &BotAutomation, trigger: BotAutomationTrigger) -> String {
    let trigger_label = match trigger {
        BotAutomationTrigger::Schedule => "scheduled",
        BotAutomationTrigger::Manual => "manual",
        BotAutomationTrigger::Catchup => "startup catch-up",
    };
    let tidy = if automation.kind == BotAutomationKind::TidyUp {
        memory_tidy_up_rules()
    } else {
        ""
    };
    format!(
        "{}{tidy}\n## Automation Run\n- Title: {}\n- Automation ID: {}\n- Trigger: {trigger_label}\n- Schedule: {:?} `{}`\n\n### Task\n{}\n",
        automation_rules(automation.kind == BotAutomationKind::TidyUp),
        automation.title, automation.id, automation.schedule_kind, automation.schedule_expr, automation.prompt.trim()
    )
}

pub(crate) fn prepare_startup_catchup(service: &BotsService, now: u64) -> Vec<PendingDispatch> {
    prepare_scheduled_automations(service, now, true)
}

pub(crate) fn prepare_due_tick(service: &BotsService, now: u64) -> Vec<PendingDispatch> {
    service.sweep_waiting_check_backs(now);
    prepare_scheduled_automations(service, now, false)
}

fn prepare_scheduled_automations(service: &BotsService, now: u64, is_catchup: bool) -> Vec<PendingDispatch> {
    let (mut dispatches, mut changed) = (Vec::new(), false);
    let trigger = if is_catchup { BotAutomationTrigger::Catchup } else { BotAutomationTrigger::Schedule };
    {
        let mut inner = service.inner.lock_or_recover();
        let mut new_runs = Vec::new();
        {
            let BotsInner { bots, automations, in_flight, pending_tidy_before, .. } = &mut *inner;
            for automation in automations.iter_mut() {
                if !automation.enabled { continue; }
                let Some(due_at) = automation.next_run_at else {
                    if is_catchup && automation.schedule_kind != BotScheduleKind::Once {
                        if let Ok(next) = compute_next_run(&automation.schedule_kind, &automation.schedule_expr, now) {
                            automation.next_run_at = next;
                            changed = true;
                        }
                    }
                    continue;
                };
                if due_at > now { continue; }
                let next_future = compute_next_run(&automation.schedule_kind, &automation.schedule_expr, now).ok().flatten();
                automation.next_run_at = next_future;
                if automation.schedule_kind == BotScheduleKind::Once && next_future.is_none() {
                    automation.enabled = false;
                }
                automation.updated_at = now;
                changed = true;
                if is_catchup && now.saturating_sub(due_at) > CATCHUP_GRACE_MS { continue; }
                let Some(bot) = bots.iter().find(|b| b.id == automation.bot_id) else { continue };
                if bot.status == BotStatus::Paused {
                    let msg = if is_catchup { "Skipped catch-up: bot is paused" } else { "Skipped: bot is paused" };
                    let run = make_skipped_run(automation, trigger, now, msg);
                    automation.last_run_at = Some(now);
                    automation.last_status = Some(BotAutomationRunStatus::Skipped);
                    automation.last_summary = run.summary.clone();
                    new_runs.push(run);
                    continue;
                }
                if in_flight.contains(&automation.id) {
                    let msg = if is_catchup { "Skipped catch-up: automation already running" } else { "Skipped: previous run still in progress" };
                    new_runs.push(make_skipped_run(automation, trigger, now, msg));
                    continue;
                }
                if automation.kind == BotAutomationKind::TidyUp {
                    let home = Path::new(&bot.home_path);
                    let fingerprint = memory_history::memory_fingerprint(home);
                    let last = memory_history::load_history(service.store.bots_dir(), &bot.id).last_tidy_fingerprint;
                    if fingerprint.is_empty() || last.as_deref() == Some(fingerprint.as_str()) {
                        let msg = if fingerprint.is_empty() {
                            "Skipped: no memory changes to tidy"
                        } else {
                            "Skipped: no memory changes since last tidy-up"
                        };
                        let run = make_skipped_run(automation, trigger, now, msg);
                        automation.last_run_at = Some(now);
                        automation.last_status = Some(BotAutomationRunStatus::Skipped);
                        automation.last_summary = run.summary.clone();
                        new_runs.push(run);
                        continue;
                    }
                }
                let run_id = mt_host::mint_id("run");
                if automation.kind == BotAutomationKind::TidyUp {
                    if let Ok(before) = memory_history::read_memory_file(Path::new(&bot.home_path)) {
                        pending_tidy_before.insert(run_id.clone(), before);
                    }
                }
                let policy = execution_policy_for_automation(automation);
                new_runs.push(make_running_run(&run_id, &automation.id, &automation.bot_id, trigger, now, run_kind_for_automation(automation)));
                in_flight.insert(automation.id.clone());
                let prompt = build_automation_prompt(automation, trigger);
                dispatches.push(make_dispatch(bot.clone(), automation.clone(), run_id, policy, prompt));
            }
        }
        commit_runs_and_prune(&mut inner, new_runs);
        if changed {
            if let Err(e) = service.persist_automations_locked(&inner) {
                log("bots", if is_catchup { "failed to persist automations after startup catch-up" } else { "failed to persist automations after scheduler tick" }, Some(&e));
            }
        }
    }
    if changed {
        service.emit_changed(if is_catchup { "automation_catchup" } else { "automation_tick" });
    }
    dispatches
}

pub(crate) fn prepare_manual_run(
    service: &BotsService,
    automation_id: &str,
    now: u64,
) -> Result<(BotAutomationRun, PendingDispatch), String> {
    let (run, dispatch) = {
        let mut inner = service.inner.lock_or_recover();
        let automation = inner.automations.iter().find(|a| a.id == automation_id).cloned()
            .ok_or_else(|| format!("automation not found: {automation_id}"))?;
        let bot = inner.bots.iter().find(|b| b.id == automation.bot_id).cloned()
            .ok_or_else(|| format!("bot not found: {}", automation.bot_id))?;
        if inner.in_flight.contains(&automation.id) {
            return Err("automation already has a run in progress".into());
        }
        let run_id = mt_host::mint_id("run");
        if automation.kind == BotAutomationKind::TidyUp {
            if let Ok(before) = memory_history::read_memory_file(Path::new(&bot.home_path)) {
                inner.pending_tidy_before.insert(run_id.clone(), before);
            }
        }
        let policy = execution_policy_for_automation(&automation);
        let run = make_running_run(&run_id, &automation.id, &automation.bot_id, BotAutomationTrigger::Manual, now, run_kind_for_automation(&automation));
        inner.in_flight.insert(automation.id.clone());
        commit_runs_and_prune(&mut inner, vec![run.clone()]);
        service.persist_automations_locked(&inner)?;
        let prompt = build_automation_prompt(&automation, BotAutomationTrigger::Manual);
        (run, make_dispatch(bot, automation, run_id, policy, prompt))
    };
    service.emit_changed("automation_run_started");
    Ok((run, dispatch))
}

fn build_synthetic_look_around_automation(bot: &BotRecord, now: u64) -> BotAutomation {
    BotAutomation {
        id: look_around_automation_id(&bot.id), bot_id: bot.id.clone(),
        title: "Look around".into(), prompt: "Read-only proactive scan of linked projects".into(),
        kind: BotAutomationKind::Standard, enabled: bot.look_around.enabled,
        schedule_kind: BotScheduleKind::Interval, schedule_expr: format!("{}h", bot.look_around.every_hours.max(1)),
        last_run_at: bot.look_around.last_seen_at, next_run_at: None, last_status: None,
        last_summary: None, created_at: now, updated_at: now, extra: serde_json::Map::new(),
    }
}

fn build_full_look_around_prompt(bot: &BotRecord, bot_cmd: &str, now: u64) -> String {
    let (mut open_titles, mut dismissed_titles) = (Vec::new(), Vec::new());
    let home = Path::new(&bot.home_path);
    if home.is_dir() {
        let mut store = SuggestionStore::open(home);
        let _ = store.prune_expired(now);
        for s in store.list_all() {
            match s.status {
                look_around::BotSuggestionStatus::Open => open_titles.push(s.title.clone()),
                look_around::BotSuggestionStatus::Dismissed => dismissed_titles.push(s.title.clone()),
                _ => {}
            }
        }
    }
    let body = build_look_around_prompt(&bot.name, &bot.linked_projects, &open_titles, &dismissed_titles);
    format!("{}\n\n{body}\n\nUse `{bot_cmd} suggest --title \"...\" --rationale \"...\" [--project \"...\"] [--priority normal|high]` to submit suggestions.", automation_rules(false))
}

pub(crate) fn prepare_due_look_around(service: &BotsService, now: u64) -> Vec<PendingDispatch> {
    let (mut dispatches, mut changed, bot_cmd) = (Vec::new(), false, service.bot_cmd());
    let tz_offset_minutes = (local_offset_secs() / 60) as i32;
    {
        let mut inner = service.inner.lock_or_recover();
        let usage_limits_list = inner.usage_limits.list();
        let (mut new_runs, mut registry_dirty) = (Vec::new(), false);
        {
            let BotsInner { bots, in_flight, .. } = &mut *inner;
            for bot in bots.iter_mut() {
                if bot.status == BotStatus::Paused { continue; }
                let auto_id = look_around_automation_id(&bot.id);
                let usage_limit_reset_at = usage_limits_list.iter()
                    .filter(|u| u.bot_id.as_deref() == Some(bot.id.as_str()))
                    .map(|u| u.reset_at).max();
                if !look_around::is_due_for_bot(&bot.look_around, &bot.id, now, tz_offset_minutes, usage_limit_reset_at, in_flight.contains(&auto_id)).is_due() {
                    continue;
                }
                let run_id = mt_host::mint_id("run");
                let synthetic_auto = build_synthetic_look_around_automation(bot, now);
                let prompt = build_full_look_around_prompt(bot, &bot_cmd, now);
                new_runs.push(make_running_run(&run_id, &auto_id, &bot.id, BotAutomationTrigger::Schedule, now, "look_around".into()));
                in_flight.insert(auto_id);
                bot.look_around.last_seen_at = Some(now);
                bot.updated_at = now;
                registry_dirty = true;
                changed = true;
                dispatches.push(make_dispatch(bot.clone(), synthetic_auto, run_id, SessionExecutionPolicy::ReadOnly, prompt));
            }
        }
        commit_runs_and_prune(&mut inner, new_runs);
        if registry_dirty {
            if let Err(e) = service.persist_registry_locked(&inner) {
                log("bots", "failed to persist registry after look_around dispatch", Some(&e));
            }
        }
        if changed {
            if let Err(e) = service.persist_automations_locked(&inner) {
                log("bots", "failed to persist runs after look_around dispatch", Some(&e));
            }
        }
    }
    if changed { service.emit_changed("look_around_started"); }
    dispatches
}

pub(crate) struct TriggerRunDispatch<'a> {
    pub(crate) bot: &'a BotRecord,
    pub(crate) trigger: &'a BotTrigger,
    pub(crate) prompt: String,
    pub(crate) run_trigger: BotAutomationTrigger,
    pub(crate) now: u64,
}

pub(crate) fn enqueue_trigger_run_locked(
    inner: &mut BotsInner,
    dispatch: TriggerRunDispatch<'_>,
) -> Option<(String, PendingDispatch)> {
    let TriggerRunDispatch { bot, trigger, prompt, run_trigger, now } = dispatch;
    let auto_id = super::triggers::trigger_automation_id(&trigger.id);
    if inner.in_flight.contains(&auto_id) { return None; }
    let synthetic_auto = BotAutomation {
        id: auto_id.clone(), bot_id: bot.id.clone(), title: trigger.title.clone(),
        prompt: trigger.prompt_template.clone(), kind: BotAutomationKind::Standard,
        enabled: trigger.enabled, schedule_kind: BotScheduleKind::Interval,
        schedule_expr: format!("{}s", trigger.cooldown_secs), last_run_at: trigger.last_fired_at,
        next_run_at: None, last_status: None, last_summary: None,
        created_at: trigger.created_at, updated_at: now, extra: serde_json::Map::new(),
    };
    let full_prompt = format!("{}\n\n{prompt}", automation_rules(false));
    let run_id = mt_host::mint_id("run");
    let run = make_running_run(&run_id, &auto_id, &bot.id, run_trigger, now, "trigger".into());
    inner.in_flight.insert(auto_id);
    commit_runs_and_prune(inner, vec![run]);
    Some((run_id.clone(), make_dispatch(bot.clone(), synthetic_auto, run_id, SessionExecutionPolicy::Full, full_prompt)))
}

pub(crate) fn prepare_manual_look_around(
    service: &BotsService,
    bot_id: &str,
    now: u64,
) -> Result<(BotAutomationRun, PendingDispatch), String> {
    let bot_cmd = service.bot_cmd();
    let (run, dispatch) = {
        let mut inner = service.inner.lock_or_recover();
        let auto_id = look_around_automation_id(bot_id);
        if inner.in_flight.contains(&auto_id) {
            return Err("look around already has a run in progress for this bot".into());
        }
        let bot = inner.bots.iter_mut().find(|b| b.id == bot_id)
            .ok_or_else(|| format!("bot not found: {bot_id}"))?;
        let run_id = mt_host::mint_id("run");
        let synthetic_auto = build_synthetic_look_around_automation(bot, now);
        let prompt = build_full_look_around_prompt(bot, &bot_cmd, now);
        let run = make_running_run(&run_id, &auto_id, &bot.id, BotAutomationTrigger::Manual, now, "look_around".into());
        bot.look_around.last_manual_run_at = Some(now);
        bot.updated_at = now;
        let bot_cloned = bot.clone();
        inner.in_flight.insert(auto_id);
        commit_runs_and_prune(&mut inner, vec![run.clone()]);
        service.persist_registry_locked(&inner)?;
        service.persist_automations_locked(&inner)?;
        (run, make_dispatch(bot_cloned, synthetic_auto, run_id, SessionExecutionPolicy::ReadOnly, prompt))
    };
    service.emit_changed("look_around_started");
    Ok((run, dispatch))
}

pub(crate) fn spawn_execution(service: Arc<BotsService>, dispatch: PendingDispatch) {
    let (run_id, automation_id) = (dispatch.req.run_id.clone(), dispatch.req.automation.id.clone());
    if service.is_shutting_down() {
        finish_run(&service, &automation_id, &run_id, Err("bots plugin is disabled".into()), 1, None, now_ms());
        return;
    }
    let svc_bg = Arc::clone(&service);
    if let Err(e) = thread::Builder::new().name(format!("mt-bot-run-{run_id}")).spawn(move || execute_and_record(&svc_bg, dispatch)) {
        log("bots", "failed to spawn automation worker thread", Some(&e.to_string()));
        finish_run(&service, &automation_id, &run_id, Err(format!("failed to spawn worker thread: {e}")), 1, None, now_ms());
    }
}

struct ActiveRunSessionGuard<'a> { service: &'a BotsService, session_id: String }
impl<'a> ActiveRunSessionGuard<'a> {
    fn new(service: &'a BotsService, session_id: &str) -> Self {
        service.register_active_run_session(session_id);
        Self { service, session_id: session_id.to_string() }
    }
}
impl Drop for ActiveRunSessionGuard<'_> {
    fn drop(&mut self) { self.service.unregister_active_run_session(&self.session_id); }
}

pub(crate) fn execute_and_record(service: &Arc<BotsService>, dispatch: PendingDispatch) {
    execute_and_record_with_policy(service, dispatch, RetryPolicy::default());
}

pub(crate) fn execute_and_record_with_policy(service: &Arc<BotsService>, dispatch: PendingDispatch, policy: RetryPolicy) {
    let (automation_id, run_id, bot_id) = (
        dispatch.req.automation.id.clone(), dispatch.req.run_id.clone(), dispatch.req.bot.id.clone(),
    );
    let max_attempts = policy.max_attempts.max(1);
    let _policy_guard = GuardExecutionPolicy::try_from(dispatch.req.execution_policy).ok().and_then(|mode| {
        service.policy_registry.register_guard(dispatch.req.run_session_id.clone(), bot_id.clone(), mode, now_ms()).ok()
    });
    let progress_svc = Arc::clone(service);
    let progress_cb: ProgressCallback = Arc::new(move |ev| progress_svc.emit_automation_progress(ev));

    let (mut attempt, mut last_retried_reason) = (1u32, None);
    let final_result = loop {
        let mut req = dispatch.req.clone();
        req.attempt = attempt;
        req.max_attempts = max_attempts;
        req.progress = Some(Arc::clone(&progress_cb));
        let start_status = if attempt == 1 { format!("Starting {}…", req.automation.title) }
            else { format!("Retrying {} (attempt {attempt}/{max_attempts})…", req.automation.title) };
        req.emit_progress(BotAutomationProgressPhase::Starting, Some(start_status), None, None);

        let _run_session_guard = ActiveRunSessionGuard::new(service, &req.run_session_id);
        if service.is_shutting_down() { break Err("bots plugin is disabled".into()); }
        match service.runner.execute(req) {
            Ok(exec) => break Ok(exec),
            Err(err) => {
                let decision = classify_error(&err);
                if decision.retryable {
                    if let Some(delay) = policy.delay_for_retry(attempt) {
                        let still_exists = {
                            let inner = service.inner.lock_or_recover();
                            if automation_id.starts_with(LOOK_AROUND_AUTOMATION_PREFIX) {
                                inner.bots.iter().any(|b| b.id == bot_id)
                            } else {
                                inner.automations.iter().any(|a| a.id == automation_id)
                            }
                        };
                        if !still_exists || service.is_shutting_down() { break Err(err); }
                        last_retried_reason = Some(decision.reason.to_string());
                        let next_attempt = attempt + 1;
                        progress_cb(BotAutomationProgressEvent {
                            run_id: run_id.clone(), automation_id: automation_id.clone(), bot_id: bot_id.clone(),
                            phase: BotAutomationProgressPhase::Retrying, attempt: next_attempt, max_attempts,
                            status_line: Some(format!("Transient {} — retrying in {}s (attempt {next_attempt}/{max_attempts})", decision.reason.replace('_', " "), delay.as_secs().max(1))),
                            text_preview: Some(truncate_summary(&err)),
                            next_retry_at: Some(now_ms().saturating_add(delay.as_millis() as u64)),
                            ts: now_ms(),
                        });
                        if !sleep_interruptible(delay, &service.shutdown_flag, &service.shutdown_wake) {
                            break Err(format!("{err} (retry interrupted by shutdown)"));
                        }
                        attempt = next_attempt;
                        continue;
                    }
                }
                break Err(err);
            }
        }
    };

    let (terminal_phase, terminal_line) = match &final_result {
        Ok(exec) if is_quiet_reply(&exec.reply_text) => (BotAutomationProgressPhase::Finished, Some("Completed quietly (NO_REPLY)".into())),
        Ok(_) => (BotAutomationProgressPhase::Finished, Some("Completed".into())),
        Err(err) => (BotAutomationProgressPhase::Failed, Some(truncate_summary(err))),
    };
    progress_cb(BotAutomationProgressEvent {
        run_id: run_id.clone(), automation_id: automation_id.clone(), bot_id,
        phase: terminal_phase, attempt, max_attempts, status_line: terminal_line,
        text_preview: None, next_retry_at: None, ts: now_ms(),
    });
    finish_run(service, &automation_id, &run_id, final_result, attempt, last_retried_reason, now_ms());
}

fn finish_run(
    service: &BotsService,
    automation_id: &str,
    run_id: &str,
    result: Result<AutomationExecResult, String>,
    attempts: u32,
    retried_reason: Option<String>,
    finished_at: u64,
) {
    finalize_tidy_snapshot(service, run_id, result.is_ok(), finished_at);
    {
        let mut inner = service.inner.lock_or_recover();
        inner.in_flight.remove(automation_id);
        let (status, summary, error, session_id, activity, exec_has_transcript) = match result {
            Ok(exec) => {
                let (st, sum) = if is_quiet_reply(&exec.reply_text) {
                    (BotAutomationRunStatus::Quiet, None)
                } else {
                    (BotAutomationRunStatus::Completed, Some(truncate_summary(&exec.reply_text)))
                };
                (st, sum, None, exec.session_id, exec.activity, exec.has_transcript)
            }
            Err(err) => (BotAutomationRunStatus::Failed, None, Some(err), None, Vec::new(), false),
        };
        let auto_summary = summary.clone().or_else(|| error.clone());
        let bot_home = inner.runs.iter().find(|r| r.id == run_id)
            .and_then(|r| inner.bots.iter().find(|b| b.id == r.bot_id))
            .map(|b| Path::new(&b.home_path).to_path_buf());
        let has_transcript = exec_has_transcript || bot_home.as_deref().is_some_and(|h| transcript::has_transcript(h, run_id));

        if let Some(run) = inner.runs.iter_mut().find(|r| r.id == run_id) {
            run.status = status;
            run.finished_at = Some(finished_at);
            run.duration_ms = finished_at.saturating_sub(run.started_at);
            run.summary = summary;
            run.error = error;
            run.session_id = session_id;
            run.attempts = attempts.max(1);
            run.retried_reason = retried_reason;
            run.activity = activity;
            run.has_transcript = has_transcript;
        }
        let mut registry_dirty = false;
        if let Some(target_bot_id) = automation_id.strip_prefix(LOOK_AROUND_AUTOMATION_PREFIX) {
            if let Some(bot) = inner.bots.iter_mut().find(|b| b.id == target_bot_id) {
                bot.look_around.last_seen_at = Some(finished_at);
                bot.updated_at = finished_at;
                registry_dirty = true;
            }
        } else if let Some(auto) = inner.automations.iter_mut().find(|a| a.id == automation_id) {
            auto.last_run_at = Some(finished_at);
            auto.last_status = Some(status);
            auto.last_summary = auto_summary;
            auto.updated_at = finished_at;
        }
        if registry_dirty {
            if let Err(e) = service.persist_registry_locked(&inner) {
                log("bots", "failed to persist registry after look_around completion", Some(&e));
            }
        }
        if let Err(e) = service.persist_automations_locked(&inner) {
            log("bots", "failed to persist automations after run completion", Some(&e));
        }
    }
    service.emit_changed("automation_run_finished");
}

fn finalize_tidy_snapshot(service: &BotsService, run_id: &str, succeeded: bool, finished_at: u64) {
    let pending = {
        let mut inner = service.inner.lock_or_recover();
        let before = inner.pending_tidy_before.remove(run_id);
        let info = inner.runs.iter().find(|r| r.id == run_id)
            .filter(|r| r.kind.as_deref() == Some("tidy_up"))
            .and_then(|r| inner.bots.iter().find(|b| b.id == r.bot_id)
                .map(|b| (b.id.clone(), PathBuf::from(&b.home_path))));
        match (before, info) {
            (Some(before), Some((bot_id, home))) => Some((bot_id, home, before)),
            _ => None,
        }
    };
    let Some((bot_id, home, before)) = pending else { return; };
    if !succeeded { return; }
    let after = match memory_history::read_memory_file(&home) {
        Ok(content) => content,
        Err(err) => {
            log("bots", "failed to read MEMORY.md after tidy-up", Some(&err));
            return;
        }
    };
    let fingerprint = memory_history::memory_fingerprint(&home);
    if let Err(err) = memory_history::record_tidy_result(
        service.store.bots_dir(), &bot_id, &before, &after, &fingerprint, finished_at,
    ) {
        log("bots", "failed to record memory tidy-up snapshot", Some(&err));
    }
}

fn make_skipped_run(automation: &BotAutomation, trigger: BotAutomationTrigger, now: u64, reason: &str) -> BotAutomationRun {
    let mut run = make_running_run(&mt_host::mint_id("run"), &automation.id, &automation.bot_id, trigger, now, run_kind_for_automation(automation));
    run.status = BotAutomationRunStatus::Skipped;
    run.finished_at = Some(now);
    run.summary = Some(reason.to_string());
    run
}

#[allow(dead_code)]
pub(crate) fn push_run_capped(runs: &mut Vec<BotAutomationRun>, run: BotAutomationRun) {
    let _ = push_run_capped_returning_evicted(runs, run);
}

fn push_run_capped_returning_evicted(runs: &mut Vec<BotAutomationRun>, run: BotAutomationRun) -> Option<BotAutomationRun> {
    runs.insert(0, run);
    (runs.len() > MAX_RUNS_HISTORY).then(|| runs.pop()).flatten()
}

fn prune_evicted_transcripts(bots: &[BotRecord], runs: &[BotAutomationRun], evicted_bots: &HashSet<String>) {
    for bot_id in evicted_bots {
        let Some(bot) = bots.iter().find(|b| b.id == *bot_id) else { continue };
        let valid: HashSet<String> = runs.iter().filter(|r| r.bot_id == *bot_id).map(|r| r.id.clone()).collect();
        let _ = transcript::prune_orphan_transcripts(Path::new(&bot.home_path), &valid);
    }
}

fn truncate_summary(text: &str) -> String {
    let trimmed = text.trim();
    let mut out: String = trimmed.chars().take(500).collect();
    if trimmed.chars().count() > 500 { out.push('…'); }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;

    use crate::types::{BotAgent, BotAutomationCreateInput, BotCreateInput};

    struct FakeRunner {
        reply: String,
        calls: Arc<AtomicUsize>,
        seen_triggers: Arc<Mutex<Vec<String>>>,
    }

    impl FakeRunner {
        fn new(reply: &str) -> (Arc<Self>, Arc<AtomicUsize>, Arc<Mutex<Vec<String>>>) {
            let calls = Arc::new(AtomicUsize::new(0));
            let seen = Arc::new(Mutex::new(Vec::new()));
            let runner = Arc::new(Self {
                reply: reply.to_string(),
                calls: Arc::clone(&calls),
                seen_triggers: Arc::clone(&seen),
            });
            (runner, calls, seen)
        }
    }

    impl AutomationRunner for FakeRunner {
        fn execute(&self, req: AutomationExecRequest) -> Result<AutomationExecResult, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.seen_triggers
                .lock_or_recover()
                .push(req.automation.id.clone());
            Ok(AutomationExecResult {
                reply_text: self.reply.clone(),
                session_id: Some("sess_fake".to_string()),
                activity: Vec::new(),
                has_transcript: false,
            })
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-sched-{label}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_service(dir: &Path, runner: Arc<dyn AutomationRunner>) -> Arc<BotsService> {
        BotsService::new_for_test(dir.to_path_buf(), runner)
    }

    fn create_test_bot(svc: &BotsService, name: &str) -> BotRecord {
        svc.create_bot(BotCreateInput {
            name: name.to_string(),
            role: Some("Test Bot".to_string()),
            avatar: Some("TB".to_string()),
            agent: Some(BotAgent::Pi),
            create_suggested_automations: Some(false),
            ..Default::default()
        })
        .unwrap()
    }

    #[test]
    fn quiet_reply_detection() {
        assert!(is_quiet_reply("NO_REPLY"));
        assert!(is_quiet_reply("  no_reply  \n"));
        assert!(is_quiet_reply("`NO_REPLY`"));
        assert!(is_quiet_reply("\"NO_REPLY\"."));
        assert!(is_quiet_reply("**NO_REPLY**!"));
        assert!(is_quiet_reply("```\nNO_REPLY\n```"));

        assert!(!is_quiet_reply(""));
        assert!(!is_quiet_reply("   "));
        assert!(!is_quiet_reply("NO_REPLY: nothing found"));
        assert!(!is_quiet_reply("Found 2 issues in auth.rs"));
    }

    #[test]
    fn catchup_within_15m_runs_once_and_older_than_15m_skips_to_future() {
        let dir = temp_dir("catchup");
        let (runner, calls, seen) = FakeRunner::new("NO_REPLY");
        let svc = make_service(&dir, runner);
        let bot = create_test_bot(&svc, "Catchup Bot");

        let auto_recent = svc
            .create_automation(BotAutomationCreateInput {
                bot_id: bot.id.clone(),
                title: "Recent miss".to_string(),
                prompt: "Check recent".to_string(),
                kind: None,
                schedule_kind: BotScheduleKind::Interval,
                schedule_expr: "30m".to_string(),
                enabled: Some(true),
            })
            .unwrap();
        let auto_stale = svc
            .create_automation(BotAutomationCreateInput {
                bot_id: bot.id.clone(),
                title: "Stale miss".to_string(),
                prompt: "Check stale".to_string(),
                kind: None,
                schedule_kind: BotScheduleKind::Interval,
                schedule_expr: "30m".to_string(),
                enabled: Some(true),
            })
            .unwrap();

        let now = 2_000_000_000_000u64;
        {
            let mut inner = svc.inner.lock_or_recover();
            for a in &mut inner.automations {
                if a.id == auto_recent.id {
                    // Missed by 5 minutes (inside 15m grace window)
                    a.next_run_at = Some(now - 5 * 60 * 1000);
                } else if a.id == auto_stale.id {
                    // Missed by 20 minutes (outside 15m grace window)
                    a.next_run_at = Some(now - 20 * 60 * 1000);
                }
            }
        }

        let dispatches = prepare_startup_catchup(&svc, now);
        assert_eq!(dispatches.len(), 1);
        assert_eq!(dispatches[0].req.automation.id, auto_recent.id);

        for d in dispatches {
            execute_and_record(&svc, d);
        }

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(*seen.lock_or_recover(), vec![auto_recent.id.clone()]);

        let snap = svc.snapshot();
        // Both automations advanced strictly past `now`.
        for a in &snap.automations {
            assert!(a.next_run_at.unwrap() > now);
        }
        // Recent run was recorded as Catchup + Quiet (since runner replied NO_REPLY).
        assert_eq!(snap.runs.len(), 1);
        assert_eq!(snap.runs[0].trigger, BotAutomationTrigger::Catchup);
        assert_eq!(snap.runs[0].status, BotAutomationRunStatus::Quiet);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paused_bot_is_skipped_on_tick_and_catchup() {
        let dir = temp_dir("paused");
        let (runner, calls, _) = FakeRunner::new("All good");
        let svc = make_service(&dir, runner);
        let bot = create_test_bot(&svc, "Paused Bot");

        svc.update_bot(crate::types::BotUpdateInput {
            id: bot.id.clone(),
            status: Some(BotStatus::Paused),
            ..Default::default()
        })
        .unwrap();

        let auto = svc
            .create_automation(BotAutomationCreateInput {
                bot_id: bot.id.clone(),
                title: "Hourly check".to_string(),
                prompt: "Check".to_string(),
                kind: None,
                schedule_kind: BotScheduleKind::Interval,
                schedule_expr: "60m".to_string(),
                enabled: Some(true),
            })
            .unwrap();

        let now = 2_000_000_000_000u64;
        {
            let mut inner = svc.inner.lock_or_recover();
            inner.automations[0].next_run_at = Some(now - 60_000);
        }

        let dispatches = prepare_due_tick(&svc, now);
        assert!(dispatches.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let snap = svc.snapshot();
        assert_eq!(snap.runs.len(), 1);
        assert_eq!(snap.runs[0].automation_id, auto.id);
        assert_eq!(snap.runs[0].status, BotAutomationRunStatus::Skipped);
        assert!(snap.automations[0].next_run_at.unwrap() > now);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_history_truncates_at_100_newest() {
        let dir = temp_dir("truncate");
        let (runner, calls, _) = FakeRunner::new("Completed work item");
        let svc = make_service(&dir, runner);
        let bot = create_test_bot(&svc, "Busy Bot");

        let auto = svc
            .create_automation(BotAutomationCreateInput {
                bot_id: bot.id.clone(),
                title: "Frequent check".to_string(),
                prompt: "Run".to_string(),
                kind: None,
                schedule_kind: BotScheduleKind::Interval,
                schedule_expr: "5m".to_string(),
                enabled: Some(true),
            })
            .unwrap();

        let base = 2_000_000_000_000u64;
        for i in 0..115u64 {
            let (run, dispatch) = prepare_manual_run(&svc, &auto.id, base + i * 1000).unwrap();
            assert_eq!(run.status, BotAutomationRunStatus::Running);
            execute_and_record(&svc, dispatch);
        }

        assert_eq!(calls.load(Ordering::SeqCst), 115);
        let snap = svc.snapshot();
        assert_eq!(snap.runs.len(), MAX_RUNS_HISTORY);
        // Newest run is first, oldest retained is run index 15.
        assert_eq!(snap.runs[0].started_at, base + 114 * 1000);
        assert_eq!(snap.runs[MAX_RUNS_HISTORY - 1].started_at, base + 15 * 1000);
        assert_eq!(snap.runs[0].status, BotAutomationRunStatus::Completed);

        let _ = std::fs::remove_dir_all(&dir);
    }

    struct FlakyRunner {
        fail_times: usize,
        error_msg: String,
        calls: Arc<AtomicUsize>,
    }

    impl AutomationRunner for FlakyRunner {
        fn execute(&self, _req: AutomationExecRequest) -> Result<AutomationExecResult, String> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n < self.fail_times {
                Err(self.error_msg.clone())
            } else {
                Ok(AutomationExecResult {
                    reply_text: "Recovered after retry".to_string(),
                    session_id: Some("sess_ok".to_string()),
                    activity: Vec::new(),
                    has_transcript: false,
                })
            }
        }
    }

    #[test]
    fn transient_error_retries_and_records_attempts() {
        let dir = temp_dir("retry-ok");
        let calls = Arc::new(AtomicUsize::new(0));
        let runner = Arc::new(FlakyRunner {
            fail_times: 2,
            error_msg: "HTTP 429 rate limit exceeded".to_string(),
            calls: Arc::clone(&calls),
        });
        let svc = make_service(&dir, runner);
        let bot = create_test_bot(&svc, "Retry Bot");
        let auto = svc
            .create_automation(BotAutomationCreateInput {
                bot_id: bot.id.clone(),
                title: "Flaky check".to_string(),
                prompt: "Check".to_string(),
                kind: None,
                schedule_kind: BotScheduleKind::Interval,
                schedule_expr: "1h".to_string(),
                enabled: Some(true),
            })
            .unwrap();

        let (_, dispatch) = prepare_manual_run(&svc, &auto.id, 2_000_000_000_000).unwrap();
        let fast_policy = RetryPolicy {
            max_attempts: 3,
            backoff_secs: &[0, 0],
        };
        execute_and_record_with_policy(&svc, dispatch, fast_policy);

        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let snap = svc.snapshot();
        assert_eq!(snap.runs[0].status, BotAutomationRunStatus::Completed);
        assert_eq!(snap.runs[0].attempts, 3);
        assert_eq!(snap.runs[0].retried_reason.as_deref(), Some("rate_limit"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn permanent_error_does_not_retry() {
        let dir = temp_dir("retry-perm");
        let calls = Arc::new(AtomicUsize::new(0));
        let runner = Arc::new(FlakyRunner {
            fail_times: 5,
            error_msg: "HTTP 401 unauthorized: invalid API key".to_string(),
            calls: Arc::clone(&calls),
        });
        let svc = make_service(&dir, runner);
        let bot = create_test_bot(&svc, "Auth Bot");
        let auto = svc
            .create_automation(BotAutomationCreateInput {
                bot_id: bot.id.clone(),
                title: "Auth check".to_string(),
                prompt: "Check".to_string(),
                kind: None,
                schedule_kind: BotScheduleKind::Interval,
                schedule_expr: "1h".to_string(),
                enabled: Some(true),
            })
            .unwrap();

        let (_, dispatch) = prepare_manual_run(&svc, &auto.id, 2_000_000_000_000).unwrap();
        let fast_policy = RetryPolicy {
            max_attempts: 3,
            backoff_secs: &[0, 0],
        };
        execute_and_record_with_policy(&svc, dispatch, fast_policy);

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let snap = svc.snapshot();
        assert_eq!(snap.runs[0].status, BotAutomationRunStatus::Failed);
        assert_eq!(snap.runs[0].attempts, 1);
        assert_eq!(snap.runs[0].retried_reason, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn due_tick_runs_waiting_check_back_scan() {
        let dir = temp_dir("waiting-check-back-tick");
        let (runner, calls, _) = FakeRunner::new("NO_REPLY");
        let svc = make_service(&dir, runner);
        let bot = create_test_bot(&svc, "Waiting Tick Bot");
        let base = 1_800_000_000_000u64;
        let item = svc
            .create_item(crate::types::BotItemCreateInput {
                bot_id: bot.id.clone(),
                session_id: None,
                title: "Long manual wait".to_string(),
                status: Some(crate::types::BotItemStatus::Working),
                ..Default::default()
            })
            .unwrap();
        svc.update_item(crate::types::BotItemUpdateInput {
            id: item.id.clone(),
            status: Some(crate::types::BotItemStatus::Waiting),
            ..Default::default()
        })
        .unwrap();
        {
            let mut inner = svc.inner.lock_or_recover();
            let stored = inner.items.iter_mut().find(|i| i.id == item.id).unwrap();
            stored.updated_at = base;
        }
        assert_eq!(svc.get_item(&item.id).unwrap().waiting_check_back_at, None);

        let due = base + crate::WAITING_CHECK_BACK_AFTER_MS;
        let dispatches = prepare_due_tick(&svc, due);
        assert!(dispatches.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(svc.get_item(&item.id).unwrap().waiting_check_back_at, Some(due));
        let snap = svc.snapshot();
        assert!(snap
            .queued_deliveries
            .iter()
            .any(|d| d.item_id.as_deref() == Some(item.id.as_str())));

        let _ = std::fs::remove_dir_all(&dir);
    }
    fn create_tidy_automation(svc: &BotsService, bot_id: &str) -> BotAutomation {
        svc.create_automation(BotAutomationCreateInput {
            bot_id: bot_id.to_string(),
            title: "Nightly Memory Tidy-up".to_string(),
            prompt: "Tidy memory".to_string(),
            kind: Some(BotAutomationKind::TidyUp),
            schedule_kind: BotScheduleKind::Interval,
            schedule_expr: "1h".to_string(),
            enabled: Some(true),
        })
        .unwrap()
    }

    fn set_automation_due(svc: &BotsService, automation_id: &str, due_at: u64) {
        let mut inner = svc.inner.lock_or_recover();
        let auto = inner.automations.iter_mut().find(|a| a.id == automation_id).unwrap();
        auto.next_run_at = Some(due_at);
    }

    struct MemoryEditRunner {
        next_content: String,
        calls: Arc<AtomicUsize>,
    }

    impl AutomationRunner for MemoryEditRunner {
        fn execute(&self, req: AutomationExecRequest) -> Result<AutomationExecResult, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            std::fs::write(Path::new(&req.bot.home_path).join("MEMORY.md"), &self.next_content)
                .map_err(|e| e.to_string())?;
            Ok(AutomationExecResult {
                reply_text: "Tidied memory".to_string(),
                session_id: Some("sess_memory".to_string()),
                activity: Vec::new(),
                has_transcript: false,
            })
        }
    }

    #[test]
    fn scheduled_tidy_up_skips_unchanged_memory_but_manual_run_always_runs() {
        let dir = temp_dir("tidy-skip");
        let (runner, calls, _) = FakeRunner::new("Tidied");
        let svc = make_service(&dir, runner);
        let bot = create_test_bot(&svc, "Tidy Skip Bot");
        std::fs::write(Path::new(&bot.home_path).join("MEMORY.md"), "# Memory\n\nfact one\n").unwrap();
        let auto = create_tidy_automation(&svc, &bot.id);
        let now = 2_000_000_000_000u64;
        set_automation_due(&svc, &auto.id, now - 1);
        let dispatches = prepare_due_tick(&svc, now);
        assert_eq!(dispatches.len(), 1);
        for dispatch in dispatches {
            execute_and_record(&svc, dispatch);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let next_now = now + 60_000;
        set_automation_due(&svc, &auto.id, next_now - 1);
        assert!(prepare_due_tick(&svc, next_now).is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let snap = svc.snapshot();
        assert_eq!(snap.runs[0].status, BotAutomationRunStatus::Skipped);
        assert!(snap.runs[0].summary.as_deref().unwrap_or("").contains("no memory changes"));

        let (_, manual) = prepare_manual_run(&svc, &auto.id, next_now + 1_000).unwrap();
        execute_and_record(&svc, manual);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scheduled_tidy_up_skips_when_memory_is_empty_but_manual_runs() {
        let dir = temp_dir("tidy-empty");
        let (runner, calls, _) = FakeRunner::new("Tidied");
        let svc = make_service(&dir, runner);
        let bot = create_test_bot(&svc, "Tidy Empty Bot");
        std::fs::write(Path::new(&bot.home_path).join("MEMORY.md"), "").unwrap();
        let auto = create_tidy_automation(&svc, &bot.id);
        let now = 2_000_000_000_000u64;
        set_automation_due(&svc, &auto.id, now - 1);
        assert!(prepare_due_tick(&svc, now).is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let snap = svc.snapshot();
        assert_eq!(snap.runs[0].status, BotAutomationRunStatus::Skipped);
        assert!(snap.runs[0].summary.as_deref().unwrap_or("").contains("no memory"));

        let (_, manual) = prepare_manual_run(&svc, &auto.id, now + 1_000).unwrap();
        execute_and_record(&svc, manual);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tidy_up_records_before_after_snapshot_and_undo_restores_memory() {
        let dir = temp_dir("tidy-snapshot");
        let calls = Arc::new(AtomicUsize::new(0));
        let initial = "line one\nshared\n";
        let updated = "line one\nshared\nnew line\n";
        let runner = Arc::new(MemoryEditRunner {
            next_content: updated.to_string(),
            calls: Arc::clone(&calls),
        });
        let svc = make_service(&dir, runner);
        let bot = create_test_bot(&svc, "Tidy Snapshot Bot");
        let memory_path = Path::new(&bot.home_path).join("MEMORY.md");
        std::fs::write(&memory_path, initial).unwrap();
        let auto = create_tidy_automation(&svc, &bot.id);
        let now = 2_000_000_000_000u64;
        set_automation_due(&svc, &auto.id, now - 1);
        for dispatch in prepare_due_tick(&svc, now) {
            execute_and_record(&svc, dispatch);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let history = svc.list_memory_history(&bot.id).unwrap();
        assert_eq!(history.len(), 1);
        let snapshot = &history[0];
        assert_eq!(snapshot.before_content, initial);
        assert_eq!(snapshot.after_content, updated);
        assert_eq!(snapshot.added_lines, 1);
        assert_eq!(snapshot.removed_lines, 0);
        assert_eq!(snapshot.summary, "+1 / -0 lines");
        assert!(!snapshot.undone);
        let sidecar = memory_history::history_path(&svc.data_dir().join("bots"), &bot.id).unwrap();
        assert!(sidecar.exists());
        assert!(!sidecar.starts_with(Path::new(&bot.home_path)));

        let undone = svc.undo_memory_snapshot(&bot.id, &snapshot.id).unwrap();
        assert!(!undone.already_undone);
        assert_eq!(std::fs::read_to_string(&memory_path).unwrap(), initial);
        assert_eq!(undone.profile.memory, initial);
        assert!(undone.memory_history[0].undone);

        let again = svc.undo_memory_snapshot(&bot.id, &snapshot.id).unwrap();
        assert!(again.already_undone);
        assert!(again.message.to_lowercase().contains("already"));
        assert_eq!(std::fs::read_to_string(&memory_path).unwrap(), initial);
        let after = svc.list_memory_history(&bot.id).unwrap();
        assert_eq!(after.len(), 1);
        assert!(after[0].undone);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn automation_prompt_has_no_duplicated_bot_preamble() {
        let dir = temp_dir("no-duplicate-preamble");
        let (runner, _, _) = FakeRunner::new("NO_REPLY");
        let svc = make_service(&dir, runner);
        let bot = create_test_bot(&svc, "No Dup Bot");
        std::fs::write(Path::new(&bot.home_path).join("SOUL.md"), "SOUL-MARKER").unwrap();
        std::fs::write(Path::new(&bot.home_path).join("MEMORY.md"), "MEMORY-MARKER").unwrap();

        let auto = svc
            .create_automation(BotAutomationCreateInput {
                bot_id: bot.id.clone(),
                title: "Check".to_string(),
                prompt: "Inspect".to_string(),
                kind: None,
                schedule_kind: BotScheduleKind::Interval,
                schedule_expr: "1h".to_string(),
                enabled: Some(true),
            })
            .unwrap();
        let (_, dispatch) = prepare_manual_run(&svc, &auto.id, 2_000_000_000_000).unwrap();
        let user_prompt = &dispatch.req.prompt;
        assert!(!user_prompt.contains("## MultiTerminals Bot Identity"));
        assert!(!user_prompt.contains("## SOUL.md"));
        assert!(!user_prompt.contains("## MEMORY.md"));
        assert!(!user_prompt.contains("Bot CLI:"));
        assert!(user_prompt.contains("## Automation Run"));
        assert!(user_prompt.contains("### Task\nInspect"));
        assert!(user_prompt.contains("## Headless Automation Rules (Quiet Protocol)"));

        let system = svc.preamble_for_bot(&bot.id, false).unwrap();
        let combined = format!("{system}\n\n{user_prompt}");
        assert_eq!(combined.matches("## MultiTerminals Bot Identity").count(), 1);
        assert_eq!(combined.matches("SOUL-MARKER").count(), 1);
        assert_eq!(combined.matches("MEMORY-MARKER").count(), 1);
        assert_eq!(combined.matches("Bot CLI:").count(), 1);

        let tidy = create_tidy_automation(&svc, &bot.id);
        let (_, tidy_dispatch) = prepare_manual_run(&svc, &tidy.id, 2_000_000_000_000).unwrap();
        assert!(tidy_dispatch.req.prompt.contains("## Memory Tidy-up Rules"));
        assert!(tidy_dispatch.req.prompt.contains("## Headless Automation Rules (Quiet Protocol)"));
        assert!(!tidy_dispatch.req.prompt.contains("## MultiTerminals Bot Identity"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
