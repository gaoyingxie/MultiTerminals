//! Pure data models for the GPUI orchestration surfaces.
//!
//! These mirror the renderer helpers in the old 0.9.9 shell (`orch.ts` and
//! `orch-summary.ts`) without touching GPUI, so every parent/child match,
//! status label, summary metric, DAG group and action shape is unit-testable
//! headlessly.

use std::collections::{HashMap, HashSet};

use mt_core::events::{
    CircuitBreakerPayload, HostEvent, OrchWorkerChange, ParentNoticePayload, TasksChangedPayload,
};
use mt_core::orchestration::{
    CircuitBreakerSnapshot, OrchRun, OrchTask, ParentNoticeSnapshot, RunStatus, TaskStatus,
    WakeItem, WakeKind, WorkerRecord, WorkerStatus, WorkerUsage, WorkerWorktree,
    WorktreeDiffSnapshot,
};
use mt_core::types::Session;

/// Lightweight session identity used by the orchestration selectors.
///
/// Mirrors the old `Pick<Session, 'id' | 'conversationId'>`: a worker or run can
/// be keyed by either the sidebar row id or its conversation id.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OrchestrationSession {
    pub id: String,
    pub conversation_id: Option<String>,
}

impl OrchestrationSession {
    pub fn new(id: impl Into<String>, conversation_id: Option<&str>) -> Self {
        Self {
            id: id.into(),
            conversation_id: conversation_id.map(ToOwned::to_owned),
        }
    }

    pub fn from_session(session: &Session) -> Self {
        Self {
            id: session.id.clone(),
            conversation_id: session.conversation_id.clone(),
        }
    }

    pub fn matches_parent(&self, parent_session_id: &str) -> bool {
        self.id == parent_session_id
            || self
                .conversation_id
                .as_deref()
                .is_some_and(|conversation| conversation == parent_session_id)
    }
}

/// Read-only session identity for `find_parent_session`.
pub trait SessionIdentity {
    fn session_id(&self) -> &str;
    fn conversation_id(&self) -> Option<&str>;
}

impl SessionIdentity for Session {
    fn session_id(&self) -> &str {
        &self.id
    }

    fn conversation_id(&self) -> Option<&str> {
        self.conversation_id.as_deref()
    }
}

impl SessionIdentity for OrchestrationSession {
    fn session_id(&self) -> &str {
        &self.id
    }

    fn conversation_id(&self) -> Option<&str> {
        self.conversation_id.as_deref()
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// True while a worker still holds an active concurrency slot.
pub fn is_worker_active(status: WorkerStatus) -> bool {
    status.is_active()
}

pub fn worker_status_key(status: WorkerStatus) -> &'static str {
    match status {
        WorkerStatus::Running => "running",
        WorkerStatus::WaitingAnswer => "waiting_answer",
        WorkerStatus::Completed => "completed",
        WorkerStatus::Failed => "failed",
        WorkerStatus::Cancelled => "cancelled",
        WorkerStatus::Interrupted => "interrupted",
    }
}

pub fn run_status_key(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Active => "active",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
    }
}

pub fn task_status_key(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Pending => "pending",
        TaskStatus::Ready => "ready",
        TaskStatus::WaitingGate => "waiting_gate",
        TaskStatus::Running => "running",
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Blocked => "blocked",
        TaskStatus::Cancelled => "cancelled",
    }
}

pub fn wake_kind_key(kind: WakeKind) -> &'static str {
    match kind {
        WakeKind::Ask => "ask",
        WakeKind::Done => "done",
        WakeKind::ImplicitDone => "implicit_done",
        WakeKind::Failed => "failed",
        WakeKind::Stalled => "stalled",
        WakeKind::GateApproved => "gate_approved",
        WakeKind::GateRejected => "gate_rejected",
    }
}

/// True when a worker belongs to a Bot thread and must not render under Projects.
pub fn is_bot_owned_worker(worker: &WorkerRecord) -> bool { worker.bot_item_id.is_some() || worker.parent_session_id.starts_with("bsess_") || mt_core::host_spi::resolve_owner_for_session(&worker.parent_session_id).is_some() }

/// Match a worker to its owning sidebar session (row id or conversation id).
pub fn worker_belongs_to_session(worker: &WorkerRecord, session: &OrchestrationSession) -> bool {
    !is_bot_owned_worker(worker) && session.matches_parent(&worker.parent_session_id)
}

/// Return workers owned by `session`, ordered by creation time then id.
pub fn workers_for_session(
    workers: &[WorkerRecord],
    session: &OrchestrationSession,
) -> Vec<WorkerRecord> {
    let mut list: Vec<WorkerRecord> = workers
        .iter()
        .filter(|worker| worker_belongs_to_session(worker, session))
        .cloned()
        .collect();
    list.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    list
}

/// Find the sidebar session corresponding to a backend `parentSessionId`.
pub fn find_parent_session<'a, T: SessionIdentity>(
    sessions: &'a [T],
    parent_session_id: &str,
) -> Option<&'a T> {
    for session in sessions {
        if session.session_id() == parent_session_id {
            return Some(session);
        }
        if session.conversation_id() == Some(parent_session_id) {
            return Some(session);
        }
    }
    None
}

/// Distinct backend parent ids with active workers under `session`.
pub fn active_parent_ids_for_session(
    workers: &[WorkerRecord],
    session: &OrchestrationSession,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for worker in workers {
        if is_worker_active(worker.status) && worker_belongs_to_session(worker, session)
            && seen.insert(worker.parent_session_id.clone()) {
                ids.push(worker.parent_session_id.clone());
            }
    }
    ids
}

/// Look up pending manual notices for `session`.
pub fn notice_for_session<'a>(
    notices: &'a [ParentNoticeSnapshot],
    session: &OrchestrationSession,
) -> Option<&'a ParentNoticeSnapshot> {
    if let Some(conversation) = session.conversation_id.as_deref() {
        if let Some(notice) = notices
            .iter()
            .find(|notice| notice.parent_session_id == conversation && !notice.items.is_empty())
        {
            return Some(notice);
        }
    }
    notices
        .iter()
        .find(|notice| notice.parent_session_id == session.id && !notice.items.is_empty())
}

/// Format a worker's model specification (`provider/model` + effort).
pub fn worker_model_label(worker: &WorkerRecord) -> Option<String> {
    let mut base: Option<String> = None;
    if let Some(model) = worker.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        let provider = worker
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty());
        base = Some(match provider {
            Some(provider) => format!("{provider}/{model}"),
            None => model.to_string(),
        });
    }
    let effort = worker
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty());
    match (base, effort) {
        (Some(base), Some(effort)) => Some(format!("{base} · {effort}")),
        (Some(base), None) => Some(base),
        (None, Some(effort)) => Some(effort.to_string()),
        (None, None) => None,
    }
}

/// Concise status string for tooltips and the worker viewer header.
pub fn worker_status_label(worker: &WorkerRecord) -> String {
    if worker.waiting_approval && is_worker_active(worker.status) {
        return match worker.approval_tool.as_deref().filter(|tool| !tool.is_empty()) {
            Some(tool) => format!("Needs approval ({tool})"),
            None => "Needs approval".to_string(),
        };
    }
    if worker.stalled && worker.status == WorkerStatus::Running {
        return "Stalled (no recent output)".to_string();
    }
    match worker.status {
        WorkerStatus::Running => "Running".to_string(),
        WorkerStatus::WaitingAnswer => "Waiting for coordinator".to_string(),
        WorkerStatus::Completed => "Completed".to_string(),
        WorkerStatus::Failed => "Failed".to_string(),
        WorkerStatus::Cancelled => "Cancelled".to_string(),
        WorkerStatus::Interrupted => "Interrupted (app restarted)".to_string(),
    }
}

/// Dot CSS state: active approval wins over the underlying status.
pub fn worker_dot_state(worker: &WorkerRecord) -> &'static str {
    if worker.waiting_approval && is_worker_active(worker.status) {
        "approval"
    } else {
        worker_status_key(worker.status)
    }
}

/// Headline for the Terminal-backed parent notice banner.
pub fn format_notice_headline(notice: &ParentNoticeSnapshot) -> String {
    if notice.items.len() == 1 {
        let item = &notice.items[0];
        let state = match wake_kind_key(item.kind) {
            "ask" => "needs your input",
            "stalled" => "appears stalled",
            "failed" => "failed",
            _ => "finished",
        };
        return format!("Worker \"{}\" {state}", item.worker_title);
    }
    format!("{} worker updates ready", notice.items.len())
}

/// Map orchestration permission tier (`default` | `full` | canonical modes) to Claude/Codex mode.
pub fn worker_claude_permission(permission: &str) -> &'static str {
    mt_core::chat_process::normalize_permission(permission)
}

/// Host-owned launch details for attaching a chat viewer to a background worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerChatTarget {
    /// Old ephemeral session id (`worker.tabId`).
    pub thread_id: String,
    pub worker_id: String,
    pub parent_session_id: String,
    pub agent: String,
    pub cwd: String,
    pub title: String,
    /// Old ephemeral `conversationId` (`worker.sessionId`).
    pub conversation_id: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Normalized permission for the chat launcher.
    pub permission: String,
}

impl WorkerChatTarget {
    pub fn from_worker(worker: &WorkerRecord) -> Self {
        let permission = if worker.agent == "claude" || worker.agent == "codex" {
            worker_claude_permission(&worker.permission).to_string()
        } else {
            worker.permission.clone()
        };
        Self {
            thread_id: worker.tab_id.clone(),
            worker_id: worker.id.clone(),
            parent_session_id: worker.parent_session_id.clone(),
            agent: worker.agent.clone(),
            cwd: worker.cwd.clone(),
            title: worker.title.clone(),
            conversation_id: worker.session_id.clone(),
            provider: worker.provider.clone(),
            model: worker.model.clone(),
            effort: worker.effort.clone(),
            permission,
        }
    }

    /// Old `workerClaudePermission` only applies to Claude/Codex.
    pub fn chat_permission(&self) -> Option<String> {
        if self.agent == "claude" || self.agent == "codex" {
            Some(self.permission.clone())
        } else {
            None
        }
    }

