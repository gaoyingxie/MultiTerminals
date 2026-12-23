//! Self-contained GPUI orchestration surfaces.
//!
//! The module owns the in-memory orchestration UI store (workers, notices,
//! circuit breakers, runs/tasks, overlay & per-worker transient state) and
//! renders the old 0.9.9 sidebar worker group, parent notice banner, worker
//! viewer overlay and Workers Summary overlay with Graphite theming.
//!
//! It deliberately does not reference `AppView`: shell integration renders the
//! methods below and either subscribes to [`OrchestrationUiEvent`] or drains
//! [`OrchestrationUi::take_actions`]. Backend work (git diff/merge/clean,
//! resume, stop, gate decisions, notice handoff) stays in the shell; this module
//! queues strongly typed [`OrchestrationUiAction`] values and exposes result
//! applicators so the UI feedback matches old `orch-summary.ts` exactly.

mod model;
mod view;

pub use model::*;

use std::collections::{BTreeMap, HashSet};

use gpui::{Context, EventEmitter};
use mt_core::events::HostEvent;
use mt_core::orchestration::{
    CircuitBreakerSnapshot, OrchRun, OrchTask, ParentNoticeSnapshot, WorkerRecord,
    WorktreeDiffSnapshot, WorktreeMergeResult,
};
use mt_gpui_theme::GraphiteTheme;

/// Strongly typed shell actions emitted by user interactions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrchestrationUiAction {
    /// Clicking a worker row (sidebar or summary card): open the worker overlay
    /// and attach a chat viewer. Use [`OrchestrationUi::chat_target`] for the
    /// launch details.
    OpenWorker { worker_id: String },
    CloseWorker,
    OpenSummary { session_id: String },
    CloseSummary,
    OpenWorktreePath { worker_id: String, path: String },
    StopWorker { worker_id: String },
    /// One per distinct active backend parent session id (old `StopAll` loop).
    StopAll { parent_session_id: String },
    ResumeWorker { worker_id: String },
    ResetCircuitBreaker { parent_session_id: String },
    DecideGate {
        task_id: String,
        approved: bool,
        note: Option<String>,
    },
    WorktreeDiff { worker_id: String },
    WorktreeMerge { worker_id: String },
    WorktreeClean { worker_id: String, force: bool },
    SendResultToChat {
        parent_session_id: String,
        formatted_prompt: String,
    },
    CloseGroup { worker_ids: Vec<String>, session_id: String },
    DismissNotices { parent_session_id: String },
    Refresh,
    /// Escape / cancel: dismiss a pending confirmation, otherwise close the top
    /// overlay (worker first so the summary underneath returns, like old Esc).
    Cancel,
}

/// Event emitted by the entity for shells that prefer `cx.subscribe_in`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrchestrationUiEvent {
    Action(OrchestrationUiAction),
}

/// GPUI model/controller for orchestration surfaces.
#[derive(Default)]
pub struct OrchestrationUi {
    pub(crate) workers: BTreeMap<String, WorkerRecord>,
    pub(crate) notices: BTreeMap<String, ParentNoticeSnapshot>,
    pub(crate) breakers: BTreeMap<String, CircuitBreakerSnapshot>,
    pub(crate) runs: BTreeMap<String, OrchRun>,
    pub(crate) tasks: BTreeMap<String, OrchTask>,
    pub(crate) active_worker_id: Option<String>,
    pub(crate) summary_session_id: Option<String>,
    pub(crate) collapsed_groups: HashSet<String>,
    pub(crate) dismissed_workers: HashSet<String>,
    pub(crate) worker_ui: WorkerUiState,
    pub(crate) action_queue: Vec<OrchestrationUiAction>,
}

impl EventEmitter<OrchestrationUiEvent> for OrchestrationUi {}

impl OrchestrationUi {
    /// Construct an empty store. Call [`OrchestrationUi::sync`] once after the
    /// window is built (or on every `HostNotice::OrchRefresh`) to load the
    /// initial backend snapshot.
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self::default()
    }

    // ------------------------------------------------------------ accessors

    pub fn workers(&self) -> Vec<WorkerRecord> { self.workers.values().cloned().collect() }
    pub fn worker(&self, worker_id: &str) -> Option<&WorkerRecord> { self.workers.get(worker_id) }
    pub fn notices(&self) -> Vec<ParentNoticeSnapshot> { self.notices.values().cloned().collect() }
    pub fn breakers(&self) -> Vec<CircuitBreakerSnapshot> { self.breakers.values().cloned().collect() }
    pub fn runs(&self) -> Vec<OrchRun> { self.runs.values().cloned().collect() }
    pub fn tasks(&self) -> Vec<OrchTask> { self.tasks.values().cloned().collect() }
    pub fn active_worker_id(&self) -> Option<&str> { self.active_worker_id.as_deref() }
    pub fn summary_session_id(&self) -> Option<&str> { self.summary_session_id.as_deref() }
    pub fn worker_ui_state(&self) -> &WorkerUiState { &self.worker_ui }
    pub fn overlay_open(&self) -> bool { self.active_worker_id.is_some() || self.summary_session_id.is_some() }
    /// Clear the open worker/summary overlay without emitting actions (navigation).
    pub fn clear_overlay(&mut self) { self.active_worker_id = None; self.summary_session_id = None; }
    pub fn is_group_collapsed(&self, session_id: &str) -> bool { self.collapsed_groups.contains(session_id) }
    /// Launch details for opening a worker's chat viewer in the shell.
    pub fn chat_target(&self, worker_id: &str) -> Option<WorkerChatTarget> { self.workers.get(worker_id).map(WorkerChatTarget::from_worker) }
    pub fn pending_actions(&self) -> &[OrchestrationUiAction] { &self.action_queue }
    pub fn take_actions(&mut self) -> Vec<OrchestrationUiAction> { std::mem::take(&mut self.action_queue) }
    pub fn push_action(&mut self, action: OrchestrationUiAction) { self.action_queue.push(action); }
    // ------------------------------------------------------- backend sync
    /// Replace the store from the process-wide `mt-core` orchestration snapshots. Safe before the orchestration service is initialized (empty snapshots are returned and the UI simply renders nothing).
    pub fn sync_from_backend(&mut self) {
        self.apply_workers_snapshot(mt_core::orchestration::list_workers(None));
        self.apply_notices_snapshot(mt_core::orchestration::list_notices());
        self.apply_breakers_snapshot(mt_core::orchestration::list_circuit_breakers());
        self.apply_runs_tasks(mt_core::orchestration::list_runs(None), mt_core::orchestration::list_tasks(None, None, false));
    }
    /// Initial load / `HostNotice::OrchRefresh` entry point.
    pub fn sync(&mut self, cx: &mut Context<Self>) { self.sync_from_backend(); cx.notify(); }
    pub fn refresh_runs_tasks_from_backend(&mut self) {
        self.apply_runs_tasks(mt_core::orchestration::list_runs(None), mt_core::orchestration::list_tasks(None, None, false));
    }
    pub fn apply_workers_snapshot(&mut self, workers: Vec<WorkerRecord>) {
        self.workers.clear();
        for worker in workers { if !self.dismissed_workers.contains(&worker.id) { self.workers.insert(worker.id.clone(), worker); } }
        if self.active_worker_id.as_ref().is_some_and(|id| !self.workers.contains_key(id)) { self.active_worker_id = None; }
    }
    pub fn apply_notices_snapshot(&mut self, notices: Vec<ParentNoticeSnapshot>) {
        self.notices.clear();
        for notice in notices { if !notice.items.is_empty() { self.notices.insert(notice.parent_session_id.clone(), notice); } }
    }
    pub fn apply_breakers_snapshot(&mut self, breakers: Vec<CircuitBreakerSnapshot>) {
        self.breakers.clear();
        for breaker in breakers { if breaker_should_store(&breaker) { self.breakers.insert(breaker.parent_session_id.clone(), breaker); } }
    }
    pub fn apply_runs_tasks(&mut self, runs: Vec<OrchRun>, tasks: Vec<OrchTask>) {
        self.runs.clear();
        for run in runs { self.runs.insert(run.id.clone(), run); }
        self.tasks.clear();
        for task in tasks { self.tasks.insert(task.id.clone(), task); }
    }

    // ------------------------------------------------------ host events

    /// Feed one typed host event. Returns true when the orchestration UI state
    /// changed (the shell should `cx.notify()`).
    pub fn apply_host_event(&mut self, event: &HostEvent) -> bool {
        let Some(update) = parse_host_event(event) else {
            return false;
        };
        self.apply_host_update(&update);
        true
    }

    /// Apply one already-parsed host update (used when it rides `AppMessage`).
    pub fn apply_host_update(&mut self, update: &OrchestrationHostUpdate) {
        match update {
            OrchestrationHostUpdate::WorkerChanged { worker, .. } => {
                self.apply_worker_changed((**worker).clone());
            }
            OrchestrationHostUpdate::ParentNotice(notice) => {
                self.apply_parent_notice(notice.clone());
            }
            OrchestrationHostUpdate::CircuitBreaker(breaker) => {
                self.apply_circuit_breaker(breaker.clone());
            }
            OrchestrationHostUpdate::TasksChanged(_) => {
                // Old onOrchTasksChanged refreshed runs/tasks before render.
                self.refresh_runs_tasks_from_backend();
            }
        }
    }

    pub fn apply_worker_changed(&mut self, worker: WorkerRecord) {
        if !self.dismissed_workers.contains(&worker.id) { self.workers.insert(worker.id.clone(), worker); }
    }

    pub fn apply_parent_notice(&mut self, notice: ParentNoticeSnapshot) {
        if notice.items.is_empty() {
            self.notices.remove(&notice.parent_session_id);
        } else {
            self.notices
                .insert(notice.parent_session_id.clone(), notice);
        }
    }

    pub fn apply_circuit_breaker(&mut self, breaker: CircuitBreakerSnapshot) {
        if breaker_should_store(&breaker) {
            self.breakers
                .insert(breaker.parent_session_id.clone(), breaker);
        } else {
            self.breakers.remove(&breaker.parent_session_id);
        }
    }

    // ---------------------------------------------------- action results

    pub fn apply_stop_result(&mut self, result: Result<WorkerRecord, String>) {
        if let Ok(worker) = result {
            self.apply_worker_changed(worker);
        }
    }

    pub fn apply_stop_all_result(&mut self, stopped: Vec<WorkerRecord>) {
        for worker in stopped {
            self.apply_worker_changed(worker);
        }
    }

    /// Apply old `runResume` feedback (`Resuming…` busy cleared on completion).
    pub fn apply_resume_result(
        &mut self,
        worker_id: &str,
        result: Result<WorkerRecord, String>,
    ) {
        self.worker_ui.clear_busy("resume", worker_id);
        match result {
            Ok(worker) => {
                self.apply_worker_changed(worker);
                self.worker_ui.feedback.insert(
                    worker_id.to_string(),
                    WorkerPanelFeedback {
                        kind: FeedbackKind::Ok,
                        text: "Worker resumed with original session id.".to_string(),
                        conflicts: Vec::new(),
                        needs_force_clean: false,
                    },
                );
            }
            Err(error) => {
                self.worker_ui.feedback.insert(
                    worker_id.to_string(),
                    WorkerPanelFeedback {
                        kind: FeedbackKind::Error,
                        text: error,
                        conflicts: Vec::new(),
                        needs_force_clean: false,
                    },
                );
            }
        }
    }

    /// Apply old `loadDiff` result.
    pub fn apply_diff_result(
        &mut self,
        worker_id: &str,
        result: Result<WorktreeDiffSnapshot, String>,
    ) {
        self.worker_ui.loading_diffs.remove(worker_id);
        match result {
            Ok(snapshot) => {
                self.worker_ui.diffs.insert(worker_id.to_string(), snapshot);
            }
            Err(error) => {
                self.worker_ui.feedback.insert(
                    worker_id.to_string(),
                    WorkerPanelFeedback {
                        kind: FeedbackKind::Error,
                        text: format!("Failed to load diff: {error}"),
                        conflicts: Vec::new(),
                        needs_force_clean: false,
                    },
                );
                self.worker_ui.open_diffs.remove(worker_id);
            }
        }
    }

    /// Apply old `runMerge` result (conflicts / dirty repo warnings).
    pub fn apply_merge_result(
        &mut self,
        worker_id: &str,
        result: Result<WorktreeMergeResult, String>,
    ) {
        self.worker_ui.clear_busy("merge", worker_id);
        match result {
            Ok(merge) => {
                self.apply_worker_changed(merge.worker);
                let feedback = if merge.merged {
                    WorkerPanelFeedback {
                        kind: FeedbackKind::Ok,
                        text: merge.message,
                        conflicts: Vec::new(),
                        needs_force_clean: false,
                    }
                } else if merge.strategy == "conflict-aborted" {
                    WorkerPanelFeedback {
                        kind: FeedbackKind::Warn,
                        text: merge.message,
                        conflicts: merge.conflicts,
                        needs_force_clean: false,
                    }
                } else {
                    WorkerPanelFeedback {
                        kind: FeedbackKind::Warn,
                        text: merge.message,
                        conflicts: Vec::new(),
                        needs_force_clean: false,
                    }
                };
                self.worker_ui.feedback.insert(worker_id.to_string(), feedback);
            }
            Err(error) => {
                self.worker_ui.feedback.insert(
                    worker_id.to_string(),
                    WorkerPanelFeedback {
                        kind: FeedbackKind::Error,
                        text: error,
                        conflicts: Vec::new(),
                        needs_force_clean: false,
                    },
                );
            }
        }
    }

    /// Apply old `runClean` result, including the unmerged force-clean prompt.
    pub fn apply_clean_result(
        &mut self,
        worker_id: &str,
        force: bool,
        result: Result<WorkerRecord, String>,
    ) {
        self.worker_ui.clear_busy("clean", worker_id);
        match result {
            Ok(worker) => {
                self.apply_worker_changed(worker);
                self.worker_ui.open_diffs.remove(worker_id);
                self.worker_ui.diffs.remove(worker_id);
                self.worker_ui.feedback.insert(
                    worker_id.to_string(),
                    WorkerPanelFeedback {
                        kind: FeedbackKind::Ok,
                        text: "Worktree and temporary branch cleaned.".to_string(),
                        conflicts: Vec::new(),
                        needs_force_clean: false,
                    },
                );
            }
            Err(message) => {
                // The backend message says "has not been merged yet"; old
                // `includes('not merged')` missed it, which left Clean with no
                // force-clean confirmation path. Accept both wordings.
                if !force
                    && (message.contains("not merged") || message.contains("not been merged"))
                {
                    self.worker_ui.feedback.insert(
                        worker_id.to_string(),
                        WorkerPanelFeedback {
                            kind: FeedbackKind::Warn,
                            text: "Worktree has unmerged changes. Confirm to discard and remove it."
                                .to_string(),
                            conflicts: Vec::new(),
                            needs_force_clean: true,
                        },
                    );
                } else {
                    self.worker_ui.feedback.insert(
                        worker_id.to_string(),
                        WorkerPanelFeedback {
                            kind: FeedbackKind::Error,
                            text: message,
                            conflicts: Vec::new(),
                            needs_force_clean: false,
                        },
                    );
                }
            }
        }
    }

    pub fn apply_gate_result(&mut self, result: Result<OrchTask, String>) {
        if let Ok(task) = result {
            self.tasks.insert(task.id.clone(), task);
        }
    }

    pub fn apply_breaker_reset(&mut self, parent_session_id: &str, changed: bool) {
        let _ = changed;
        self.breakers.remove(parent_session_id);
    }

    /// Old `sendOrchBannerNotice` deletes the local notice only after the
    /// handoff succeeds and then dismisses the backend queue: the shell should
    /// call `mt_core::orchestration::dismiss_notices(parent_session_id)` and
    /// then this method (or just this method when the backend dismiss failed).
    pub fn confirm_notice_sent(&mut self, parent_session_id: &str) {
        self.notices.remove(parent_session_id);
    }

    // ------------------------------------------------ click/request methods

    pub fn request_open_worker(&mut self, worker_id: &str) -> Option<OrchestrationUiAction> {
        if !self.workers.contains_key(worker_id) {
            return None;
        }
        self.active_worker_id = Some(worker_id.to_string());
        Some(OrchestrationUiAction::OpenWorker {
            worker_id: worker_id.to_string(),
        })
    }

    pub fn request_close_worker(&mut self) -> Option<OrchestrationUiAction> {
        self.active_worker_id.take().map(|_| OrchestrationUiAction::CloseWorker)
    }

    pub fn request_open_summary(&mut self, session_id: &str) -> OrchestrationUiAction {
        self.summary_session_id = Some(session_id.to_string());
        OrchestrationUiAction::OpenSummary {
            session_id: session_id.to_string(),
        }
    }

    pub fn request_close_summary(&mut self) -> Option<OrchestrationUiAction> {
        self.summary_session_id
            .take()
            .map(|_| OrchestrationUiAction::CloseSummary)
    }

    pub fn request_toggle_group(&mut self, session_id: &str) -> bool {
        if self.collapsed_groups.remove(session_id) {
            false
        } else {
            self.collapsed_groups.insert(session_id.to_string());
            true
        }
    }

    pub fn request_stop_worker(&mut self, worker_id: &str) -> OrchestrationUiAction {
        OrchestrationUiAction::StopWorker {
            worker_id: worker_id.to_string(),
        }
    }

    /// Expand old `stopAllWorkersForSession`: one `StopAll` per distinct active
    /// backend parent id under the session (both row id and conversation id).
    pub fn request_stop_all(
        &mut self,
        session: &OrchestrationSession,
    ) -> Vec<OrchestrationUiAction> {
        let all: Vec<WorkerRecord> = self.workers.values().cloned().collect();
        active_parent_ids_for_session(&all, session)
            .into_iter()
            .map(|parent_session_id| OrchestrationUiAction::StopAll { parent_session_id })
            .collect()
    }

    pub fn request_resume(&mut self, worker_id: &str) -> OrchestrationUiAction {
        self.worker_ui.feedback.remove(worker_id);
        self.worker_ui.set_busy("resume", worker_id);
        OrchestrationUiAction::ResumeWorker {
            worker_id: worker_id.to_string(),
        }
    }

    /// Old `toggleDiff`: closing only hides; opening always reloads.
    pub fn request_diff_toggle(&mut self, worker_id: &str) -> Option<OrchestrationUiAction> {
        if self.worker_ui.open_diffs.remove(worker_id) {
            return None;
        }
        self.worker_ui.open_diffs.insert(worker_id.to_string());
        self.worker_ui.loading_diffs.insert(worker_id.to_string());
        Some(OrchestrationUiAction::WorktreeDiff {
            worker_id: worker_id.to_string(),
        })
    }

    /// Diff drawer `Refresh` button (old `loadDiff` keeps the drawer open).
    pub fn request_diff_refresh(&mut self, worker_id: &str) -> OrchestrationUiAction {
        self.worker_ui.loading_diffs.insert(worker_id.to_string());
        OrchestrationUiAction::WorktreeDiff {
            worker_id: worker_id.to_string(),
        }
    }

    pub fn request_merge(&mut self, worker_id: &str) -> OrchestrationUiAction {
        self.worker_ui.set_busy("merge", worker_id);
        OrchestrationUiAction::WorktreeMerge {
            worker_id: worker_id.to_string(),
        }
    }

    pub fn request_clean(
        &mut self,
        worker_id: &str,
        force: bool,
    ) -> OrchestrationUiAction {
        self.worker_ui.set_busy("clean", worker_id);
        OrchestrationUiAction::WorktreeClean {
            worker_id: worker_id.to_string(),
            force,
        }
    }

    pub fn request_open_worktree_path(
        &mut self,
        worker_id: &str,
    ) -> Option<OrchestrationUiAction> {
        let worker = self.workers.get(worker_id)?;
        let path = live_worktree_path(worker)?;
        Some(OrchestrationUiAction::OpenWorktreePath {
            worker_id: worker_id.to_string(),
            path,
        })
    }

    pub fn request_gate_decision(
        &mut self,
        task_id: &str,
        approved: bool,
        note: Option<String>,
    ) -> OrchestrationUiAction {
        OrchestrationUiAction::DecideGate {
            task_id: task_id.to_string(),
            approved,
            note,
        }
    }

    pub fn request_breaker_reset(&mut self, parent_session_id: &str) -> OrchestrationUiAction {
        OrchestrationUiAction::ResetCircuitBreaker {
            parent_session_id: parent_session_id.to_string(),
        }
    }

    /// Banner "Send result to chat": the shell writes `formatted_prompt` and
    /// calls [`OrchestrationUi::confirm_notice_sent`] after success.
    pub fn request_send_notice(
        &mut self,
        parent_session_id: &str,
    ) -> Option<OrchestrationUiAction> {
        let notice = self.notices.get(parent_session_id)?;
        Some(OrchestrationUiAction::SendResultToChat {
            parent_session_id: notice.parent_session_id.clone(),
            formatted_prompt: notice.formatted_prompt.clone(),
        })
    }

    /// Banner "Dismiss": old removes the local notice immediately and dismisses
    /// the backend queue asynchronously.
    pub fn request_dismiss_notice(
        &mut self,
        parent_session_id: &str,
    ) -> OrchestrationUiAction {
        self.notices.remove(parent_session_id);
        OrchestrationUiAction::DismissNotices {
            parent_session_id: parent_session_id.to_string(),
        }
    }

    /// Escape/close: a pending force-clean confirmation is cancelled first;
    /// otherwise close the top overlay (worker, revealing summary underneath).
    pub fn request_cancel(&mut self) -> Option<OrchestrationUiAction> {
        let mut pending: Vec<String> = self
            .worker_ui
            .feedback
            .iter()
            .filter(|(_, feedback)| feedback.needs_force_clean)
            .map(|(worker_id, _)| worker_id.clone())
            .collect();
        pending.sort();
        let target = self
            .active_worker_id
            .clone()
            .filter(|id| pending.iter().any(|pending_id| pending_id == id))
            .or_else(|| pending.into_iter().next());
        if let Some(worker_id) = target {
            if let Some(feedback) = self.worker_ui.feedback.get_mut(&worker_id) {
                feedback.needs_force_clean = false;
            }
            return Some(OrchestrationUiAction::Cancel);
        }
        if let Some(action) = self.request_close_worker() {
            return Some(action);
        }
        if let Some(action) = self.request_close_summary() {
            return Some(action);
        }
        None
    }

    pub fn apply_close_group(&mut self, worker_ids: &[String], session_id: &str) {
        if self.active_worker_id.as_ref().is_some_and(|id| worker_ids.contains(id)) { self.active_worker_id = None; }
        if self.summary_session_id.as_deref() == Some(session_id) { self.summary_session_id = None; }
        for id in worker_ids { self.workers.remove(id); self.worker_ui.open_diffs.remove(id); self.worker_ui.diffs.remove(id); self.dismissed_workers.insert(id.clone()); }
    }

    /// Route an action-shaped click through local state transitions and return
    /// the outbound actions to queue. Used by the view click handlers and tests.
    pub fn perform_action(&mut self, action: &OrchestrationUiAction) -> Vec<OrchestrationUiAction> {
        match action {
            OrchestrationUiAction::OpenWorker { worker_id } => {
                self.request_open_worker(worker_id).into_iter().collect()
            }
            OrchestrationUiAction::CloseWorker => {
                self.request_close_worker().into_iter().collect()
            }
            OrchestrationUiAction::OpenSummary { session_id } => {
                vec![self.request_open_summary(session_id)]
            }
            OrchestrationUiAction::CloseSummary => {
                self.request_close_summary().into_iter().collect()
            }
            OrchestrationUiAction::OpenWorktreePath { worker_id, .. } => {
                self.request_open_worktree_path(worker_id)
                    .into_iter()
                    .collect()
            }
            OrchestrationUiAction::StopWorker { worker_id } => {
                vec![self.request_stop_worker(worker_id)]
            }
            OrchestrationUiAction::StopAll { .. } => vec![action.clone()],
            OrchestrationUiAction::ResumeWorker { worker_id } => {
                vec![self.request_resume(worker_id)]
            }
            OrchestrationUiAction::ResetCircuitBreaker { parent_session_id } => {
                vec![self.request_breaker_reset(parent_session_id)]
            }
            OrchestrationUiAction::DecideGate {
                task_id,
                approved,
                note,
            } => vec![self.request_gate_decision(task_id, *approved, note.clone())],
            OrchestrationUiAction::WorktreeDiff { worker_id } => {
                // Refresh semantics (the toggle path uses request_diff_toggle).
                vec![self.request_diff_refresh(worker_id)]
            }
            OrchestrationUiAction::WorktreeMerge { worker_id } => {
                vec![self.request_merge(worker_id)]
            }
            OrchestrationUiAction::WorktreeClean { worker_id, force } => {
                vec![self.request_clean(worker_id, *force)]
            }
            OrchestrationUiAction::SendResultToChat { .. } => vec![action.clone()],
            OrchestrationUiAction::DismissNotices { parent_session_id } => {
                vec![self.request_dismiss_notice(parent_session_id)]
            }
            OrchestrationUiAction::CloseGroup { worker_ids, session_id } => {
                self.apply_close_group(worker_ids, session_id);
                vec![action.clone()]
            }
            OrchestrationUiAction::Refresh => vec![OrchestrationUiAction::Refresh],
            OrchestrationUiAction::Cancel => self.request_cancel().into_iter().collect(),
        }
    }

    /// Queue actions and emit `OrchestrationUiEvent::Action` for subscribers.
    pub(crate) fn emit_actions(
        &mut self,
        actions: Vec<OrchestrationUiAction>,
        cx: &mut Context<Self>,
    ) {
        for action in actions {
            self.action_queue.push(action.clone());
            cx.emit(OrchestrationUiEvent::Action(action));
        }
        cx.notify();
    }

    /// View helper: perform a click request, queue+emit its outbound actions and
    /// notify GPUI. Public so the shell can trigger actions programmatically
    /// inside `orch.update(cx, |ui, cx| ui.fire_action(...))`.
    pub fn fire_action(
        &mut self,
        action: OrchestrationUiAction,
        cx: &mut Context<Self>,
    ) {
        let out = self.perform_action(&action);
        self.emit_actions(out, cx);
    }

    // --------------------------------------------------------- view entries

    /// Render the sidebar worker group under one session row. Returns `None`
    /// when there is nothing orchestration-related for that session.
    pub fn render_sidebar_group(
        &self,
        session: &OrchestrationSession,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        view::render_sidebar_group(self, session, theme, cx)
    }

    pub fn render_sidebar_orphans(&self, project_id: &str, workers: &[WorkerRecord], theme: &GraphiteTheme, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let sid = format!("project:{project_id}");
        let model = build_orphan_group_model(project_id, workers, self.active_worker_id(), self.is_group_collapsed(&sid))?;
        Some(view::render_sidebar_group_model(&model, theme, cx))
    }

    /// Render the parent/chat banner (absolute, old top offset). Returns `None`
    /// while an overlay is open or when no banner condition applies.
    pub fn render_banner(
        &self,
        session: &OrchestrationSession,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        view::render_banner(self, session, theme, cx)
    }

    /// Render the full-pane worker viewer overlay. `body` is the shell-owned
    /// chat viewer element; when omitted the overlay shows a complete worker
    /// detail page (metrics/task/summary/worktree actions) instead.
    pub fn render_worker_overlay(
        &self,
        theme: &GraphiteTheme,
        body: Option<gpui::AnyElement>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        view::render_worker_overlay(self, theme, body, cx)
    }

    /// Render the full-pane Workers Summary overlay for the open summary
    /// session. Hidden while a worker overlay is on top.
    pub fn render_summary_overlay(
        &self,
        session: &OrchestrationSession,
        session_label: &str,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        view::render_summary_overlay(self, session, session_label, theme, cx)
    }

    /// Render a standalone worker detail page (used by the worker overlay when
    /// no chat body is supplied, and by tests/shells that want a detail panel).
    pub fn render_worker_detail(
        &self,
        worker_id: &str,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        view::render_worker_detail_for(self, worker_id, theme, cx)
    }
}