    /// Build a non-persisted `Session` shape for a chat view, like old
    /// `workerToEphemeralSession`.
    pub fn to_session(&self, project_id: &str) -> Session {
        Session {
            id: self.thread_id.clone(),
            project_id: project_id.to_string(),
            cwd: self.cwd.clone(),
            title: self.title.clone(),
            shell: None,
            command: Some(self.agent.clone()),
            conversation_id: Some(self.conversation_id.clone()),
            handoff_doc: None,
            surface: Some("chat".to_string()),
            chat_permission: self.chat_permission(),
            chat_model: None,
            chat_draft: None,
            chat_drafts: None,
            chat_draft_index: None,
            title_auto: None,
            unread: None,
            chat_provider: None,
            chat_effort: None,
            chat_thinking: None,
            chat_delivery_ledger: None,
            side: None,
            side_ordinal: None,
        }
    }
}

/// Build a launch target for opening a worker in the chat overlay.
pub fn worker_chat_target(worker: &WorkerRecord) -> WorkerChatTarget {
    WorkerChatTarget::from_worker(worker)
}

/// `840`, `1.4K`, `25K`, `1.25M` (exact port of old `formatTokenCount`).
pub fn format_token_count(tokens: u64) -> String {
    let n = tokens;
    if n == 0 {
        return "0".to_string();
    }
    if n < 1_000 {
        return n.to_string();
    }
    if n < 10_000 {
        return format!("{:.1}K", n as f64 / 1_000.0);
    }
    if n < 1_000_000 {
        return format!("{}K", (n + 500) / 1_000);
    }
    format!("{:.2}M", n as f64 / 1_000_000.0)
}

/// `0ms`, `450ms`, `1.5s`, `2m 15s`, `1h 2m` (exact port of `formatDurationMs`).
pub fn format_duration_ms(ms: u64) -> String {
    if ms == 0 {
        return "0ms".to_string();
    }
    let rounded_ms = ms;
    if rounded_ms < 1_000 {
        return format!("{rounded_ms}ms");
    }
    let total_sec = (ms + 500) / 1_000;
    if total_sec < 60 {
        let secs = ms as f64 / 1_000.0;
        return if secs < 9.95 {
            format!("{secs:.1}s")
        } else {
            format!("{total_sec}s")
        };
    }
    if total_sec < 3_600 {
        let mins = total_sec / 60;
        let secs = total_sec % 60;
        return if secs == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {secs}s")
        };
    }
    let total_min = (ms + 30_000) / 60_000;
    let hours = total_min / 60;
    let mins = total_min % 60;
    if mins == 0 {
        format!("{hours}h")
    } else {
        format!("{hours}h {mins}m")
    }
}

/// Compact USD formatting used by the summary metric card and detail view.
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