#[cfg(test)]
impl OrchestrationUi {
    /// Test-only helper to route a click without a GPUI context.
    fn fire_action_no_cx(&mut self, action: OrchestrationUiAction) {
        let out = self.perform_action(&action);
        for action in out {
            self.action_queue.push(action);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::events::{
        CircuitBreakerPayload, HostEvent, OrchWorkerChange, ParentNoticePayload, TasksChangedPayload,
    };
    use mt_core::orchestration::{
        PendingQuestion, RunStatus, TaskStatus, WakeItem, WakeKind, WorkerStatus, WorkerUsage,
        WorkerWorktree,
    };

    fn worker(id: &str, parent: &str) -> WorkerRecord {
        WorkerRecord {
            id: id.to_string(),
            parent_session_id: parent.to_string(),
            tab_id: id.to_string(),
            session_id: format!("sess-{id}"),
            title: format!("Worker {id}"),
            task: "Do the task".to_string(),
            agent: "pi".to_string(),
            cwd: "C:\\repo".to_string(),
            provider: Some("neon".to_string()),
            model: Some("model".to_string()),
            effort: Some("high".to_string()),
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

    #[test]
    fn host_events_update_workers_notices_breakers_and_drop_empty() {
        let mut ui = OrchestrationUi::default();
        let w = worker("w1", "conv-1");
        let event = HostEvent::OrchWorkerChanged {
            change: OrchWorkerChange::WorkerSpawned,
            worker: serde_json::to_value(&w).unwrap(),
        };
        assert!(ui.apply_host_event(&event));
        assert_eq!(ui.worker("w1").unwrap().title, "Worker w1");

        let notice = ParentNoticeSnapshot {
            parent_session_id: "conv-1".into(),
            formatted_prompt: "go".into(),
            items: vec![WakeItem {
                worker_id: "w1".into(),
                worker_title: "Worker w1".into(),
                agent: "pi".into(),
                kind: WakeKind::Done,
                status: WorkerStatus::Completed,
                text: "done".into(),
                options: vec![],
                artifacts: vec![],
                created_at: 1,
            }],
        };
        let event = HostEvent::OrchParentNotice(ParentNoticePayload {
            parent_session_id: "conv-1".into(),
            items: vec![serde_json::to_value(&notice.items[0]).unwrap()],
            formatted_prompt: "go".into(),
        });
        assert!(ui.apply_host_event(&event));
        assert_eq!(ui.notices().len(), 1);
        // Empty notice removes the stored one (old onOrchParentNotice).
        assert!(ui.apply_host_event(&HostEvent::OrchParentNotice(ParentNoticePayload {
            parent_session_id: "conv-1".into(),
            items: vec![],
            formatted_prompt: String::new(),
        })));
        assert!(ui.notices().is_empty());

        // breaker open + failures stored; closed zero removes.
        let event = HostEvent::OrchCircuitBreaker(CircuitBreakerPayload {
            parent_session_id: "conv-1".into(),
            failures: 2,
            open: false,
        });
        assert!(ui.apply_host_event(&event));
        assert_eq!(ui.breakers().len(), 1);
        let event = HostEvent::OrchCircuitBreaker(CircuitBreakerPayload {
            parent_session_id: "conv-1".into(),
            failures: 0,
            open: false,
        });
        assert!(ui.apply_host_event(&event));
        assert!(ui.breakers().is_empty());

        // tasks changed triggers backend refresh (empty in headless -> still true)
        let event = HostEvent::OrchTasksChanged(TasksChangedPayload {
            parent_session_id: "conv-1".into(),
            run_id: "r1".into(),
        });
        assert!(ui.apply_host_event(&event));
        assert!(!ui.apply_host_event(&HostEvent::CloseRequested));
    }

    #[test]
    fn snapshots_replace_cleanly() {
        let mut ui = OrchestrationUi::default();
        ui.apply_workers_snapshot(vec![worker("w1", "i"), worker("w2", "j")]);
        assert_eq!(ui.workers().len(), 2);
        ui.apply_workers_snapshot(vec![worker("w3", "k")]);
        assert_eq!(ui.workers().len(), 1);
        assert!(ui.worker("w3").is_some());

        ui.apply_notices_snapshot(vec![
            ParentNoticeSnapshot { parent_session_id: "a".into(), formatted_prompt: "p".into(), items: vec![] },
            ParentNoticeSnapshot {
                parent_session_id: "b".into(),
                formatted_prompt: "p2".into(),
                items: vec![WakeItem {
                    worker_id: "w1".into(), worker_title: "T".into(), agent: "pi".into(),
                    kind: WakeKind::Done, status: WorkerStatus::Completed, text: "x".into(),
                    options: vec![], artifacts: vec![], created_at: 1,
                }],
            },
        ]);
        assert_eq!(ui.notices().len(), 1);
        assert_eq!(ui.notices()[0].parent_session_id, "b");

        ui.apply_breakers_snapshot(vec![
            CircuitBreakerSnapshot { parent_session_id: "x".into(), failures: 3, open: true },
            CircuitBreakerSnapshot { parent_session_id: "y".into(), failures: 0, open: false },
        ]);
        assert_eq!(ui.breakers().len(), 1);

        let task = OrchTask {
            id: "t1".into(), run_id: "r1".into(), parent_session_id: "p".into(),
            title: "T".into(), description: String::new(), deps: vec![],
            requires_gate: false, gate_approved: None, gate_note: None,
            status: TaskStatus::Ready, worker_id: None, summary: None,
            created_at: 1, updated_at: 1,
        };
        let run = OrchRun {
            id: "r1".into(), parent_session_id: "p".into(), title: "R".into(),
            status: RunStatus::Active, created_at: 1, updated_at: 1,
        };
        ui.apply_runs_tasks(vec![run], vec![task]);
        assert_eq!(ui.runs().len(), 1);
        assert_eq!(ui.tasks().len(), 1);
    }

    #[test]
    fn open_worker_keeps_summary_underneath_and_cancel_closes_top() {
        let mut ui = OrchestrationUi::default();
        ui.apply_workers_snapshot(vec![worker("w1", "conv-1")]);
        let s = session();
        ui.fire_action_no_cx(OrchestrationUiAction::OpenSummary { session_id: s.id.clone() });
        assert_eq!(ui.summary_session_id(), Some("tab-1"));
        assert!(ui.overlay_open());

        ui.fire_action_no_cx(OrchestrationUiAction::OpenWorker { worker_id: "w1".into() });
        assert_eq!(ui.active_worker_id(), Some("w1"));
        assert_eq!(ui.summary_session_id(), Some("tab-1"), "summary stays beneath worker overlay");

        // Escape closes worker first, revealing summary; second Escape closes summary.
        ui.fire_action_no_cx(OrchestrationUiAction::Cancel);
        assert_eq!(ui.active_worker_id(), None);
        assert_eq!(ui.summary_session_id(), Some("tab-1"));
        ui.fire_action_no_cx(OrchestrationUiAction::Cancel);
        assert_eq!(ui.summary_session_id(), None);
        assert!(!ui.overlay_open());

        // Opening unknown worker does nothing.
        assert!(ui.request_open_worker("missing").is_none());
        assert_eq!(ui.active_worker_id(), None);
    }

    #[test]
    fn stop_all_expands_active_parent_ids_across_both_identities() {
        let mut ui = OrchestrationUi::default();
        ui.apply_workers_snapshot(vec![
            worker("w1", "conv-1"),
            WorkerRecord { parent_session_id: "tab-1".into(), status: WorkerStatus::WaitingAnswer, ..worker("w2", "tab-1") },
            WorkerRecord { parent_session_id: "tab-1".into(), status: WorkerStatus::Completed, ..worker("w3", "tab-1") },
            worker("w4", "conv-other"),
        ]);
        let actions = ui.request_stop_all(&session());
        assert_eq!(
            actions,
            vec![
                OrchestrationUiAction::StopAll { parent_session_id: "conv-1".into() },
                OrchestrationUiAction::StopAll { parent_session_id: "tab-1".into() },
            ]
        );
        assert_eq!(
            ui.request_stop_worker("w1"),
            OrchestrationUiAction::StopWorker { worker_id: "w1".into() }
        );
    }

    #[test]
    fn resume_merge_clean_diff_feedback_matches_old() {
        let mut ui = OrchestrationUi::default();
        let mut base = worker("w1", "conv-1");
        base.status = WorkerStatus::Failed;
        base.worktree = Some(WorkerWorktree {
            repo_root: "r".into(), path: "p".into(), branch: "wt".into(),
            base_branch: Some("main".into()), base_commit: "abc".into(),
            merged: false, cleaned: false,
        });
        base.usage.total_cost_usd = 0.02;
        ui.apply_workers_snapshot(vec![base]);

        let resume = ui.request_resume("w1");
        assert_eq!(resume, OrchestrationUiAction::ResumeWorker { worker_id: "w1".into() });
        assert!(ui.worker_ui_state().busy("resume", "w1"));
        let card = build_worker_card(ui.worker("w1").unwrap(), ui.worker_ui_state(), 100);
        assert_eq!(card.actions.resume_label, "Resuming…");
        ui.apply_resume_result("w1", Err("nope".into()));
        assert!(!ui.worker_ui_state().busy("resume", "w1"));
        let fb = ui.worker_ui_state().feedback.get("w1").unwrap();
        assert_eq!(fb.kind, FeedbackKind::Error);
        assert_eq!(fb.text, "nope");

        ui.worker_ui.feedback.remove("w1");
        let resume = ui.request_resume("w1");
        assert_eq!(resume, OrchestrationUiAction::ResumeWorker { worker_id: "w1".into() });
        ui.apply_resume_result("w1", Ok(ui.worker("w1").unwrap().clone()));
        assert_eq!(
            ui.worker_ui_state().feedback.get("w1").unwrap().text,
            "Worker resumed with original session id."
        );

        // diff open/refresh/toggle close
        assert_eq!(ui.request_diff_toggle("w1"), Some(OrchestrationUiAction::WorktreeDiff { worker_id: "w1".into() }));
        assert!(ui.worker_ui_state().open_diffs.contains("w1"));
        assert!(ui.worker_ui_state().loading_diffs.contains("w1"));
        assert_eq!(ui.request_diff_toggle("w1"), None);
        assert!(!ui.worker_ui_state().open_diffs.contains("w1"));
        assert_eq!(ui.request_diff_toggle("w1"), Some(OrchestrationUiAction::WorktreeDiff { worker_id: "w1".into() }));
        let snapshot = WorktreeDiffSnapshot {
            worker_id: "w1".into(), branch: "wt".into(), worktree_path: "p".into(),
            repo_root: "r".into(), base_commit: "abc".into(),
            changed_files: vec!["a".into()], stat: "stat".into(), diff: "diff".into(),
            truncated: false, has_uncommitted: false, commit_count: 2, merged: false, cleaned: false,
        };
        ui.apply_diff_result("w1", Ok(snapshot));
        assert!(!ui.worker_ui_state().loading_diffs.contains("w1"));
        let card = build_worker_card(ui.worker("w1").unwrap(), ui.worker_ui_state(), 100);
        assert_eq!(card.actions.diff_label, "Hide Diff");
        assert_eq!(card.diff.unwrap().stat_text, "1 file · 2 commits");
        assert_eq!(ui.request_diff_refresh("w1"), OrchestrationUiAction::WorktreeDiff { worker_id: "w1".into() });
        assert!(ui.worker_ui_state().loading_diffs.contains("w1"));
        ui.apply_diff_result("w1", Err("git broke".into()));
        let fb = ui.worker_ui_state().feedback.get("w1").unwrap();
        assert_eq!(fb.kind, FeedbackKind::Error);
        assert_eq!(fb.text, "Failed to load diff: git broke");
        assert!(!ui.worker_ui_state().open_diffs.contains("w1"));

        // merge conflict warning
        assert_eq!(ui.request_merge("w1"), OrchestrationUiAction::WorktreeMerge { worker_id: "w1".into() });
        assert!(ui.worker_ui_state().busy("merge", "w1"));
        let merge = WorktreeMergeResult {
            merged: false, strategy: "conflict-aborted".into(),
            message: "conflict".into(), conflicts: vec!["a.rs".into()],
            worker: ui.worker("w1").unwrap().clone(),
        };
        ui.apply_merge_result("w1", Ok(merge));
        assert!(!ui.worker_ui_state().busy("merge", "w1"));
        let fb = ui.worker_ui_state().feedback.get("w1").unwrap();
        assert_eq!(fb.kind, FeedbackKind::Warn);
        assert_eq!(fb.conflicts, vec!["a.rs"]);

        // merge success
        let merge = WorktreeMergeResult {
            merged: true, strategy: "merge-no-ff".into(), message: "Merged.".into(),
            conflicts: vec![], worker: ui.worker("w1").unwrap().clone(),
        };
        ui.apply_merge_result("w1", Ok(merge));
        assert_eq!(ui.worker_ui_state().feedback.get("w1").unwrap().kind, FeedbackKind::Ok);

        // clean rejects unmerged -> force confirm; force clean succeeds and clears diff
        assert_eq!(ui.request_clean("w1", false), OrchestrationUiAction::WorktreeClean { worker_id: "w1".into(), force: false });
        assert!(ui.worker_ui_state().busy("clean", "w1"));
        ui.apply_clean_result("w1", false, Err("worktree has not been merged yet; confirm cleanup with force=true".into()));
        let fb = ui.worker_ui_state().feedback.get("w1").unwrap();
        assert_eq!(fb.kind, FeedbackKind::Warn);
        assert!(fb.needs_force_clean);
        assert_eq!(
            fb.text,
            "Worktree has unmerged changes. Confirm to discard and remove it."
        );
        assert!(!ui.worker_ui_state().busy("clean", "w1"));

        // Escape cancels the pending force-clean before closing overlays.
        ui.active_worker_id = Some("w1".into());
        assert_eq!(ui.request_cancel(), Some(OrchestrationUiAction::Cancel));
        assert!(ui.active_worker_id().is_some());
        assert!(!ui.worker_ui_state().feedback.get("w1").unwrap().needs_force_clean);

        let clean_action = ui.request_clean("w1", true);
        assert_eq!(clean_action, OrchestrationUiAction::WorktreeClean { worker_id: "w1".into(), force: true });
        let mut cleaned = ui.worker("w1").unwrap().clone();
        cleaned.worktree.as_mut().unwrap().cleaned = true;
        cleaned.worktree.as_mut().unwrap().merged = true;
        ui.apply_clean_result("w1", true, Ok(cleaned));
        assert!(ui.worker_ui_state().diffs.is_empty());
        assert!(!ui.worker_ui_state().open_diffs.contains("w1"));
        assert_eq!(
            ui.worker_ui_state().feedback.get("w1").unwrap().text,
            "Worktree and temporary branch cleaned."
        );
        let card = build_worker_card(ui.worker("w1").unwrap(), ui.worker_ui_state(), 100);
        assert!(!card.actions.has_worktree_actions);
        assert!(ui.request_open_worktree_path("w1").is_none());
    }

    #[test]
    fn notices_send_dismiss_and_breaker_reset() {
        let mut ui = OrchestrationUi::default();
        let notice = ParentNoticeSnapshot {
            parent_session_id: "conv-1".into(),
            formatted_prompt: "prompt".into(),
            items: vec![WakeItem {
                worker_id: "w1".into(), worker_title: "Lint".into(), agent: "pi".into(),
                kind: WakeKind::Done, status: WorkerStatus::Completed, text: "ok".into(),
                options: vec![], artifacts: vec![], created_at: 1,
            }],
        };
        ui.apply_parent_notice(notice.clone());
        let send = ui.request_send_notice("conv-1").unwrap();
        assert_eq!(
            send,
            OrchestrationUiAction::SendResultToChat {
                parent_session_id: "conv-1".into(),
                formatted_prompt: "prompt".into(),
            }
        );
        assert!(ui.notices().len() == 1, "local notice stays until handoff succeeds");
        ui.confirm_notice_sent("conv-1");
        assert!(ui.notices().is_empty());

        ui.apply_parent_notice(notice);
        let dismiss = ui.request_dismiss_notice("conv-1");
        assert_eq!(dismiss, OrchestrationUiAction::DismissNotices { parent_session_id: "conv-1".into() });
        assert!(ui.notices().is_empty(), "dismiss removes local notice immediately");

        ui.apply_circuit_breaker(CircuitBreakerSnapshot { parent_session_id: "conv-1".into(), failures: 3, open: true });
        let reset = ui.request_breaker_reset("conv-1");
        assert_eq!(reset, OrchestrationUiAction::ResetCircuitBreaker { parent_session_id: "conv-1".into() });
        ui.apply_breaker_reset("conv-1", true);
        assert!(ui.breakers().is_empty());
    }

    #[test]
    fn gate_and_path_actions_round_trip() {
        let mut ui = OrchestrationUi::default();
        let mut w = worker("w1", "conv-1");
        w.worktree = Some(WorkerWorktree {
            repo_root: "r".into(), path: "C:\\wt".into(), branch: "b".into(),
            base_branch: None, base_commit: "c".into(), merged: false, cleaned: false,
        });
        ui.apply_workers_snapshot(vec![w]);
        assert_eq!(
            ui.request_open_worktree_path("w1"),
            Some(OrchestrationUiAction::OpenWorktreePath { worker_id: "w1".into(), path: "C:\\wt".into() })
        );
        assert_eq!(
            ui.request_gate_decision("t1", true, Some("ship".into())),
            OrchestrationUiAction::DecideGate { task_id: "t1".into(), approved: true, note: Some("ship".into()) }
        );
        let task = OrchTask {
            id: "t1".into(), run_id: "r".into(), parent_session_id: "conv-1".into(),
            title: "T".into(), description: String::new(), deps: vec![],
            requires_gate: true, gate_approved: Some(true), gate_note: Some("ship".into()),
            status: TaskStatus::Ready, worker_id: None, summary: None,
            created_at: 1, updated_at: 2,
        };
        ui.apply_gate_result(Ok(task));
        assert_eq!(ui.tasks()[0].gate_approved, Some(true));
    }

    #[test]
    fn action_queue_and_perform_action_route() {
        let mut ui = OrchestrationUi::default();
        ui.apply_workers_snapshot(vec![worker("w1", "conv-1")]);
        let out = ui.perform_action(&OrchestrationUiAction::OpenSummary { session_id: "tab-1".into() });
        assert_eq!(out, vec![OrchestrationUiAction::OpenSummary { session_id: "tab-1".into() }]);
        assert_eq!(ui.summary_session_id(), Some("tab-1"));
        let out = ui.perform_action(&OrchestrationUiAction::CloseSummary);
        assert_eq!(out, vec![OrchestrationUiAction::CloseSummary]);
        assert_eq!(ui.summary_session_id(), None);

        let out = ui.perform_action(&OrchestrationUiAction::Refresh);
        assert_eq!(out, vec![OrchestrationUiAction::Refresh]);
        ui.push_action(OrchestrationUiAction::Refresh);
        assert_eq!(ui.pending_actions().len(), 1);
        assert_eq!(ui.take_actions(), vec![OrchestrationUiAction::Refresh]);
        assert!(ui.take_actions().is_empty());

        // group collapse toggles
        assert!(!ui.is_group_collapsed("tab-1"));
        assert!(ui.request_toggle_group("tab-1"));
        assert!(ui.is_group_collapsed("tab-1"));
        assert!(!ui.request_toggle_group("tab-1"));
        assert!(!ui.is_group_collapsed("tab-1"));
    }

    #[test]
    fn chat_target_uses_worker_fields_and_identity() {
        let mut ui = OrchestrationUi::default();
        let mut w = worker("w1", "conv-1");
        w.agent = "claude".into();
        w.permission = "full".into();
        w.status = WorkerStatus::Completed;
        w.pending_question = Some(PendingQuestion { question: "?".into(), options: vec![], asked_at: 1 });
        ui.apply_workers_snapshot(vec![w]);
        let target = ui.chat_target("w1").unwrap();
        assert_eq!(target.thread_id, "w1");
        assert_eq!(target.conversation_id, "sess-w1");
        assert_eq!(target.permission, "bypassPermissions");
        assert_eq!(target.provider.as_deref(), Some("neon"));
        assert_eq!(target.model.as_deref(), Some("model"));
        assert_eq!(target.effort.as_deref(), Some("high"));
        assert!(ui.chat_target("missing").is_none());
    }
    #[test]
    fn completed_worker_overlay_clears_on_navigation_and_snapshot_prune() {
        let mut ui = OrchestrationUi::default();
        let mut done = worker("w1", "conv-1");
        done.status = WorkerStatus::Completed;
        ui.apply_workers_snapshot(vec![done]);
        ui.perform_action(&OrchestrationUiAction::OpenWorker { worker_id: "w1".into() });
        assert_eq!(ui.active_worker_id(), Some("w1"));
        assert!(ui.overlay_open());
        ui.clear_overlay();
        assert_eq!(ui.active_worker_id(), None);
        assert_eq!(ui.summary_session_id(), None);
        assert!(!ui.overlay_open());

        ui.perform_action(&OrchestrationUiAction::OpenWorker { worker_id: "w1".into() });
        ui.apply_workers_snapshot(Vec::new());
        assert_eq!(ui.active_worker_id(), None);
        assert!(!ui.overlay_open());
    }

    #[test]
    fn close_group_removes_workers_and_exits_worker_and_summary_overlays() {
        let mut ui = OrchestrationUi::default();
        let s = session();
        let done = WorkerRecord { status: WorkerStatus::Completed, ..worker("w1", "conv-1") };
        let running = WorkerRecord { status: WorkerStatus::Running, ..worker("w2", "tab-1") };
        ui.apply_workers_snapshot(vec![done, running, worker("w3", "other")]);
        ui.perform_action(&OrchestrationUiAction::OpenSummary { session_id: s.id.clone() });
        ui.perform_action(&OrchestrationUiAction::OpenWorker { worker_id: "w1".into() });
        let action = OrchestrationUiAction::CloseGroup { worker_ids: vec!["w1".into(), "w2".into()], session_id: s.id.clone() };
        assert_eq!(ui.perform_action(&action), vec![action]);
        assert!(ui.worker("w1").is_none() && ui.worker("w2").is_none());
        assert!(ui.worker("w3").is_some());
        assert_eq!(ui.active_worker_id(), None);
        assert_eq!(ui.summary_session_id(), None);
        assert!(!ui.overlay_open());
        ui.apply_workers_snapshot(vec![worker("w1", "conv-1"), worker("w2", "tab-1"), worker("w3", "other")]);
        ui.apply_worker_changed(worker("w1", "conv-1"));
        assert!(ui.worker("w1").is_none() && ui.worker("w2").is_none());
        assert!(ui.worker("w3").is_some());
    }
}