/// Format a worker's token usage into one compact caption (empty if zero).
pub fn format_usage_summary(usage: &WorkerUsage) -> String {
    let total_in = usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens;
    if total_in > 0 || usage.output_tokens > 0 {
        format!(
            "{} in / {} out",
            format_token_count(total_in),
            format_token_count(usage.output_tokens)
        )
    } else {
        String::new()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WorkersSummaryStats {
    pub total: usize,
    pub active: usize,
    pub completed: usize,
    pub failed: usize,
    pub interrupted: usize,
    pub stalled: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_cost_usd: f64,
    pub wall_ms: u64,
}

/// Aggregate worker counts, token totals, cost, and wall-clock duration.
pub fn aggregate_workers_summary(workers: &[WorkerRecord], now: u64) -> WorkersSummaryStats {
    let mut stats = WorkersSummaryStats {
        total: workers.len(),
        ..Default::default()
    };
    let mut min_start = u64::MAX;
    let mut max_end: u64 = 0;
    for worker in workers {
        if is_worker_active(worker.status) {
            stats.active += 1;
        } else if worker.status == WorkerStatus::Completed {
            stats.completed += 1;
        } else if worker.status == WorkerStatus::Failed {
            stats.failed += 1;
        } else if worker.status == WorkerStatus::Interrupted {
            stats.interrupted += 1;
        }
        if worker.stalled && worker.status == WorkerStatus::Running {
            stats.stalled += 1;
        }
        stats.input_tokens += worker.usage.input_tokens
            + worker.usage.cache_read_tokens
            + worker.usage.cache_write_tokens;
        stats.output_tokens += worker.usage.output_tokens;
        stats.total_cost_usd += worker.usage.total_cost_usd;
        if worker.started_at > 0 {
            if worker.started_at < min_start {
                min_start = worker.started_at;
            }
            let end = worker.finished_at.unwrap_or(if is_worker_active(worker.status) {
                now
            } else {
                worker.updated_at
            });
            if end > max_end {
                max_end = end;
            }
        }
    }
    stats.wall_ms = if min_start != u64::MAX && max_end >= min_start {
        max_end - min_start
    } else {
        0
    };
    stats
}

pub fn runs_for_session(runs: &[OrchRun], session: &OrchestrationSession) -> Vec<OrchRun> {
    let mut out: Vec<OrchRun> = runs
        .iter()
        .filter(|run| session.matches_parent(&run.parent_session_id))
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

pub fn tasks_for_session(tasks: &[OrchTask], session: &OrchestrationSession) -> Vec<OrchTask> {
    let mut out: Vec<OrchTask> = tasks
        .iter()
        .filter(|task| session.matches_parent(&task.parent_session_id))
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

pub fn waiting_gate_tasks_for_session(
    tasks: &[OrchTask],
    session: &OrchestrationSession,
) -> Vec<OrchTask> {
    tasks_for_session(tasks, session)
        .into_iter()
        .filter(|task| task.status == TaskStatus::WaitingGate)
        .collect()
}

pub fn circuit_breaker_for_session<'a>(
    breakers: &'a [CircuitBreakerSnapshot],
    session: &OrchestrationSession,
) -> Option<&'a CircuitBreakerSnapshot> {
    if let Some(conversation) = session.conversation_id.as_deref() {
        if let Some(breaker) = breakers
            .iter()
            .find(|breaker| breaker.parent_session_id == conversation && breaker.open)
        {
            return Some(breaker);
        }
    }
    breakers
        .iter()
        .find(|breaker| breaker.parent_session_id == session.id && breaker.open)
}

pub fn task_status_label(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Pending => "Pending",
        TaskStatus::Ready => "Ready",
        TaskStatus::WaitingGate => "Waiting gate",
        TaskStatus::Running => "Running",
        TaskStatus::Completed => "Completed",
        TaskStatus::Failed => "Failed",
        TaskStatus::Blocked => "Blocked",
        TaskStatus::Cancelled => "Cancelled",
    }
}

// ---------------------------------------------------------------------------
// Worker group / sidebar models
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkerGroupCounts {
    pub total: usize,
    pub active: usize,
    /// `running` workers (including stalled-at-idle ones).
    pub working: usize,
    /// Active workers waiting for tool approval.
    pub approval: usize,
    /// Workers with `waiting_answer` status.
    pub ask: usize,
    /// Running workers flagged `stalled`.
    pub stalled: usize,
    pub completed: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub interrupted: usize,
}

pub fn worker_group_counts(workers: &[WorkerRecord]) -> WorkerGroupCounts {
    let mut counts = WorkerGroupCounts {
        total: workers.len(),
        ..Default::default()
    };
    for worker in workers {
        let active = is_worker_active(worker.status);
        if active {
            counts.active += 1;
        }
        if worker.waiting_approval && active {
            counts.approval += 1;
        }
        match worker.status {
            WorkerStatus::Running => {
                counts.working += 1;
                if worker.stalled {
                    counts.stalled += 1;
                }
            }
            WorkerStatus::WaitingAnswer => {
                counts.ask += 1;
            }
            WorkerStatus::Completed => counts.completed += 1,
            WorkerStatus::Failed => counts.failed += 1,
            WorkerStatus::Cancelled => counts.cancelled += 1,
            WorkerStatus::Interrupted => counts.interrupted += 1,
        }
    }
    counts
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerRowBadge {
    pub label: &'static str,
    pub kind: &'static str,
    pub tooltip: String,
}

/// Badge precedence matches old `renderWorkerGroup` in `sidebar.ts`.
pub fn worker_row_badge(worker: &WorkerRecord) -> Option<WorkerRowBadge> {
    if worker.waiting_approval && is_worker_active(worker.status) {
        let tooltip = match worker.approval_tool.as_deref().filter(|tool| !tool.is_empty()) {
            Some(tool) => format!("Waiting for tool approval: {tool}"),
            None => "Waiting for tool approval".to_string(),
        };
        return Some(WorkerRowBadge {
            label: "Approve",
            kind: "approval",
            tooltip,
        });
    }
    if worker.status == WorkerStatus::WaitingAnswer {
        let tooltip = worker
            .pending_question
            .as_ref()
            .map(|question| question.question.clone())
            .filter(|question| !question.is_empty())
            .unwrap_or_else(|| "Waiting for coordinator answer".to_string());
        return Some(WorkerRowBadge {
            label: "Ask",
            kind: "waiting",
            tooltip,
        });
    }
    if worker.stalled && worker.status == WorkerStatus::Running {
        return Some(WorkerRowBadge {
            label: "Stall",
            kind: "stalled",
            tooltip: "No recent worker output".to_string(),
        });
    }
    if let Some(worktree) = worker.worktree.as_ref().filter(|wt| !wt.cleaned) {
        return Some(WorkerRowBadge {
            label: if worktree.merged { "Merged" } else { "WT" },
            kind: "worktree",
            tooltip: format!("Worktree: {}", worktree.branch),
        });
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupBadgeModel {
    pub label: String,
    pub kind: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarWorkerRowModel {
    pub worker_id: String,
    pub title: String,
    pub agent: String,
    pub status_text: String,
    pub tooltip: String,
    pub dot_state: String,
    pub is_active_row: bool,
    pub needs_approval: bool,
    pub badge: Option<WorkerRowBadge>,
    pub can_stop: bool,
    pub stop_tooltip: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarWorkerGroupModel {
    pub session_id: String,
    pub header_label: String,
    pub counts: WorkerGroupCounts,
    pub waiting_gate_count: usize,
    pub breaker_open: bool,
    pub group_badge: Option<GroupBadgeModel>,
    pub collapsed: bool,
    pub rows: Vec<SidebarWorkerRowModel>,
}

/// Build the sidebar worker group for one coordinator session.
pub fn build_sidebar_group_model(
    session: &OrchestrationSession,
    all_workers: &[WorkerRecord],
    all_runs: &[OrchRun],
    all_tasks: &[OrchTask],
    breakers: &[CircuitBreakerSnapshot],
    active_worker_id: Option<&str>,
    collapsed: bool,
) -> Option<SidebarWorkerGroupModel> {
    let workers = workers_for_session(all_workers, session);
    let runs = runs_for_session(all_runs, session);
    let gate_tasks = waiting_gate_tasks_for_session(all_tasks, session);
    let breaker = circuit_breaker_for_session(breakers, session);
    build_group_model_from(&session.id, &workers, !runs.is_empty(), &gate_tasks, breaker, active_worker_id, collapsed)
}

/// Build the project-level group for workers that match no session row.
pub fn build_orphan_group_model(project_id: &str, workers: &[WorkerRecord], active_worker_id: Option<&str>, collapsed: bool) -> Option<SidebarWorkerGroupModel> {
    let workers: Vec<WorkerRecord> = workers.iter().filter(|w| !is_bot_owned_worker(w)).cloned().collect();
    build_group_model_from(&format!("project:{project_id}"), &workers, false, &[], None, active_worker_id, collapsed)
}

/// Workers whose cwd/worktree belongs to `project_path` but match no session.
pub fn orphan_workers_for_project(all_workers: &[WorkerRecord], sessions: &[OrchestrationSession], project_path: &str) -> Vec<WorkerRecord> {
    let root = crate::app::session_registry::normalize_workspace_path(project_path);
    let within = |path: &str| {
        let p = crate::app::session_registry::normalize_workspace_path(path);
        !root.is_empty() && (p == root || p.strip_prefix(&root).is_some_and(|rest| rest.starts_with('/')))
    };
    let mut list: Vec<WorkerRecord> = all_workers.iter().filter(|w| {
        !is_bot_owned_worker(w) && !sessions.iter().any(|s| worker_belongs_to_session(w, s))
            && (within(&w.cwd) || w.worktree.as_ref().is_some_and(|wt| within(&wt.repo_root)))
    }).cloned().collect();
    list.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
    list
}

fn build_group_model_from(
    session_id: &str,
    workers: &[WorkerRecord],
    has_runs: bool,
    gate_tasks: &[OrchTask],
    breaker: Option<&CircuitBreakerSnapshot>,
    active_worker_id: Option<&str>,
    collapsed: bool,
) -> Option<SidebarWorkerGroupModel> {
    if workers.is_empty() && !has_runs && gate_tasks.is_empty() && breaker.is_none() {
        return None;
    }
    let counts = worker_group_counts(workers);
    let header_label = if counts.active > 0 {
        format!("Workers ({}/{})", counts.active, counts.total)
    } else {
        format!("Workers ({})", counts.total)
    };
    let group_badge = if breaker.is_some() {
        Some(GroupBadgeModel { label: "Paused".to_string(), kind: "danger" })
    } else if !gate_tasks.is_empty() {
        Some(GroupBadgeModel { label: format!("Gate ({})", gate_tasks.len()), kind: "gate" })
    } else {
        None
    };
    let rows = workers
        .iter()
        .map(|worker| {
            let active = is_worker_active(worker.status);
            let status_text = worker_status_label(worker);
            let model_label = worker_model_label(worker);
            let tooltip = match model_label {
                Some(model) => format!("{} · {} ({}) · {}", worker.title, worker.agent, model, status_text),
                None => format!("{} · {} · {}", worker.title, worker.agent, status_text),
            };
            let badge = worker_row_badge(worker);
            SidebarWorkerRowModel {
                worker_id: worker.id.clone(),
                title: worker.title.clone(),
                agent: worker.agent.clone(),
                status_text,
                tooltip,
                dot_state: worker_dot_state(worker).to_string(),
                is_active_row: active_worker_id == Some(worker.id.as_str()),
                needs_approval: worker.waiting_approval && active,
                badge,
                can_stop: active,
                stop_tooltip: format!("Stop worker \"{}\"", worker.title),
            }
        })
        .collect();
    Some(SidebarWorkerGroupModel {
        session_id: session_id.to_string(),
        header_label,
        counts,
        waiting_gate_count: gate_tasks.len(),
        breaker_open: breaker.is_some(),
        group_badge,
        collapsed,
        rows,
    })
}

// ---------------------------------------------------------------------------
// Banner model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerMode {
    Breaker,
    Gate,
    Notice,
    Approval,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchBannerModel {
    pub mode: BannerMode,
    pub session_id: String,
    pub text: String,
    pub tooltip: String,
    pub primary_label: &'static str,
    pub secondary_label: Option<&'static str>,
    pub parent_session_id: Option<String>,
    pub worker_id: Option<String>,
    pub formatted_prompt: Option<String>,
}

/// Build the chat/parent banner model. Precedence matches old `paintOrchBanner`:
/// breaker > decision gate > parent notice > approval > hidden.
pub fn build_banner_model(
    session: &OrchestrationSession,
    workers: &[WorkerRecord],
    tasks: &[OrchTask],
    notices: &[ParentNoticeSnapshot],
    breakers: &[CircuitBreakerSnapshot],
    overlay_open: bool,
) -> Option<OrchBannerModel> {
    if overlay_open {
        return None;
    }
    if let Some(breaker) = circuit_breaker_for_session(breakers, session) {
        let text = format!(
            "Worker circuit breaker open ({} consecutive failures)",
            breaker.failures
        );
        return Some(OrchBannerModel {
            mode: BannerMode::Breaker,
            session_id: session.id.clone(),
            text: text.clone(),
            tooltip: text,
            primary_label: "Reset breaker",
            secondary_label: Some("Summary"),
            parent_session_id: Some(breaker.parent_session_id.clone()),
            worker_id: None,
            formatted_prompt: None,
        });
    }
    let waiting_gates = waiting_gate_tasks_for_session(tasks, session);
    if let Some(gate) = waiting_gates.first() {
        let text = format!("Decision gate waiting: {}", gate.title);
        let tooltip = if gate.description.is_empty() {
            gate.title.clone()
        } else {
            gate.description.clone()
        };
        return Some(OrchBannerModel {
            mode: BannerMode::Gate,
            session_id: session.id.clone(),
            text,
            tooltip,
            primary_label: "Review in summary",
            secondary_label: None,
            parent_session_id: Some(gate.parent_session_id.clone()),
            worker_id: None,
            formatted_prompt: None,
        });
    }
    if let Some(notice) = notice_for_session(notices, session) {
        return Some(OrchBannerModel {
            mode: BannerMode::Notice,
            session_id: session.id.clone(),
            text: format_notice_headline(notice),
            tooltip: notice.formatted_prompt.clone(),
            primary_label: "Send result to chat",
            secondary_label: Some("Dismiss"),
            parent_session_id: Some(notice.parent_session_id.clone()),
            worker_id: None,
            formatted_prompt: Some(notice.formatted_prompt.clone()),
        });
    }
    let session_workers = workers_for_session(workers, session);
    if let Some(waiting) = session_workers
        .iter()
        .find(|worker| is_worker_active(worker.status) && worker.waiting_approval)
    {
        let tool_suffix = waiting
            .approval_tool
            .as_deref()
            .filter(|tool| !tool.is_empty())
            .map(|tool| format!(" ({tool})"))
            .unwrap_or_default();
        let text = format!("Worker waiting for approval: {}{tool_suffix}", waiting.title);
        return Some(OrchBannerModel {
            mode: BannerMode::Approval,
            session_id: session.id.clone(),
            text: text.clone(),
            tooltip: text,
            primary_label: "Open worker",
            secondary_label: None,
            parent_session_id: Some(waiting.parent_session_id.clone()),
            worker_id: Some(waiting.id.clone()),
            formatted_prompt: None,
        });
    }
    None
}

// ---------------------------------------------------------------------------
// Summary / DAG / worktree models
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackKind {
    Info,
    Ok,
    Warn,
    Error,
}

impl FeedbackKind {
    pub fn key(self) -> &'static str {
        match self {
            FeedbackKind::Info => "info",
            FeedbackKind::Ok => "ok",
            FeedbackKind::Warn => "warn",
            FeedbackKind::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerPanelFeedback {
    pub kind: FeedbackKind,
    pub text: String,
    pub conflicts: Vec<String>,
    pub needs_force_clean: bool,
}

/// Per-worker transient UI state (busy keys, inline diff drawer, feedback).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorkerUiState {
    pub busy_actions: HashSet<String>,
    pub open_diffs: HashSet<String>,
    pub loading_diffs: HashSet<String>,
    pub diffs: HashMap<String, WorktreeDiffSnapshot>,
    pub feedback: HashMap<String, WorkerPanelFeedback>,
}

impl WorkerUiState {
    pub fn busy(&self, kind: &str, worker_id: &str) -> bool {
        self.busy_actions.contains(&format!("{kind}:{worker_id}"))
    }

    pub fn set_busy(&mut self, kind: &str, worker_id: &str) {
        self.busy_actions.insert(format!("{kind}:{worker_id}"));
    }

    pub fn clear_busy(&mut self, kind: &str, worker_id: &str) {
        self.busy_actions.remove(&format!("{kind}:{worker_id}"));
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkerCardActions {
    pub active: bool,
    pub can_stop: bool,
    pub can_resume: bool,
    pub resume_busy: bool,
    pub resume_label: String,
    pub has_worktree_actions: bool,
    pub can_diff: bool,
    pub diff_open: bool,
    pub diff_loading: bool,
    pub diff_label: String,
    pub can_merge: bool,
    pub merge_busy: bool,
    pub merge_label: String,
    pub can_clean: bool,
    pub clean_busy: bool,
    pub clean_label: String,
    pub can_open_path: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiffDrawerModel {
    pub snapshot: Option<WorktreeDiffSnapshot>,
    pub stat_text: String,
    pub files: Vec<String>,
    pub code: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkerCardModel {
    pub worker_id: String,
    pub title: String,
    pub worker: WorkerRecord,
    pub active: bool,
    pub dot_state: String,
    pub status_label: String,
    pub worktree_pill: Option<String>,
    pub elapsed_ms: u64,
    pub meta_line: String,
    pub detail_text: Option<String>,
    pub detail_is_error: bool,
    pub actions: WorkerCardActions,
    pub feedback: Option<WorkerPanelFeedback>,
    pub diff: Option<DiffDrawerModel>,
    pub cost_text: String,
    pub client: String,
    pub model_label: Option<String>,
    pub usage_summary: String,
}

pub fn worker_elapsed_ms(worker: &WorkerRecord, now: u64) -> u64 {
    if worker.finished_at.is_some() {
        worker.duration_ms
    } else if worker.started_at > 0 {
        worker
            .duration_ms
            .max(now.saturating_sub(worker.started_at))
    } else {
        worker.duration_ms
    }
}

pub fn worker_worktree_pill(worker: &WorkerRecord) -> Option<String> {
    let worktree = worker.worktree.as_ref().filter(|wt| !wt.cleaned)?;
    Some(if worktree.merged {
        format!("WT merged ({})", worktree.branch)
    } else {
        worktree.branch.clone()
    })
}

pub fn diff_drawer_model(
    worker_id: &str,
    ui: &WorkerUiState,
) -> Option<DiffDrawerModel> {
    if !ui.open_diffs.contains(worker_id) {
        return None;
    }
    let snapshot = ui.diffs.get(worker_id).cloned();
    let (stat_text, files, code) = match &snapshot {
        Some(diff) => {
            let files_n = diff.changed_files.len();
            let commits_n = diff.commit_count;
            let stat = format!(
                "{files_n} file{} · {commits_n} commit{}{}",
                if files_n == 1 { "" } else { "s" },
                if commits_n == 1 { "" } else { "s" },
                if diff.has_uncommitted {
                    " · uncommitted changes"
                } else {
                    ""
                }
            );
            let code = if !diff.diff.is_empty() {
                diff.diff.clone()
            } else if !diff.stat.is_empty() {
                diff.stat.clone()
            } else {
                "(no changes)".to_string()
            };
            (stat, diff.changed_files.clone(), code)
        }
        None => (String::new(), Vec::new(), String::new()),
    };
    Some(DiffDrawerModel {
        snapshot,
        stat_text,
        files,
        code,
    })
}

pub fn build_worker_card(
    worker: &WorkerRecord,
    ui: &WorkerUiState,
    now: u64,
) -> WorkerCardModel {
    let active = is_worker_active(worker.status);
    let status_label = worker_status_label(worker);
    let model_label = worker_model_label(worker);
    let elapsed_ms = worker_elapsed_ms(worker, now);
    let usage_summary = format_usage_summary(&worker.usage);
    let cost_text = format_cost_usd(worker.usage.total_cost_usd);
    let mut meta_parts: Vec<String> = vec![worker.agent.clone()];
    if let Some(model) = &model_label {
        meta_parts.push(model.clone());
    }
    meta_parts.push(format_duration_ms(elapsed_ms));
    if !usage_summary.is_empty() {
        meta_parts.push(usage_summary.clone());
    }
    if let Some(task_id) = &worker.task_id {
        meta_parts.push(format!("task: {task_id}"));
    }
    let detail_text = match worker.summary.as_ref() {
        Some(summary) => {
            if summary.is_empty() {
                None
            } else {
                Some(summary.clone())
            }
        }
        None => {
            if worker.task.is_empty() {
                None
            } else {
                Some(worker.task.clone())
            }
        }
    };
    let worktree_live = worker
        .worktree
        .as_ref()
        .filter(|wt| !wt.cleaned)
        .cloned();
    let resume_busy = ui.busy("resume", &worker.id);
    let merge_busy = ui.busy("merge", &worker.id);
    let clean_busy = ui.busy("clean", &worker.id);
    let diff_open = ui.open_diffs.contains(&worker.id);
    let diff_loading = ui.loading_diffs.contains(&worker.id);
    let actions = WorkerCardActions {
        active,
        can_stop: active,
        can_resume: worker.status == WorkerStatus::Interrupted
            || worker.status == WorkerStatus::Failed,
        resume_busy,
        resume_label: if resume_busy {
            "Resuming…".to_string()
        } else {
            "Resume".to_string()
        },
        has_worktree_actions: worktree_live.is_some(),
        can_diff: worktree_live.is_some(),
        diff_open,
        diff_loading,
        diff_label: if diff_loading {
            "Loading…".to_string()
        } else if diff_open {
            "Hide Diff".to_string()
        } else {
            "Diff".to_string()
        },
        can_merge: worktree_live.is_some()
            && !worktree_live.as_ref().is_some_and(|wt| wt.merged)
            && !active,
        merge_busy,
        merge_label: if merge_busy {
            "Merging…".to_string()
        } else {
            "Merge".to_string()
        },
        can_clean: worktree_live.is_some() && !active,
        clean_busy,
        clean_label: if clean_busy {
            "Cleaning…".to_string()
        } else {
            "Clean".to_string()
        },
        can_open_path: worktree_live.is_some(),
    };
    let feedback = ui.feedback.get(&worker.id).cloned();
    let diff = diff_drawer_model(&worker.id, ui);
    WorkerCardModel {
        worker_id: worker.id.clone(),
        title: worker.title.clone(),
        worker: worker.clone(),
        active,
        dot_state: worker_dot_state(worker).to_string(),
        status_label,
        worktree_pill: worker_worktree_pill(worker),
        elapsed_ms,
        meta_line: meta_parts.join(" · "),
        detail_text,
        detail_is_error: worker.status == WorkerStatus::Failed,
        actions,
        feedback,
        diff,
        cost_text,
        client: worker.agent.clone(),
        model_label,
        usage_summary,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DagTaskRowModel {
    pub task_id: String,
    pub title: String,
    pub status: TaskStatus,
    pub status_key: String,
    pub status_label: String,
    pub requires_gate: bool,
    pub meta_text: String,
    pub can_open_worker: bool,
    pub worker_id: Option<String>,
    pub can_decide_gate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DagRunGroupModel {
    pub run_id: Option<String>,
    pub title: String,
    pub pill: String,
    pub status_key: String,
    pub tasks: Vec<DagTaskRowModel>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DagSectionModel {
    pub heading: String,
    pub groups: Vec<DagRunGroupModel>,
}

/// Build the Task DAG & Decision Gates section exactly like old `renderDagSection`.
pub fn build_dag_section(
    runs: &[OrchRun],
    tasks: &[OrchTask],
    workers: &[WorkerRecord],
) -> DagSectionModel {
    let worker_ids: HashSet<&str> = workers.iter().map(|worker| worker.id.as_str()).collect();
    let task_titles: HashMap<&str, &str> = tasks
        .iter()
        .map(|task| (task.id.as_str(), task.title.as_str()))
        .collect();

    let mut tasks_by_run: Vec<(String, Vec<OrchTask>)> = Vec::new();
    for task in tasks {
        if let Some((_, list)) = tasks_by_run
            .iter_mut()
            .find(|(run_id, _)| *run_id == task.run_id)
        {
            list.push(task.clone());
        } else {
            tasks_by_run.push((task.run_id.clone(), vec![task.clone()]));
        }
    }

    let mut ordered_runs: Vec<(Option<OrchRun>, Vec<OrchTask>)> = runs
        .iter()
        .map(|run| {
            let group_tasks = tasks_by_run
                .iter()
                .find(|(run_id, _)| *run_id == run.id)
                .map(|(_, tasks)| tasks.clone())
                .unwrap_or_default();
            (Some(run.clone()), group_tasks)
        })
        .collect();
    let seen_run_ids: HashSet<&str> = runs.iter().map(|run| run.id.as_str()).collect();
    for (run_id, list) in &tasks_by_run {
        if !seen_run_ids.contains(run_id.as_str()) {
            ordered_runs.push((None, list.clone()));
        }
    }

    let groups = ordered_runs
        .into_iter()
        .map(|(run, group_tasks)| {
            let title = run
                .as_ref()
                .map(|run| run.title.clone())
                .unwrap_or_else(|| "Task Run".to_string());
            let status_key = run
                .as_ref()
                .map(|run| run_status_key(run.status).to_string())
                .unwrap_or_else(|| "active".to_string());
            let done_count = group_tasks
                .iter()
                .filter(|task| task.status == TaskStatus::Completed)
                .count();
            let pill = format!(
                "{}/{} · {}",
                done_count,
                group_tasks.len(),
                status_key
            );
            let rows = group_tasks
                .into_iter()
                .map(|task| {
                    let mut meta_bits: Vec<String> = vec![task.id.clone()];
                    if !task.deps.is_empty() {
                        let dep_names: Vec<String> = task
                            .deps
                            .iter()
                            .map(|dep_id| {
                                task_titles
                                    .get(dep_id.as_str())
                                    .map(|title| (*title).to_string())
                                    .unwrap_or_else(|| dep_id.clone())
                            })
                            .collect();
                        meta_bits.push(format!("deps: {}", dep_names.join(", ")));
                    }
                    if let Some(note) = task.gate_note.as_deref().filter(|note| !note.is_empty()) {
                        meta_bits.push(format!("note: {note}"));
                    }
                    let can_open_worker = task
                        .worker_id
                        .as_deref()
                        .is_some_and(|worker_id| worker_ids.contains(worker_id));
                    DagTaskRowModel {
                        task_id: task.id.clone(),
                        title: task.title.clone(),
                        status: task.status,
                        status_key: task_status_key(task.status).to_string(),
                        status_label: task_status_label(task.status).to_string(),
                        requires_gate: task.requires_gate,
                        meta_text: meta_bits.join(" · "),
                        can_open_worker,
                        worker_id: task.worker_id.clone(),
                        can_decide_gate: task.status == TaskStatus::WaitingGate,
                    }
                })
                .collect();
            DagRunGroupModel {
                run_id: run.map(|run| run.id),
                title,
                pill,
                status_key,
                tasks: rows,
            }
        })
        .collect();
    DagSectionModel {
        heading: "Task DAG & Decision Gates".to_string(),
        groups,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryMetricCard {
    pub label: String,
    pub value: String,
    pub sub: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SummaryModel {
    pub title: String,
    pub header_meta: String,
    pub stats: WorkersSummaryStats,
    pub show_stop_all: bool,
    pub breaker: Option<CircuitBreakerSnapshot>,
    pub breaker_message: Option<String>,
    pub metrics: Vec<SummaryMetricCard>,
    pub dag: Option<DagSectionModel>,
    pub workers_heading: String,
    pub empty_message: Option<String>,
    pub workers: Vec<WorkerCardModel>,
}

/// Build the old `OrchSummaryOverlay` model. `workers`, `runs` and `tasks` are
/// expected to already be filtered for the session; `breaker` is the session's
/// breaker snapshot (it is only rendered when open).
pub fn build_summary_model(
    session_label: &str,
    workers: &[WorkerRecord],
    runs: &[OrchRun],
    tasks: &[OrchTask],
    breaker: Option<&CircuitBreakerSnapshot>,
    ui: &WorkerUiState,
    now: u64,
) -> SummaryModel {
    let stats = aggregate_workers_summary(workers, now);
    let mut meta_parts: Vec<String> = vec![format!(
        "{} worker{}",
        stats.total,
        if stats.total == 1 { "" } else { "s" }
    )];
    if stats.active > 0 {
        meta_parts.push(format!("{} active", stats.active));
    }
    if stats.completed > 0 {
        meta_parts.push(format!("{} done", stats.completed));
    }
    if stats.failed > 0 {
        meta_parts.push(format!("{} failed", stats.failed));
    }
    if stats.interrupted > 0 {
        meta_parts.push(format!("{} interrupted", stats.interrupted));
    }
    if stats.wall_ms > 0 {
        meta_parts.push(format!("elapsed {}", format_duration_ms(stats.wall_ms)));
    }
    if stats.input_tokens > 0 || stats.output_tokens > 0 {
        meta_parts.push(format!(
            "{} in / {} out",
            format_token_count(stats.input_tokens),
            format_token_count(stats.output_tokens)
        ));
    }
    let elapsed_sub = if stats.stalled > 0 {
        format!("{} stalled", stats.stalled)
    } else if stats.interrupted > 0 {
        format!("{} resumable", stats.interrupted)
    } else {
        "start to finish".to_string()
    };
    let metrics = vec![
        SummaryMetricCard {
            label: "Workers".to_string(),
            value: format!("{}/{}", stats.completed, stats.total),
            sub: format!("{} active", stats.active),
        },
        SummaryMetricCard {
            label: "Tokens".to_string(),
            value: format_token_count(stats.input_tokens + stats.output_tokens),
            sub: format!(
                "{} in · {} out",
                format_token_count(stats.input_tokens),
                format_token_count(stats.output_tokens)
            ),
        },
        SummaryMetricCard {
            label: "Elapsed".to_string(),
            value: if stats.wall_ms > 0 {
                format_duration_ms(stats.wall_ms)
            } else {
                "0s".to_string()
            },
            sub: elapsed_sub,
        },
        SummaryMetricCard {
            label: "Cost".to_string(),
            value: format_cost_usd(stats.total_cost_usd),
            sub: "total worker cost".to_string(),
        },
    ];
    let open_breaker = breaker.filter(|breaker| breaker.open).cloned();
    let breaker_message = open_breaker.as_ref().map(|breaker| {
        format!(
            "Circuit breaker open after {} consecutive worker failures. New worker spawns are paused.",
            breaker.failures
        )
    });
    let dag = if !runs.is_empty() || !tasks.is_empty() {
        Some(build_dag_section(runs, tasks, workers))
    } else {
        None
    };
    let cards = workers
        .iter()
        .map(|worker| build_worker_card(worker, ui, now))
        .collect();
    SummaryModel {
        title: format!("Workers Summary — {session_label}"),
        header_meta: meta_parts.join(" · "),
        stats,
        show_stop_all: stats.active > 0,
        breaker: open_breaker,
        breaker_message,
        metrics,
        dag,
        workers_heading: format!("Workers ({})", workers.len()),
        empty_message: if workers.is_empty() {
            Some("No workers spawned for this session yet.".to_string())
        } else {
            None
        },
        workers: cards,
    }
}

// ---------------------------------------------------------------------------
// Host event parsing / state updates
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum OrchestrationHostUpdate {
    WorkerChanged {
        change: OrchWorkerChange,
        worker: Box<WorkerRecord>,
    },
    ParentNotice(ParentNoticeSnapshot),
    CircuitBreaker(CircuitBreakerSnapshot),
    TasksChanged(TasksChangedPayload),
}

/// Parse one typed host event into an orchestration update (invalid payloads are
/// ignored so a malformed event can never blank the UI).
pub fn parse_host_event(event: &HostEvent) -> Option<OrchestrationHostUpdate> {
    match event {
        HostEvent::OrchWorkerChanged { change, worker } => {
            let worker = serde_json::from_value::<WorkerRecord>(worker.clone()).ok()?;
            Some(OrchestrationHostUpdate::WorkerChanged {
                change: *change,
                worker: Box::new(worker),
            })
        }
        HostEvent::OrchParentNotice(ParentNoticePayload {
            parent_session_id,
            items,
            formatted_prompt,
        }) => {
            let parsed_items: Vec<WakeItem> = items
                .iter()
                .filter_map(|value| serde_json::from_value::<WakeItem>(value.clone()).ok())
                .collect();
            Some(OrchestrationHostUpdate::ParentNotice(
                ParentNoticeSnapshot {
                    parent_session_id: parent_session_id.clone(),
                    items: parsed_items,
                    formatted_prompt: formatted_prompt.clone(),
                },
            ))
        }
        HostEvent::OrchCircuitBreaker(CircuitBreakerPayload {
            parent_session_id,
            failures,
            open,
        }) => Some(OrchestrationHostUpdate::CircuitBreaker(
            CircuitBreakerSnapshot {
                parent_session_id: parent_session_id.clone(),
                failures: *failures,
                open: *open,
            },
        )),
        HostEvent::OrchTasksChanged(payload) => {
            Some(OrchestrationHostUpdate::TasksChanged(payload.clone()))
        }
        _ => None,
    }
}

/// Old event-handler semantics for a circuit breaker snapshot: keep non-zero
/// counts / open breakers, drop reset or junk snapshots.
pub fn breaker_should_store(breaker: &CircuitBreakerSnapshot) -> bool {
    breaker.open || breaker.failures > 0
}

/// Old `paintOrchBanner` + `paintWorkerOverlayHeader` header-meta string.
pub fn worker_overlay_meta(worker: &WorkerRecord) -> String {
    let status = worker_status_label(worker);
    match worker_model_label(worker) {
        Some(model) => format!("{} · {} · {}", worker.agent, model, status),
        None => format!("{} · {}", worker.agent, status),
    }
}

/// Old `workerClaudePermission` helper exposed for tests and integrations.
pub fn worker_permission_for_chat(worker: &WorkerRecord) -> Option<String> {
    if worker.agent == "claude" || worker.agent == "codex" {
        Some(worker_claude_permission(&worker.permission).to_string())
    } else {
        None
    }
}

/// Helper to build a `WorkerWorktree` fixture-free check: true when a worker has
/// an uncleaned worktree.
pub fn has_live_worktree(worker: &WorkerRecord) -> bool {
    worker
        .worktree
        .as_ref()
        .is_some_and(|worktree| !worktree.cleaned)
}

/// Convenience for containers: find a worker's worktree path if live.
pub fn live_worktree_path(worker: &WorkerRecord) -> Option<String> {
    worker
        .worktree
        .as_ref()
        .filter(|wt| !wt.cleaned)
        .map(|wt| wt.path.clone())
}

/// Keep the old `WorkerWorktree` import used in public signatures/tests.
pub fn worktree_branch(worktree: &WorkerWorktree) -> &str {
    &worktree.branch
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::orchestration::{PendingQuestion, WorktreeMergeResult};
    use serde_json::json;

    fn make_worker(overrides: WorkerRecord) -> WorkerRecord {
        overrides
    }

    fn worker(id: &str) -> WorkerRecord {
        WorkerRecord {
            id: id.to_string(),
            parent_session_id: "conv-1".to_string(),
            tab_id: "w_1".to_string(),
            session_id: "ws_1".to_string(),
            title: "Audit auth".to_string(),
            task: "Check auth flow".to_string(),
            agent: "pi".to_string(),
            cwd: "C:\\repo".to_string(),
            provider: None,
            model: None,
            effort: None,
            permission: "default".to_string(),
            send_key: None,
            status: WorkerStatus::Running,
            created_at: 100,
            updated_at: 100,
            started_at: 100,
            finished_at: None,
            duration_ms: 0,
            timeout_secs: 600,
            last_activity_at: 100,
            stalled: false,
            usage: WorkerUsage::default(),
            summary: None,
            artifacts: Vec::new(),
            pending_question: None,
            depth: 1,
            waiting_approval: false,
            approval_tool: None,
            worktree: None,
            run_id: None,
            task_id: None,
            bot_item_id: None,
            stop_reason: None,
        }
    }

    fn session() -> OrchestrationSession {
        OrchestrationSession::new("tab-1", Some("conv-1"))
    }

    fn run(id: &str, status: RunStatus, created_at: u64) -> OrchRun {
        OrchRun {
            id: id.to_string(),
            parent_session_id: "conv-1".to_string(),
            title: "Ship".to_string(),
            status,
            created_at,
            updated_at: created_at,
        }
    }

    fn task(id: &str, run_id: &str, status: TaskStatus, created_at: u64) -> OrchTask {
        OrchTask {
            id: id.to_string(),
            run_id: run_id.to_string(),
            parent_session_id: "conv-1".to_string(),
            title: "Task".to_string(),
            description: String::new(),
            deps: Vec::new(),
            requires_gate: false,
            gate_approved: None,
            gate_note: None,
            status,
            worker_id: None,
            summary: None,
            created_at,
            updated_at: created_at,
        }
    }

    #[test]
    fn workers_match_both_session_id_and_conversation_id_and_sort() {
        let session = session();
        let other = OrchestrationSession::new("tab-2", Some("conv-2"));
        let w_late = WorkerRecord {
            id: "w_b".into(),
            parent_session_id: "conv-1".into(),
            created_at: 200,
            ..worker("w_b")
        };
        let w_early = WorkerRecord {
            id: "w_a".into(),
            parent_session_id: "tab-1".into(),
            created_at: 100,
            ..worker("w_a")
        };
        let w_other = WorkerRecord {
            id: "w_c".into(),
            parent_session_id: "conv-2".into(),
            created_at: 50,
            ..worker("w_c")
        };
        assert!(worker_belongs_to_session(&w_late, &session));
        assert!(worker_belongs_to_session(&w_early, &session));
        assert!(!worker_belongs_to_session(&w_other, &session));
        let list = workers_for_session(&[w_late, w_other, w_early], &session);
        assert_eq!(list.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(), ["w_a", "w_b"]);
        let sessions = vec![session, other];
        assert_eq!(
            find_parent_session(&sessions, "conv-1").map(|s| s.id.as_str()),
            Some("tab-1")
        );
        assert_eq!(
            find_parent_session(&sessions, "tab-2").map(|s| s.id.as_str()),
            Some("tab-2")
        );
        assert!(find_parent_session(&sessions, "unknown").is_none());
    }

    #[test]
    fn active_parent_ids_dedupe_and_ignore_terminal_states() {
        let session = session();
        let workers = vec![
            WorkerRecord { id: "w_1".into(), parent_session_id: "conv-1".into(), status: WorkerStatus::Running, ..worker("w_1") },
            WorkerRecord { id: "w_2".into(), parent_session_id: "conv-1".into(), status: WorkerStatus::WaitingAnswer, ..worker("w_2") },
            WorkerRecord { id: "w_3".into(), parent_session_id: "tab-1".into(), status: WorkerStatus::Completed, ..worker("w_3") },
            WorkerRecord { id: "w_4".into(), parent_session_id: "tab-1".into(), status: WorkerStatus::Failed, ..worker("w_4") },
            WorkerRecord { id: "w_5".into(), parent_session_id: "conv-2".into(), status: WorkerStatus::Running, ..worker("w_5") },
        ];
        assert!(is_worker_active(WorkerStatus::Running));
        assert!(is_worker_active(WorkerStatus::WaitingAnswer));
        assert!(!is_worker_active(WorkerStatus::Completed));
        assert!(!is_worker_active(WorkerStatus::Failed));
        assert!(!is_worker_active(WorkerStatus::Cancelled));
        assert_eq!(active_parent_ids_for_session(&workers, &session), vec!["conv-1"]);
    }

    #[test]
    fn status_labels_prioritize_active_tool_approval() {
        let w = WorkerRecord {
            status: WorkerStatus::Running,
            waiting_approval: true,
            approval_tool: Some("Bash".into()),
            ..worker("w")
        };
        assert_eq!(worker_status_label(&w), "Needs approval (Bash)");
        let w = WorkerRecord {
            status: WorkerStatus::Completed,
            waiting_approval: true,
            approval_tool: Some("Bash".into()),
            ..worker("w")
        };
        assert_eq!(worker_status_label(&w), "Completed");
        let w = WorkerRecord { status: WorkerStatus::WaitingAnswer, ..worker("w") };
        assert_eq!(worker_status_label(&w), "Waiting for coordinator");
        let w = WorkerRecord { status: WorkerStatus::Cancelled, ..worker("w") };
        assert_eq!(worker_status_label(&w), "Cancelled");
        let w = WorkerRecord { status: WorkerStatus::Interrupted, ..worker("w") };
        assert_eq!(worker_status_label(&w), "Interrupted (app restarted)");
        let w = WorkerRecord { status: WorkerStatus::Running, stalled: true, ..worker("w") };
        assert_eq!(worker_status_label(&w), "Stalled (no recent output)");
    }

    #[test]
    fn notice_selection_and_headlines_cover_single_and_coalesced() {
        let single = ParentNoticeSnapshot {
            parent_session_id: "conv-1".into(),
            formatted_prompt: "[MultiTerminals Orchestration Update] ...".into(),
            items: vec![WakeItem {
                worker_id: "w_1".into(),
                worker_title: "Lint check".into(),
                agent: "pi".into(),
                kind: WakeKind::Done,
                status: WorkerStatus::Completed,
                text: "All clean".into(),
                options: vec![],
                artifacts: vec![],
                created_at: 100,
            }],
        };
        let notices = vec![single.clone()];
        let session = session();
        let found = notice_for_session(&notices, &session).unwrap();
        assert_eq!(found.parent_session_id, "conv-1");
        assert_eq!(format_notice_headline(&single), "Worker \"Lint check\" finished");

        let ask = ParentNoticeSnapshot {
            items: vec![WakeItem {
                worker_id: "w_2".into(),
                worker_title: "Auth".into(),
                agent: "pi".into(),
                kind: WakeKind::Ask,
                status: WorkerStatus::WaitingAnswer,
                text: "?".into(),
                options: vec![],
                artifacts: vec![],
                created_at: 100,
            }],
            ..single.clone()
        };
        assert_eq!(format_notice_headline(&ask), "Worker \"Auth\" needs your input");
        let stalled = ParentNoticeSnapshot {
            items: vec![WakeItem {
                kind: WakeKind::Stalled,
                ..ask.items[0].clone()
            }],
            ..single.clone()
        };
        assert_eq!(format_notice_headline(&stalled), "Worker \"Auth\" appears stalled");
        let failed = ParentNoticeSnapshot {
            items: vec![WakeItem {
                kind: WakeKind::Failed,
                ..ask.items[0].clone()
            }],
            ..single.clone()
        };
        assert_eq!(format_notice_headline(&failed), "Worker \"Auth\" failed");
        let multi = ParentNoticeSnapshot {
            items: vec![single.items[0].clone(), ask.items[0].clone()],
            ..single
        };
        assert_eq!(format_notice_headline(&multi), "2 worker updates ready");
    }

    #[test]
    fn ephemeral_chat_target_matches_old_worker_to_ephemeral_session() {
        let claude = WorkerRecord {
            id: "w_c".into(),
            tab_id: "w_c".into(),
            session_id: "claude-sid".into(),
            agent: "claude".into(),
            permission: "full".into(),
            provider: None,
            model: Some("deepseek-chat".into()),
            ..worker("w_c")
        };
        let target = worker_chat_target(&claude);
        assert_eq!(target.thread_id, "w_c");
        assert_eq!(target.conversation_id, "claude-sid");
        assert_eq!(target.permission, "bypassPermissions");
        let ephemeral = target.to_session("proj-1");
        assert_eq!(ephemeral.id, "w_c");
        assert_eq!(ephemeral.conversation_id.as_deref(), Some("claude-sid"));
        assert_eq!(ephemeral.command.as_deref(), Some("claude"));
        assert_eq!(ephemeral.surface.as_deref(), Some("chat"));
        assert_eq!(ephemeral.chat_permission.as_deref(), Some("bypassPermissions"));
        assert_eq!(ephemeral.project_id, "proj-1");

        let pi = WorkerRecord { agent: "pi".into(), permission: "default".into(), ..worker("w_p") };
        let target = worker_chat_target(&pi);
        assert_eq!(target.chat_permission(), None);
        assert_eq!(worker_permission_for_chat(&pi), None);
    }

    #[test]
    fn model_labels_effort_and_formatters() {
        let base = worker("w");
        assert_eq!(worker_model_label(&base), None);
        let w = WorkerRecord { provider: Some("neon".into()), model: Some("gemini-neon".into()), ..base.clone() };
        assert_eq!(worker_model_label(&w).as_deref(), Some("neon/gemini-neon"));
        let w = WorkerRecord { provider: Some("neon".into()), model: Some("gemini-neon".into()), effort: Some("high".into()), ..base.clone() };
        assert_eq!(worker_model_label(&w).as_deref(), Some("neon/gemini-neon · high"));
        let w = WorkerRecord { provider: None, model: None, effort: Some("medium".into()), ..base };
        assert_eq!(worker_model_label(&w).as_deref(), Some("medium"));

        assert_eq!(format_duration_ms(45_000), "45s");
        assert_eq!(format_duration_ms(125_000), "2m 5s");
        assert_eq!(format_duration_ms(3_720_000), "1h 2m");
        assert_eq!(format_duration_ms(450), "450ms");
        assert_eq!(format_duration_ms(1500), "1.5s");
        assert_eq!(format_duration_ms(9_940), "9.9s");
        assert_eq!(format_duration_ms(9_950), "10s");
        assert_eq!(format_duration_ms(0), "0ms");
        assert_eq!(format_token_count(840), "840");
        assert_eq!(format_token_count(12_400), "12K");
        assert_eq!(format_token_count(1_250_000), "1.25M");
        assert_eq!(format_token_count(0), "0");
        assert_eq!(format_cost_usd(0.0), "$0.00");
        assert_eq!(format_cost_usd(0.0042), "$0.0042");
        assert_eq!(format_cost_usd(1.5), "$1.50");

        let usage = WorkerUsage {
            input_tokens: 1000,
            output_tokens: 250,
            cache_read_tokens: 500,
            cache_write_tokens: 0,
            total_cost_usd: 0.042,
        };
        assert_eq!(format_usage_summary(&usage), "1.5K in / 250 out");
        assert_eq!(format_usage_summary(&WorkerUsage::default()), "");
    }

    #[test]
    fn aggregate_and_session_selectors_roll_up_metrics() {
        let w1 = WorkerRecord {
            id: "w_1".into(),
            status: WorkerStatus::Completed,
            started_at: 1000,
            finished_at: Some(11_000),
            duration_ms: 10_000,
            usage: WorkerUsage {
                input_tokens: 2000,
                output_tokens: 500,
                total_cost_usd: 0.02,
                ..Default::default()
            },
            ..worker("w_1")
        };
        let w2 = WorkerRecord {
            id: "w_2".into(),
            status: WorkerStatus::Interrupted,
            started_at: 5000,
            finished_at: Some(25_000),
            duration_ms: 20_000,
            usage: WorkerUsage {
                input_tokens: 1000,
                output_tokens: 400,
                cache_read_tokens: 500,
                total_cost_usd: 0.03,
                ..Default::default()
            },
            ..worker("w_2")
        };
        let stats = aggregate_workers_summary(&[w1, w2], 30_000);
        assert_eq!(stats.total, 2);
        assert_eq!(stats.completed, 1);
        assert_eq!(stats.interrupted, 1);
        assert_eq!(stats.input_tokens, 3500);
        assert_eq!(stats.output_tokens, 900);
        assert_eq!(stats.wall_ms, 24_000);
        assert!((stats.total_cost_usd - 0.05).abs() < 1e-9);

        let runs = vec![run("r1", RunStatus::Active, 10)];
        let tasks = vec![OrchTask {
            requires_gate: true,
            description: "deploy".into(),
            status: TaskStatus::WaitingGate,
            ..task("t1", "r1", TaskStatus::WaitingGate, 10)
        }];
        let breakers = vec![CircuitBreakerSnapshot {
            parent_session_id: "conv-1".into(),
            failures: 3,
            open: true,
        }];
        let s = session();
        assert_eq!(runs_for_session(&runs, &s).len(), 1);
        assert_eq!(tasks_for_session(&tasks, &s).len(), 1);
        assert_eq!(waiting_gate_tasks_for_session(&tasks, &s).len(), 1);
        assert_eq!(
            circuit_breaker_for_session(&breakers, &s).map(|b| b.failures),
            Some(3)
        );
        assert_eq!(task_status_label(TaskStatus::WaitingGate), "Waiting gate");
        assert_eq!(worker_overlay_meta(&WorkerRecord { provider: Some("neon".into()), model: Some("m".into()), ..worker("w") }), "pi · neon/m · Running");
    }

    #[test]
    fn sidebar_group_header_badges_counts_and_collapse() {
        let s = session();
        let workers = vec![
            WorkerRecord { id: "w1".into(), status: WorkerStatus::Running, stalled: true, ..worker("w1") },
            WorkerRecord { id: "w2".into(), status: WorkerStatus::Running, waiting_approval: true, approval_tool: Some("Bash".into()), ..worker("w2") },
            WorkerRecord { id: "w3".into(), status: WorkerStatus::WaitingAnswer, pending_question: Some(PendingQuestion { question: "Which branch?".into(), options: vec![], asked_at: 1 }), ..worker("w3") },
            WorkerRecord { id: "w4".into(), status: WorkerStatus::Running, worktree: Some(WorkerWorktree { repo_root: "r".into(), path: "p".into(), branch: "wt-a".into(), base_branch: Some("main".into()), base_commit: "abc".into(), merged: true, cleaned: false }), ..worker("w4") },
            WorkerRecord { id: "w5".into(), status: WorkerStatus::Running, worktree: Some(WorkerWorktree { repo_root: "r".into(), path: "p".into(), branch: "wt-b".into(), base_branch: None, base_commit: "abc".into(), merged: false, cleaned: false }), ..worker("w5") },
        ];
        let model = build_sidebar_group_model(&s, &workers, &[], &[], &[], Some("w2"), false).unwrap();
        assert_eq!(model.header_label, "Workers (5/5)");
        assert_eq!(model.counts.total, 5);
        assert_eq!(model.counts.active, 5);
        assert_eq!(model.counts.working, 4);
        assert_eq!(model.counts.approval, 1);
        assert_eq!(model.counts.ask, 1);
        assert_eq!(model.counts.stalled, 1);
        assert!(!model.collapsed);
        assert!(model.rows.iter().find(|r| r.worker_id == "w2").unwrap().is_active_row);
        assert!(model.rows.iter().find(|r| r.worker_id == "w2").unwrap().needs_approval);
        assert_eq!(model.rows.iter().find(|r| r.worker_id == "w2").unwrap().badge.as_ref().unwrap().label, "Approve");
        assert_eq!(model.rows.iter().find(|r| r.worker_id == "w3").unwrap().badge.as_ref().unwrap().tooltip, "Which branch?");
        assert_eq!(model.rows.iter().find(|r| r.worker_id == "w1").unwrap().badge.as_ref().unwrap().label, "Stall");
        assert_eq!(model.rows.iter().find(|r| r.worker_id == "w4").unwrap().badge.as_ref().unwrap().label, "Merged");
        assert_eq!(model.rows.iter().find(|r| r.worker_id == "w5").unwrap().badge.as_ref().unwrap().label, "WT");

        let collapsed = build_sidebar_group_model(&s, &workers, &[], &[], &[], None, true).unwrap();
        assert!(collapsed.collapsed);
        assert_eq!(collapsed.header_label, "Workers (5/5)");

        // Gate-only group still renders when there are no workers.
        let gate_tasks = vec![OrchTask {
            requires_gate: true,
            status: TaskStatus::WaitingGate,
            ..task("t1", "r1", TaskStatus::WaitingGate, 1)
        }];
        let model = build_sidebar_group_model(&s, &[], &[], &gate_tasks, &[], None, false).unwrap();
        assert_eq!(model.header_label, "Workers (0)");
        assert_eq!(model.group_badge.unwrap().label, "Gate (1)");

        // Breaker takes precedence over gate badge.
        let breakers = vec![CircuitBreakerSnapshot { parent_session_id: "conv-1".into(), failures: 3, open: true }];
        let model = build_sidebar_group_model(&s, &[], &[], &gate_tasks, &breakers, None, false).unwrap();
        assert_eq!(model.group_badge.unwrap().label, "Paused");
        assert!(model.breaker_open);

        assert!(build_sidebar_group_model(&s, &[], &[], &[], &[], None, false).is_none());
    }

    #[test]
    fn banner_precedence_and_payloads_match_old() {
        let s = session();
        let workers = vec![
            WorkerRecord { id: "w1".into(), status: WorkerStatus::Running, waiting_approval: true, approval_tool: Some("Bash".into()), ..worker("w1") },
        ];
        let gate_tasks = vec![OrchTask {
            id: "t1".into(),
            title: "Deploy".into(),
            description: "prod".into(),
            requires_gate: true,
            status: TaskStatus::WaitingGate,
            ..task("t1", "r1", TaskStatus::WaitingGate, 1)
        }];
        let notice = ParentNoticeSnapshot {
            parent_session_id: "conv-1".into(),
            formatted_prompt: "prompt".into(),
            items: vec![WakeItem {
                worker_id: "w1".into(),
                worker_title: "Lint".into(),
                agent: "pi".into(),
                kind: WakeKind::Done,
                status: WorkerStatus::Completed,
                text: "ok".into(),
                options: vec![],
                artifacts: vec![],
                created_at: 1,
            }],
        };
        let breaker = CircuitBreakerSnapshot { parent_session_id: "conv-1".into(), failures: 3, open: true };

        let b = build_banner_model(&s, &workers, &gate_tasks, std::slice::from_ref(&notice), std::slice::from_ref(&breaker), false).unwrap();
        assert_eq!(b.mode, BannerMode::Breaker);
        assert_eq!(b.text, "Worker circuit breaker open (3 consecutive failures)");
        assert_eq!(b.primary_label, "Reset breaker");
        assert_eq!(b.secondary_label, Some("Summary"));
        assert_eq!(b.parent_session_id.as_deref(), Some("conv-1"));

        let b = build_banner_model(&s, &workers, &gate_tasks, std::slice::from_ref(&notice), &[], false).unwrap();
        assert_eq!(b.mode, BannerMode::Gate);
        assert_eq!(b.text, "Decision gate waiting: Deploy");
        assert_eq!(b.tooltip, "prod");
        assert_eq!(b.primary_label, "Review in summary");
        assert_eq!(b.secondary_label, None);

        let b = build_banner_model(&s, &workers, &[], std::slice::from_ref(&notice), &[], false).unwrap();
        assert_eq!(b.mode, BannerMode::Notice);
        assert_eq!(b.text, "Worker \"Lint\" finished");
        assert_eq!(b.tooltip, "prompt");
        assert_eq!(b.primary_label, "Send result to chat");
        assert_eq!(b.secondary_label, Some("Dismiss"));
        assert_eq!(b.formatted_prompt.as_deref(), Some("prompt"));

        let b = build_banner_model(&s, &workers, &[], &[], &[], false).unwrap();
        assert_eq!(b.mode, BannerMode::Approval);
        assert_eq!(b.text, "Worker waiting for approval: Audit auth (Bash)");
        assert_eq!(b.primary_label, "Open worker");
        assert_eq!(b.worker_id.as_deref(), Some("w1"));

        assert!(build_banner_model(&s, &workers, &[], &[], &[], true).is_none());
        assert!(build_banner_model(&s, &[], &[], &[], &[], false).is_none());
    }

    #[test]
    fn summary_model_metrics_dag_and_worker_cards() {
        let w = WorkerRecord {
            id: "w1".into(),
            status: WorkerStatus::Failed,
            started_at: 1000,
            finished_at: Some(7000),
            duration_ms: 5000,
            summary: Some("boom".into()),
            task_id: Some("t1".into()),
            usage: WorkerUsage { input_tokens: 1000, output_tokens: 500, total_cost_usd: 0.02, ..Default::default() },
            worktree: Some(WorkerWorktree { repo_root: "r".into(), path: "p".into(), branch: "wt".into(), base_branch: Some("main".into()), base_commit: "abc".into(), merged: false, cleaned: false }),
            ..worker("w1")
        };
        let runs = vec![run("r1", RunStatus::Active, 10)];
        let tasks = vec![
            OrchTask {
                deps: vec!["t0".into()],
                requires_gate: true,
                gate_note: Some("looks good".into()),
                worker_id: Some("w1".into()),
                status: TaskStatus::WaitingGate,
                title: "Gate task".into(),
                ..task("t1", "r1", TaskStatus::WaitingGate, 10)
            },
            OrchTask { title: "Base".into(), ..task("t0", "r1", TaskStatus::Completed, 5) },
        ];
        let mut ui = WorkerUiState::default();
        ui.set_busy("merge", "w1");
        let model = build_summary_model("Main", &[w], &runs, &tasks, None, &ui, 7000);
        assert_eq!(model.title, "Workers Summary — Main");
        assert_eq!(model.header_meta, "1 worker · 1 failed · elapsed 6.0s · 1.0K in / 500 out");
        assert_eq!(model.metrics[0].label, "Workers");
        assert_eq!(model.metrics[0].value, "0/1");
        assert_eq!(model.metrics[1].value, "1.5K");
        assert_eq!(model.metrics[1].sub, "1.0K in · 500 out");
        assert_eq!(model.metrics[2].value, "6.0s");
        assert_eq!(model.metrics[3].label, "Cost");
        assert_eq!(model.metrics[3].value, "$0.02");
        let dag = model.dag.unwrap();
        assert_eq!(dag.heading, "Task DAG & Decision Gates");
        let group = &dag.groups[0];
        assert_eq!(group.title, "Ship");
        assert_eq!(group.pill, "1/2 · active");
        let row = group.tasks.iter().find(|t| t.task_id == "t1").unwrap();
        assert_eq!(row.meta_text, "t1 · deps: Base · note: looks good");
        assert!(row.requires_gate && row.can_decide_gate && row.can_open_worker);
        let card = &model.workers[0];
        assert_eq!(card.status_label, "Failed");
        assert_eq!(card.worktree_pill.as_deref(), Some("wt"));
        assert_eq!(card.meta_line, "pi · 5.0s · 1.0K in / 500 out · task: t1");
        assert_eq!(card.detail_text.as_deref(), Some("boom"));
        assert!(card.detail_is_error);
        assert!(card.actions.can_resume && card.actions.resume_label == "Resume");
        assert!(card.actions.has_worktree_actions);
        assert!(card.actions.can_merge);
        assert_eq!(card.actions.merge_label, "Merging…");
        assert!(card.actions.merge_busy);
        assert!(card.actions.can_clean);
        assert!(card.actions.clean_label == "Clean");
        assert!(card.actions.can_open_path);

        let empty = build_summary_model("Main", &[], &[], &[], None, &WorkerUiState::default(), 0);
        assert_eq!(empty.empty_message.as_deref(), Some("No workers spawned for this session yet."));
        assert!(empty.dag.is_none());
        assert!(!empty.show_stop_all);
    }

    #[test]
    fn feedback_and_diff_drawer_semantics() {
        let worker = WorkerRecord { worktree: Some(WorkerWorktree { repo_root: "r".into(), path: "p".into(), branch: "wt".into(), base_branch: None, base_commit: "abc".into(), merged: false, cleaned: false }), ..worker("w1") };
        let mut ui = WorkerUiState::default();
        ui.open_diffs.insert("w1".into());
        let card = build_worker_card(&worker, &ui, 100);
        let drawer = card.diff.unwrap();
        assert_eq!(drawer.snapshot, None);
        assert_eq!(drawer.stat_text, "");
        assert_eq!(drawer.code, "");
        assert_eq!(card.actions.diff_label, "Hide Diff");

        ui.loading_diffs.insert("w1".into());
        assert_eq!(build_worker_card(&worker, &ui, 100).actions.diff_label, "Loading…");
        ui.diffs.insert("w1".into(), WorktreeDiffSnapshot {
            worker_id: "w1".into(),
            branch: "wt".into(),
            worktree_path: "p".into(),
            repo_root: "r".into(),
            base_commit: "abc".into(),
            changed_files: vec!["a.rs".into(), "b.rs".into()],
            stat: "2 files".into(),
            diff: "diff --git".into(),
            truncated: false,
            has_uncommitted: true,
            commit_count: 1,
            merged: false,
            cleaned: false,
        });
        let drawer = build_worker_card(&worker, &ui, 100).diff.unwrap();
        assert_eq!(drawer.stat_text, "2 files · 1 commit · uncommitted changes");
        assert_eq!(drawer.files, vec!["a.rs", "b.rs"]);
        assert_eq!(drawer.code, "diff --git");

        ui.feedback.insert("w1".into(), WorkerPanelFeedback {
            kind: FeedbackKind::Warn,
            text: "conflict".into(),
            conflicts: vec!["a.rs".into()],
            needs_force_clean: true,
        });
        let card = build_worker_card(&worker, &ui, 100);
        let fb = card.feedback.unwrap();
        assert_eq!(fb.kind.key(), "warn");
        assert_eq!(fb.conflicts, vec!["a.rs"]);
        assert!(fb.needs_force_clean);
    }

    #[test]
    fn host_event_parsing_handles_worker_notice_breaker_and_tasks() {
        let w = worker("w_evt");
        let worker_value = serde_json::to_value(&w).unwrap();
        let event = HostEvent::OrchWorkerChanged {
            change: OrchWorkerChange::WorkerUpdated,
            worker: worker_value,
        };
        match parse_host_event(&event).unwrap() {
            OrchestrationHostUpdate::WorkerChanged { change, worker } => {
                assert_eq!(change, OrchWorkerChange::WorkerUpdated);
                assert_eq!(worker.id, "w_evt");
            }
            _ => panic!("expected worker"),
        }

        let wake = WakeItem {
            worker_id: "w1".into(),
            worker_title: "Lint".into(),
            agent: "pi".into(),
            kind: WakeKind::Done,
            status: WorkerStatus::Completed,
            text: "ok".into(),
            options: vec![],
            artifacts: vec![],
            created_at: 1,
        };
        let event = HostEvent::OrchParentNotice(ParentNoticePayload {
            parent_session_id: "conv-1".into(),
            items: vec![serde_json::to_value(&wake).unwrap(), json!({"bad": true})],
            formatted_prompt: "prompt".into(),
        });
        match parse_host_event(&event).unwrap() {
            OrchestrationHostUpdate::ParentNotice(notice) => {
                assert_eq!(notice.items.len(), 1);
                assert_eq!(notice.items[0].worker_title, "Lint");
            }
            _ => panic!("expected notice"),
        }
        let event = HostEvent::OrchCircuitBreaker(CircuitBreakerPayload {
            parent_session_id: "conv-1".into(),
            failures: 2,
            open: false,
        });
        match parse_host_event(&event).unwrap() {
            OrchestrationHostUpdate::CircuitBreaker(b) => {
                assert!(breaker_should_store(&b));
                assert_eq!(b.failures, 2);
            }
            _ => panic!("expected breaker"),
        }
        let reset = CircuitBreakerSnapshot { parent_session_id: "conv-1".into(), failures: 0, open: false };
        assert!(!breaker_should_store(&reset));
        let event = HostEvent::OrchTasksChanged(TasksChangedPayload {
            parent_session_id: "conv-1".into(),
            run_id: "r1".into(),
        });
        assert!(matches!(parse_host_event(&event), Some(OrchestrationHostUpdate::TasksChanged(_))));
        assert!(parse_host_event(&HostEvent::CloseRequested).is_none());

        // keep helper imports honest
        let merge = WorktreeMergeResult {
            merged: false,
            strategy: "conflict-aborted".into(),
            message: "conflict".into(),
            conflicts: vec!["a.rs".into()],
            worker: w,
        };
        assert_eq!(merge.strategy, "conflict-aborted");
        let _ = make_worker(merge.worker);
        let wt = WorkerWorktree { repo_root: "r".into(), path: "p".into(), branch: "b".into(), base_branch: None, base_commit: "c".into(), merged: false, cleaned: false };
        assert_eq!(worktree_branch(&wt), "b");
    }

    #[test]
    fn orphan_tasks_render_under_task_run_and_worker_presence_controls_open() {
        let tasks = vec![
            OrchTask { status: TaskStatus::Running, ..task("t1", "orphan", TaskStatus::Running, 1) },
            OrchTask { status: TaskStatus::Completed, worker_id: Some("missing".into()), ..task("t2", "orphan", TaskStatus::Completed, 2) },
        ];
        let workers = vec![worker("w1")];
        let dag = build_dag_section(&[], &tasks, &workers);
        assert_eq!(dag.groups.len(), 1);
        assert_eq!(dag.groups[0].title, "Task Run");
        assert_eq!(dag.groups[0].pill, "1/2 · active");
        assert!(!dag.groups[0].tasks[0].can_open_worker);
        assert_eq!(dag.groups[0].tasks[0].meta_text, "t1");
    }

    #[test]
    fn project_orphan_workers_render_below_sessions_after_owned_groups() {
        let s = OrchestrationSession::new("tab-1", Some("conv-1"));
        let other = OrchestrationSession::new("tab-2", Some("conv-2"));
        let owned = WorkerRecord { id: "w1".into(), parent_session_id: "conv-1".into(), ..worker("w1") };
        let orphan_sub = WorkerRecord { id: "w2".into(), parent_session_id: "gone".into(), cwd: "C:\\repo\\sub".into(), created_at: 20, ..worker("w2") };
        let orphan_other_project = WorkerRecord { id: "w3".into(), parent_session_id: "gone".into(), cwd: "C:\\other".into(), ..worker("w3") };
        let orphan_worktree = WorkerRecord {
            id: "w4".into(), parent_session_id: "gone".into(), cwd: "C:\\wt".into(), created_at: 30,
            worktree: Some(WorkerWorktree { repo_root: "C:\\repo".into(), path: "C:\\wt".into(), branch: "wt".into(), base_branch: None, base_commit: "c".into(), merged: false, cleaned: false }),
            ..worker("w4")
        };
        let all = vec![owned, orphan_sub, orphan_other_project, orphan_worktree];
        let sessions = vec![s.clone(), other];
        let orphans = orphan_workers_for_project(&all, &sessions, "C:\\repo");
        assert_eq!(orphans.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(), ["w2", "w4"]);
        let orphan_model = build_orphan_group_model("p1", &orphans, None, false).unwrap();
        assert_eq!(orphan_model.session_id, "project:p1");
        assert_eq!(orphan_model.header_label, "Workers (2/2)");
        assert_eq!(orphan_model.rows.iter().map(|r| r.worker_id.as_str()).collect::<Vec<_>>(), ["w2", "w4"]);
        let owned_model = build_sidebar_group_model(&s, &all, &[], &[], &[], None, false).unwrap();
        assert_eq!(owned_model.rows.iter().map(|r| r.worker_id.as_str()).collect::<Vec<_>>(), ["w1"]);
    }
    #[test]
    fn bot_dispatched_workers_stay_out_of_project_sidebar_groups() {
        let s = OrchestrationSession::new("tab-1", Some("conv-1"));
        let bot_item_worker = WorkerRecord {
            id: "w_bot_item".into(), parent_session_id: "conv-1".into(), cwd: "C:\\repo".into(),
            bot_item_id: Some("item-1".into()), ..worker("w_bot_item")
        };
        let bot_thread_worker = WorkerRecord {
            id: "w_bot_thread".into(), parent_session_id: "bsess_c52458686f97".into(), cwd: "C:\\repo".into(),
            ..worker("w_bot_thread")
        };
        let ordinary = WorkerRecord { id: "w_ordinary".into(), parent_session_id: "conv-1".into(), cwd: "C:\\repo".into(), ..worker("w_ordinary") };
        let ordinary_orphan = WorkerRecord { id: "w_orphan".into(), parent_session_id: "gone".into(), cwd: "C:\\repo\\sub".into(), created_at: 20, ..worker("w_orphan") };
        let all = vec![bot_item_worker, bot_thread_worker, ordinary, ordinary_orphan];
        let sessions = vec![s.clone()];
        let orphans = orphan_workers_for_project(&all, &sessions, "C:\\repo");
        assert_eq!(orphans.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(), ["w_orphan"]);
        let bot_only = vec![
            WorkerRecord { bot_item_id: Some("item-1".into()), ..worker("w_bot_only_item") },
            WorkerRecord { parent_session_id: "bsess_c52458686f97".into(), ..worker("w_bot_only_thread") },
        ];
        assert!(build_orphan_group_model("p1", &bot_only, None, false).is_none());
        let orphan_model = build_orphan_group_model("p1", &orphans, None, false).unwrap();
        assert_eq!(orphan_model.rows.iter().map(|r| r.worker_id.as_str()).collect::<Vec<_>>(), ["w_orphan"]);
        let session_model = build_sidebar_group_model(&s, &all, &[], &[], &[], None, false).unwrap();
        assert_eq!(session_model.rows.iter().map(|r| r.worker_id.as_str()).collect::<Vec<_>>(), ["w_ordinary"]);
    }
}
