//! Message pump and PTY/Chat/Bot/Workflow/Group/Terminal event handlers.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{px, Context, Entity, Window};
use mt_core::platform::PlatformOps;
use mt_core::pty_client::PtyEvent;
use mt_gpui_bots::{BotThreadNoticeKind, BotsExternalEvent, BotsView, BotsViewEvent};
use mt_gpui_groups::GroupsViewEvent;
use mt_gpui_shell::notifications::{AttentionKey, NotifyKind, NotifyRequest};
use mt_gpui_shell::update::UpdatePhase;
use mt_gpui_terminal::{
    AgentStatusSnapshot, LinkOpenEditor, LinkPanelAction, LinkTarget, TerminalAgentEvent,
    TerminalPanelEvent, TerminalView, TerminalViewEvent,
};
use mt_gpui_workflows::{
    parse_workflow_attention_event, parse_workflow_attention_key, workflow_attention_key,
    WorkflowsViewEvent,
};

use crate::chat::{BotChatLaunch, ChatWorkspaceEvent};
use crate::context_menu::{ContextTarget, OpenerEntry, ShellEntry};
use crate::host_events::{self, HostNotice};
use crate::notify;
use crate::orchestration_ui::{OrchestrationUiAction, OrchestrationUiEvent, WorkerOverlayMode};
use crate::review::{ReviewOutcome, ReviewViewEvent};
use crate::plugins::headless_requested;
use crate::terminal::{bytes_to_pty_string, clamp_dimension, resolve_terminal_cwd, TerminalStatus};
use crate::terminal_agent;
use crate::updates;
use crate::workspace::{add_project, sidebar_groups};

use super::plugin_surface::PluginSurface;
use super::*;

/// Set of in-flight background operation keys used to ignore duplicate clicks.
#[derive(Debug, Default)]
pub(crate) struct PendingActionSet {
    keys: std::collections::HashSet<String>,
}

impl PendingActionSet {
    pub fn try_begin(&mut self, key: &str) -> bool {
        if self.keys.contains(key) {
            return false;
        }
        self.keys.insert(key.to_string());
        true
    }

    pub fn finish(&mut self, key: &str) {
        self.keys.remove(key);
    }

    #[cfg(test)]
    pub fn is_pending(&self, key: &str) -> bool {
        self.keys.contains(key)
    }
}

/// Shared resume gate for review feedback and conflict feedback: only blocks
/// automatic dispatch when the worker is known-finished and the caller has not
/// confirmed waking it up.
pub(crate) fn review_resume_needs_confirmation(worker_active: Option<bool>, confirmed_resume: bool) -> bool {
    !confirmed_resume && worker_active == Some(false)
}

/// Pure decision + parameter builder for sending conflict feedback to a worker.
/// Returns `None` when resume confirmation is required first (caller must not
/// send anything yet); otherwise `(prompt, comment_count, clear_comments=false)`.
pub(crate) fn conflict_feedback_dispatch_plan(
    worker_id: &str,
    conflicts: &[String],
    target_branch: Option<&str>,
    worker_active: Option<bool>,
    confirmed_resume: bool,
) -> Option<(String, usize, bool)> {
    if review_resume_needs_confirmation(worker_active, confirmed_resume) {
        return None;
    }
    let prompt = mt_core::review::format_conflict_prompt(worker_id, conflicts, target_branch);
    Some((prompt, conflicts.len(), false))
}

fn format_file_label(path: &str, line: Option<i64>, column: Option<i64>) -> String {
    match (line, column) {
        (Some(l), Some(c)) => format!("{path}:{l}:{c}"),
        (Some(l), None) => format!("{path}:{l}"),
        _ => path.to_string(),
    }
}

impl AppView {
    fn open_path_status(&mut self, path: &str) {
        self.status = match self.platform.open_path_default(path) {
            Ok(()) => format!("Opened {path}"),
            Err(error) => format!("Open path failed: {error}"),
        };
    }

    fn open_url_status(&mut self, url: &str) {
        self.status = match self.platform.open_url(url) {
            Ok(()) => format!("Opened {url}"),
            Err(error) => format!("Open link failed: {error}"),
        };
    }

    fn spawn_orch_outcome(&self, f: impl FnOnce() -> OrchOutcome + Send + 'static) -> bool {
        let Ok(handle) = self.bridge.handle() else { return false };
        let sender = self.bridge.sender();
        drop(handle.spawn_blocking(move || {
            let _ = sender.send(AppMessage::OrchOutcome(Box::new(f())));
        }));
        true
    }

    /// Run a blocking orchestration RPC on `cx.background_executor()` and apply
    /// its result back on the foreground view via a `WeakEntity`. Duplicate
    /// clicks sharing `key` are ignored until the in-flight task finishes.
    fn run_orch_ui_task<T, F, U>(
        &mut self,
        key: String,
        working_status: Option<String>,
        run: F,
        apply: U,
        cx: &mut Context<Self>,
    ) where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
        U: FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    {
        if !self.orch_pending_actions.try_begin(&key) {
            self.status = "Orchestration action is already in progress…".to_string();
            cx.notify();
            return;
        }
        if let Some(msg) = working_status {
            self.status = msg;
        }
        cx.notify();
        let task = cx.background_executor().spawn(async move { run() });
        cx.spawn(async move |this, cx| {
            let out = task.await;
            let _ = this.update(cx, |view, cx| {
                view.orch_pending_actions.finish(&key);
                apply(view, out, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn open_worker_review(&mut self, worker_id: &str, cx: &mut Context<Self>) {
        self.workspace_review = None;
        let target = mt_core::review::ReviewTarget::Worker {
            worker_id: worker_id.to_string(),
        };
        let worker_active = self
            .orch
            .read(cx)
            .worker(worker_id)
            .map(|w| w.status.is_active());
        self.review
            .update(cx, |view, cx| view.set_worker_is_active(worker_active, cx));
        let now_secs = crate::review::current_unix_secs();
        let needs_load = {
            let state = self.review.read(cx).state();
            state.needs_refresh_on_open(&target, now_secs, 15)
        };
        if needs_load {
            self.load_review_snapshot(target, cx);
        }
    }

    pub(super) fn open_workspace_review(
        &mut self,
        session_id: String,
        cwd: String,
        cx: &mut Context<Self>,
    ) {
        self.clear_orch_overlay(cx);
        let resolved_cwd = if !cwd.trim().is_empty() {
            cwd
        } else {
            self.selected_project
                .as_deref()
                .and_then(|id| self.workspace.state.projects.iter().find(|p| p.id == id))
                .map(|p| p.path.clone())
                .unwrap_or_default()
        };
        let title = self
            .workspace
            .state
            .projects
            .iter()
            .find(|p| p.path.eq_ignore_ascii_case(&resolved_cwd))
            .or_else(|| {
                self.selected_project
                    .as_deref()
                    .and_then(|id| self.workspace.state.projects.iter().find(|p| p.id == id))
            })
            .map(|p| p.name.clone())
            .or_else(|| {
                std::path::Path::new(&resolved_cwd)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "Project".to_string());
        self.workspace_review = Some(WorkspaceReviewOverlay {
            session_id: session_id.clone(),
            cwd: resolved_cwd.clone(),
            title,
        });
        let target = mt_core::review::ReviewTarget::Workspace {
            cwd: resolved_cwd,
            session_id,
        };
        self.status = "Reviewing uncommitted changes…".to_string();
        self.load_review_snapshot(target, cx);
    }

    pub(super) fn close_workspace_review(&mut self, cx: &mut Context<Self>) -> bool {
        if self.workspace_review.take().is_some() {
            self.status = "Returned to chat".to_string();
            cx.notify();
            true
        } else {
            false
        }
    }

    fn load_review_snapshot(
        &mut self,
        target: mt_core::review::ReviewTarget,
        cx: &mut Context<Self>,
    ) {
        self.review_request_gen = self.review_request_gen.wrapping_add(1);
        let request_id = self.review_request_gen;
        self.review.update(cx, |view, cx| {
            view.set_target(target.clone(), cx);
            view.begin_loading(cx);
        });
        let Ok(handle) = self.bridge.handle() else {
            self.review.update(cx, |view, cx| {
                view.apply_error("Background runtime is unavailable".to_string(), cx);
            });
            return;
        };
        let sender = self.bridge.sender();
        drop(handle.spawn_blocking(move || {
            let result = mt_core::review::load_review_snapshot(&target);
            let _ = sender.send(AppMessage::ReviewOutcome(Box::new(
                ReviewOutcome::Snapshot {
                    target,
                    request_id,
                    result,
                },
            )));
        }));
    }

    fn load_review_single_file(
        &mut self,
        target: mt_core::review::ReviewTarget,
        path: String,
        cx: &mut Context<Self>,
    ) {
        self.review.update(cx, |view, cx| {
            view.begin_single_file_loading(path.clone(), cx);
        });
        let Ok(handle) = self.bridge.handle() else {
            self.review.update(cx, |view, cx| {
                view.apply_single_file_error(&path, "Background runtime is unavailable".to_string(), cx);
            });
            return;
        };
        let sender = self.bridge.sender();
        drop(handle.spawn_blocking(move || {
            let result = mt_core::review::load_single_file_diff(&target, &path);
            let _ = sender.send(AppMessage::ReviewOutcome(Box::new(
                ReviewOutcome::SingleFile {
                    target,
                    path,
                    result,
                },
            )));
        }));
    }

    fn send_review_feedback(
        &mut self,
        target: mt_core::review::ReviewTarget,
        comments: Vec<mt_core::review::ReviewComment>,
        confirmed_resume: bool,
        cx: &mut Context<Self>,
    ) {
        let comment_count = comments.len();
        let prompt = mt_core::review::format_review_feedback(&target, &comments, None);
        if prompt.trim().is_empty() {
            self.review.update(cx, |view, cx| {
                view.apply_feedback_error("No non-empty review comments to send.".to_string(), cx);
            });
            return;
        }
        match &target {
            mt_core::review::ReviewTarget::Worker { worker_id } => {
                let worker_active = self
                    .orch
                    .read(cx)
                    .worker(worker_id)
                    .map(|w| w.status.is_active());
                if review_resume_needs_confirmation(worker_active, confirmed_resume) {
                    self.review
                        .update(cx, |view, cx| view.require_resume_confirmation(cx));
                    return;
                }
                let worker_id = worker_id.clone();
                self.dispatch_worker_feedback(target, worker_id, prompt, comment_count, true, cx);
            }
            mt_core::review::ReviewTarget::Workspace { session_id, .. } => {
                let session_id = session_id.clone();
                let sent = self
                    .chat
                    .update(cx, |chat, cx| chat.send_prompt_to_session(&session_id, &prompt, cx));
                if sent {
                    self.review.update(cx, |view, cx| {
                        if view.state().target == target {
                            view.apply_feedback_sent(comment_count, true, Some("active chat"), cx);
                        }
                    });
                    self.workspace_review = None;
                    if self.active_tab != MainTab::Chat {
                        self.active_tab = MainTab::Chat;
                    }
                    let noun = if comment_count == 1 {
                        "comment"
                    } else {
                        "comments"
                    };
                    let msg = format!("Sent {comment_count} review {noun} to chat");
                    self.status = msg.clone();
                    self.set_toast(msg, false);
                } else {
                    self.status = "Active chat session is no longer open".to_string();
                    self.review.update(cx, |view, cx| {
                        if view.state().target == target {
                            view.apply_feedback_error(
                                "Active chat session is no longer open.".to_string(),
                                cx,
                            );
                        }
                    });
                }
            }
        }
    }
    fn send_review_conflict_feedback(
        &mut self,
        target: mt_core::review::ReviewTarget,
        worker_id: String,
        conflicts: Vec<String>,
        target_branch: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.request_or_dispatch_conflict_feedback(
            PendingConflictFeedback { target, worker_id, conflicts, target_branch },
            false,
            cx,
        );
    }

    pub(super) fn confirm_pending_conflict_feedback(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_conflict_feedback.take() else { return; };
        self.request_or_dispatch_conflict_feedback(pending, true, cx);
    }

    fn request_or_dispatch_conflict_feedback(
        &mut self,
        pending: PendingConflictFeedback,
        confirmed_resume: bool,
        cx: &mut Context<Self>,
    ) {
        let worker_active = self
            .orch
            .read(cx)
            .worker(&pending.worker_id)
            .map(|w| w.status.is_active());
        if let Some(plan) = conflict_feedback_dispatch_plan(
            &pending.worker_id,
            &pending.conflicts,
            pending.target_branch.as_deref(),
            worker_active,
            confirmed_resume,
        ) {
            self.pending_conflict_feedback = None;
            let (prompt, count, clear_comments) = plan;
            self.dispatch_worker_feedback(
                pending.target,
                pending.worker_id,
                prompt,
                count,
                clear_comments,
                cx,
            );
            return;
        }
        self.prompt_for_conflict_resume_confirmation(pending, cx);
    }

    fn prompt_for_conflict_resume_confirmation(
        &mut self,
        pending: PendingConflictFeedback,
        cx: &mut Context<Self>,
    ) {
        // `request_send_conflicts` set `sending_feedback = true`. Clear that
        // flag and the inline resume bar (its confirm button dispatches
        // `SendFeedback` for inline comments, which also requires non-empty
        // comments); ask via the shell's modal instead, which confirms back
        // into conflict dispatch.
        self.review.update(cx, |view, cx| {
            view.require_resume_confirmation(cx);
            for _ in 0..2 {
                if !view.state().pending_resume_feedback {
                    break;
                }
                view.dismiss_inline_panel(cx);
            }
        });
        let count = pending.conflicts.len();
        self.status = format!(
            "Worker {} has finished; confirm to wake it for conflict feedback",
            pending.worker_id
        );
        self.confirm_dialog = Some(ConfirmDialog {
            title: "Resume finished worker?".to_string(),
            note: format!(
                "Worker {} has finished. Sending conflict feedback will wake it up again and use tokens. Send {count} conflict item(s) to it now?",
                pending.worker_id
            ),
            confirm_label: "Send & Resume".to_string(),
            action: ConfirmAction::SendConflictFeedback,
        });
        self.pending_conflict_feedback = Some(pending);
        cx.notify();
    }

    fn dispatch_worker_feedback(
        &mut self,
        target: mt_core::review::ReviewTarget,
        worker_id: String,
        prompt: String,
        comment_count: usize,
        clear_comments: bool,
        cx: &mut Context<Self>,
    ) {
        let Ok(handle) = self.bridge.handle() else {
            self.review.update(cx, |view, cx| {
                view.apply_feedback_error("Background runtime is unavailable".to_string(), cx);
            });
            return;
        };
        let sender = self.bridge.sender();
        self.status = format!("Sending review feedback to worker {worker_id}…");
        drop(handle.spawn_blocking(move || {
            let result = mt_core::orchestration::send_to_worker(&worker_id, &prompt);
            let _ = sender.send(AppMessage::ReviewOutcome(Box::new(
                ReviewOutcome::FeedbackSent {
                    target,
                    comment_count,
                    clear_comments,
                    result,
                },
            )));
        }));
    }

    fn run_review_merge(
        &mut self,
        target: mt_core::review::ReviewTarget,
        request: mt_core::review::WorktreeMergeRequest,
        cx: &mut Context<Self>,
    ) {
        let Ok(handle) = self.bridge.handle() else {
            self.review.update(cx, |view, cx| {
                view.apply_merge_error("Background runtime is unavailable".to_string(), cx);
            });
            return;
        };
        let sender = self.bridge.sender();
        self.status = format!("Merging worktree for worker {}…", request.worker_id);
        drop(handle.spawn_blocking(move || {
            let result = mt_core::review::merge_worktree_into_base(&request);
            let _ = sender.send(AppMessage::ReviewOutcome(Box::new(
                ReviewOutcome::MergeFinished { target, result },
            )));
        }));
    }

    fn run_review_clean(
        &mut self,
        target: mt_core::review::ReviewTarget,
        worker_id: String,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let Ok(handle) = self.bridge.handle() else {
            self.review.update(cx, |view, cx| {
                view.apply_clean_error("Background runtime is unavailable".to_string(), cx);
            });
            return;
        };
        let sender = self.bridge.sender();
        self.status = format!("Cleaning worktree for worker {worker_id}…");
        drop(handle.spawn_blocking(move || {
            let result = mt_core::orchestration::worktree_clean(&worker_id, force);
            let _ = sender.send(AppMessage::ReviewOutcome(Box::new(
                ReviewOutcome::CleanFinished { target, result },
            )));
        }));
    }

    pub(super) fn handle_review_event(
        &mut self,
        event: &ReviewViewEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            ReviewViewEvent::Refresh { target } => self.load_review_snapshot(target.clone(), cx),
            ReviewViewEvent::LoadSingleFile { target, path } => {
                self.load_review_single_file(target.clone(), path.clone(), cx);
            }
            ReviewViewEvent::SendFeedback {
                target,
                comments,
                confirmed_resume,
            } => {
                self.send_review_feedback(
                    target.clone(),
                    comments.clone(),
                    *confirmed_resume,
                    cx,
                );
            }
            ReviewViewEvent::SendConflictFeedback {
                target,
                worker_id,
                conflicts,
                target_branch,
            } => {
                self.send_review_conflict_feedback(
                    target.clone(),
                    worker_id.clone(),
                    conflicts.clone(),
                    target_branch.clone(),
                    cx,
                );
            }
            ReviewViewEvent::OpenWorkerChat { worker_id } => {
                self.status = format!("Viewing worker {worker_id}");
                self.orch.update(cx, |ui, cx| {
                    ui.fire_action(
                        OrchestrationUiAction::SetWorkerOverlayMode {
                            worker_id: worker_id.clone(),
                            mode: WorkerOverlayMode::Chat,
                        },
                        cx,
                    );
                });
            }
            ReviewViewEvent::MergeWorktree { target, request } => {
                self.run_review_merge(target.clone(), request.clone(), cx);
            }
            ReviewViewEvent::CleanWorktree {
                target,
                worker_id,
                force,
            } => {
                self.run_review_clean(target.clone(), worker_id.clone(), *force, cx);
            }
        }
    }

    fn sync_terminal_naming(&self, session_id: &str, cwd: Option<String>, set_link_cwd: bool, cx: &mut Context<Self>) {
        let Some(view) = self.terminals.get(session_id).map(|t| t.view.clone()) else { return };
        let base = self
            .workspace
            .state
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .map(|s| s.title.clone())
            .filter(|t| !t.is_empty());
        view.update(cx, |v, cx| {
            if set_link_cwd {
                if let Some(c) = cwd.clone() {
                    v.set_link_cwd(c);
                }
            }
            v.set_session_naming(base, cwd);
            cx.notify();
        });
    }

    pub(super) fn handle_message(&mut self, message: AppMessage, cx: &mut Context<Self>) {
        match message {
            AppMessage::Status(text) | AppMessage::LinkOpened(text) => self.status = text,
            AppMessage::TerminalCreated(result) => {
                if let Some(sid) = self.active_session.clone() {
                    self.handle_terminal_created(&sid, result, cx);
                } else {
                    self.status = match result {
                        Ok(pid) => format!("Terminal running (pid {pid})"),
                        Err(e) => format!("Terminal failed: {e}"),
                    };
                }
            }
            AppMessage::TerminalCreatedFor { session_id, result } => self.handle_terminal_created(&session_id, result, cx),
            AppMessage::GitMeta { project_id, meta } => { self.git_meta.insert(project_id, meta); }
            AppMessage::Agents(list) => {
                self.agents = Some(list);
                self.sync_bots_agents(cx);
            }
            AppMessage::ProjectsPicked(result) => {
                let workspace_id = self.pending_pick_workspace.take();
                match result {
                    Ok(paths) => {
                        let (mut added, mut last_error) = (0usize, None);
                        for path in paths {
                            match add_project(&mut self.workspace.state, &path, workspace_id.as_deref()) {
                                Ok(record) => {
                                    added += 1;
                                    self.refresh_git_meta(record.id);
                                }
                                Err(e) => last_error = Some(e),
                            }
                        }
                        self.groups = sidebar_groups(&self.workspace.state);
                        self.sync_bots_projects(cx);
                        if added > 0 {
                            self.status = format!("Added {added} project(s)");
                            self.persist_state();
                        } else if let Some(error) = last_error {
                            self.status = format!("Add project failed: {error}");
                        }
                    }
                    Err(error) => self.status = format!("Folder picker failed: {error}"),
                }
            }
            AppMessage::ActivateWindow => {
                let _ = self.platform.reveal_window();
                self.pending_window_activation = true;
            }
            AppMessage::NoticeActivated(key) => self.handle_notice_activated(&key, cx),
            AppMessage::UpdatePhase(phase) => {
                let installing = matches!(phase, UpdatePhase::Installing { .. });
                self.update_phase = phase;
                self.update_dialog_open = self.update_phase.prompt().is_some();
                self.status = updates::phase_status_line(&self.update_phase);
                if installing && !self.smoke && !headless_requested() && !self.update_exit_scheduled {
                    self.update_exit_scheduled = true;
                    self.sync_chat_sessions_to_state(cx);
                    self.flush_bot_bindings_sync(cx);
                    self.persist_state_now();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(700)).await;
                        let _ = this.update(cx, |view, cx| {
                            view.pty_client.disconnect();
                            cx.quit();
                        });
                    })
                    .detach();
                }
            }
            AppMessage::Shells(list) => self.shells = list,
            AppMessage::Openers(list) => self.openers = list,
            AppMessage::FileOpeners(editors) => {
                self.file_openers = editors.clone();
                for tab in self.terminals.values() {
                    tab.view.clone().update(cx, |v, _| v.set_link_openers(editors.clone()));
                }
            }
            AppMessage::PtyTitles(titles) => self.apply_pty_titles(titles, cx),
            AppMessage::SaveResult(result) => self.handle_save_result(result),
            AppMessage::ClosedTerminalStopped { title, stopped } => {
                if stopped > 0 {
                    self.status = format!("Closed terminal: {title} (stopped {stopped} worker(s))");
                }
            }
            AppMessage::ChatTerminalReady { session_id, project_id, cwd, title, command, conversation_id } => {
                self.open_terminal_from_chat_target(&session_id, &project_id, &title, &cwd, &command, conversation_id.as_deref(), cx);
            }
            AppMessage::OrchUpdate(update) => {
                self.orch.update(cx, |ui, cx| {
                    ui.apply_host_update_live(&update, cx);
                    cx.notify();
                });
            }
            AppMessage::OrchOutcome(outcome) => {
                if let OrchOutcome::Resume { worker_id, .. } = &*outcome {
                    self.orch_pending_actions.finish(&format!("resume:{worker_id}"));
                }
                self.orch.update(cx, |ui, _| match *outcome {
                    OrchOutcome::Stop { result } => ui.apply_stop_result(result),
                    OrchOutcome::StopAll { stopped } => ui.apply_stop_all_result(stopped),
                    OrchOutcome::Resume { worker_id, result } => ui.apply_resume_result(&worker_id, result),
                    OrchOutcome::Merge { worker_id, result } => ui.apply_merge_result(&worker_id, result),
                    OrchOutcome::Clean { worker_id, force, result } => ui.apply_clean_result(&worker_id, force, result),
                    OrchOutcome::Gate { result } => ui.apply_gate_result(result),
                    OrchOutcome::Breaker { parent_session_id, changed } => ui.apply_breaker_reset(&parent_session_id, changed),
                });
            }
            AppMessage::ReviewOutcome(outcome) => match *outcome {
                ReviewOutcome::Snapshot {
                    target,
                    request_id,
                    result,
                } => {
                    if request_id == self.review_request_gen {
                        let worker_active = match &target {
                            mt_core::review::ReviewTarget::Worker { worker_id } => self
                                .orch
                                .read(cx)
                                .worker(worker_id)
                                .map(|w| w.status.is_active()),
                            mt_core::review::ReviewTarget::Workspace { .. } => None,
                        };
                        self.review.update(cx, |view, cx| {
                            if view.state().target == target {
                                match result {
                                    Ok(snap) => {
                                        view.apply_snapshot(snap, cx);
                                        view.set_worker_is_active(worker_active, cx);
                                    }
                                    Err(err) => view.apply_error(err, cx),
                                }
                            }
                        });
                    }
                }
                ReviewOutcome::SingleFile {
                    target,
                    path,
                    result,
                } => {
                    self.review.update(cx, |view, cx| {
                        if view.state().target == target {
                            match result {
                                Ok(file) => view.apply_single_file(file, cx),
                                Err(err) => view.apply_single_file_error(&path, err, cx),
                            }
                        }
                    });
                }
                ReviewOutcome::FeedbackSent {
                    target,
                    comment_count,
                    clear_comments,
                    result,
                } => match result {
                    Ok(worker) => {
                        let label = worker.title.clone();
                        self.status = format!("Sent review feedback to {label}");
                        self.orch.update(cx, |ui, cx| {
                            ui.apply_worker_changed(worker);
                            cx.notify();
                        });
                        self.review.update(cx, |view, cx| {
                            if view.state().target == target {
                                view.apply_feedback_sent(
                                    comment_count,
                                    clear_comments,
                                    Some(&label),
                                    cx,
                                );
                            }
                        });
                    }
                    Err(err) => {
                        self.status = format!("Send review feedback failed: {err}");
                        self.review.update(cx, |view, cx| {
                            if view.state().target == target {
                                view.apply_feedback_error(err, cx);
                            }
                        });
                    }
                },
                ReviewOutcome::MergeFinished { target, result } => match result {
                    Ok(outcome) => {
                        let should_sync = matches!(
                            outcome,
                            mt_core::review::MergeOutcome::Merged { .. }
                        );
                        self.status = match &outcome {
                            mt_core::review::MergeOutcome::Merged { message, .. }
                            | mt_core::review::MergeOutcome::NothingToMerge { message }
                            | mt_core::review::MergeOutcome::DirtyMainRepo { message, .. }
                            | mt_core::review::MergeOutcome::BranchMismatch { message, .. }
                            | mt_core::review::MergeOutcome::RepoMergeInProgress { message, .. }
                            | mt_core::review::MergeOutcome::Conflicts { message, .. } => {
                                message.clone()
                            }
                        };
                        self.review.update(cx, |view, cx| {
                            if view.state().target == target {
                                view.apply_merge_outcome(outcome, cx);
                            }
                        });
                        if should_sync {
                            self.orch.update(cx, |ui, cx| ui.request_refresh(cx));
                        }
                    }
                    Err(err) => {
                        self.status = format!("Merge failed: {err}");
                        self.review.update(cx, |view, cx| {
                            if view.state().target == target {
                                view.apply_merge_error(err, cx);
                            }
                        });
                    }
                },
                ReviewOutcome::CleanFinished { target, result } => match result {
                    Ok(worker) => {
                        self.status = format!("Cleaned worktree for {}", worker.title);
                        self.review.update(cx, |view, cx| {
                            if view.state().target == target {
                                view.apply_clean_success(cx);
                            }
                        });
                        self.orch.update(cx, |ui, cx| {
                            ui.apply_worker_changed(worker);
                            cx.notify();
                        });
                    }
                    Err(err) => {
                        self.status = format!("Worktree cleanup failed: {err}");
                        self.review.update(cx, |view, cx| {
                            if view.state().target == target {
                                view.apply_clean_error(err, cx);
                            }
                        });
                    }
                },
            },
            AppMessage::HostNotice(notice) => self.apply_host_notice(notice, cx),
            AppMessage::ContinuationTranscript { session_id, source, transcript } => {
                self.finish_continuation_prep(session_id, source, transcript, cx);
            }
            AppMessage::BotsEvent(event) => self.handle_bots_event(event, cx),
            AppMessage::AgentConversations(answers) => {
                self.conversation_sweep_running = false;
                let mut changed = false;
                for (session_id, conversation_id) in answers {
                    if let Some(session) = self
                        .workspace
                        .state
                        .sessions
                        .iter_mut()
                        .find(|s| s.id == session_id && s.surface.as_deref() != Some("chat"))
                    {
                        if session.conversation_id.as_deref() != Some(conversation_id.as_str()) {
                            session.conversation_id = Some(conversation_id.clone());
                            changed = true;
                        }
                    }
                    self.chat.update(cx, |c, cx| c.update_follow_conversation(&session_id, &conversation_id, cx));
                }
                if changed {
                    self.persist_state();
                }
            }
            AppMessage::BrowserElementPick(pick) => {
                self.pending_browser_pick = Some(*pick);
            }
            AppMessage::PptxPicked(Some(path)) => {
                self.open_pptx_reviewer(path, cx);
            }
            AppMessage::PptxPicked(None) => {}
            AppMessage::OpenPptxPicker => {
                self.pick_presentation_to_review(cx);
            }
            AppMessage::PopOutPptxReviewer(path) => {
                self.pop_out_pptx_reviewer(path, cx);
            }
            AppMessage::DockPptxReviewer(path) => {
                self.dock_pptx_reviewer(path, cx);
            }
            AppMessage::CloseDockedPptxReviewer => {
                self.close_docked_reviewer(cx);
            }
            AppMessage::ReviewerRpc(req) => {
                self.handle_reviewer_rpc(*req, cx);
            }
        }
        cx.notify();
    }

    fn handle_notice_activated(&mut self, key: &str, cx: &mut Context<Self>) {
        self.attention.mark_read_wire(key);
        let _ = self.platform.reveal_window();
        if let Some(bot_id) = key.strip_prefix("bot:") {
            let id = bot_id.to_string();
            let target = self.plugins.bots.read(cx, |view| {
                let bot = view.state().snapshot.bots.iter().find(|b| b.id == id)?;
                let sid = bot
                    .active_session_id
                    .clone()
                    .filter(|sid| bot.sessions.iter().any(|t| &t.id == sid))
                    .or_else(|| bot.sessions.iter().max_by_key(|t| t.updated_at).map(|t| t.id.clone()));
                Some(sid)
            }).flatten();
            self.plugins.bots.update(cx, |v, cx| v.select_bot(&id, cx));
            if let Some(Some(session_id)) = target {
                self.pending_bot_chat = Some(BotChatRequest { bot_id: id.clone(), session_id, initial_prompt: None });
                self.status = format!("Opening chat for bot {id}");
            } else {
                self.status = "Opened the bot from a notification".to_string();
            }
            self.select_tab(MainTab::Bots, cx);
        } else if let Some(item_id) = key.strip_prefix("item:") {
            let id = item_id.to_string();
            if self.plugins.bots.update(cx, |v, cx| v.focus_item(&id, cx)).is_some() {
                self.select_tab(MainTab::Bots, cx);
                self.status = "Opened the bot task from a notification".to_string();
            }
        } else if let Some((run_id, step_id)) = parse_workflow_attention_key(key) {
            self.plugins.workflows.update(cx, |v, cx| v.open_run(run_id, step_id, cx));
            self.select_tab(MainTab::Workflows, cx);
            self.status = format!("Opened workflow {run_id} from a notification");
        } else if key.starts_with("workflow:") {
            self.plugins.refresh(PluginSurface::Workflows, cx);
            self.select_tab(MainTab::Workflows, cx);
            self.status = "Opened Workflows from a notification".to_string();
        } else {
            let tab_id = key.strip_prefix("session:").unwrap_or(key);
            let is_chat = self.workspace.state.sessions.iter().any(|s| s.id == tab_id && s.surface.as_deref() == Some("chat"));
            if is_chat {
                if !self.chat.update(cx, |c, cx| c.focus_session(tab_id, cx)) {
                    self.pending_chat_open = Some(tab_id.to_string());
                }
                self.select_tab(MainTab::Chat, cx);
            } else if self.chat.update(cx, |c, cx| c.focus_session(tab_id, cx)) {
                self.select_tab(MainTab::Chat, cx);
            } else if self.workspace.state.sessions.iter().any(|s| s.id == tab_id) {
                self.show_session(tab_id, cx);
            }
        }
        self.pending_window_activation = true;
    }

    fn apply_host_notice(&mut self, notice: HostNotice, cx: &mut Context<Self>) {
        match notice {
            HostNotice::StateError(Some(message)) => {
                let text = host_events::state_warning_text(&message);
                self.state_warning = Some(text.clone());
                self.status = text;
                self.set_toast("Workspace state error", true);
            }
            HostNotice::StateError(None) => {
                if self.state_warning.take().is_some() {
                    self.status = "Workspace state recovered".to_string();
                    self.set_toast("Workspace state recovered", false);
                }
            }
            HostNotice::PtyExit { session_id, exit_code } => {
                if let Some(tab) = self.terminals.get_mut(&session_id) {
                    tab.status = TerminalStatus::Exited { code: exit_code };
                    self.status = tab.status.message();
                }
                self.chat.update(cx, |c, cx| c.close_terminal_follow(&session_id, cx));
            }
            HostNotice::GitProject { project_id } => self.refresh_git_meta(project_id),
            HostNotice::NotifyActivated(key) => self.handle_notice_activated(&key, cx),
            HostNotice::PluginEvent { plugin_id, event, payload } => {
                match PluginSurface::from_plugin_id(&plugin_id) {
                    Some(PluginSurface::Bots) => {
                        if event == "changed" && payload.get("reason").and_then(serde_json::Value::as_str) == Some("memory_snapshot_undone") {
                            self.status = "Memory restored from snapshot".to_string();
                        }
                        if let Some(external) = BotsExternalEvent::from_plugin_event(&event, &payload) {
                            let wake = match &external {
                                BotsExternalEvent::Wake(w) if !w.delivered => Some((w.bot_id.clone(), w.session_id.clone())),
                                _ => None,
                            };
                            self.plugins.bots.update(cx, |v, cx| v.push_external_event(external, cx));
                            if let Some(wake) = wake {
                                if !self.pending_bot_wakes.contains(&wake) {
                                    self.pending_bot_wakes.push(wake);
                                }
                            }
                        }
                    }
                    Some(PluginSurface::Workflows) if event == "attention" => {
                        self.handle_workflow_attention(&payload, cx);
                    }
                    _ => {}
                }
                self.refresh_plugin_surfaces(cx);
            }
            HostNotice::OrchRefresh { .. } => {
                self.refresh_plugin_surfaces(cx);
                self.sync_bot_workers(cx);
                let review_worker_id = self
                    .review
                    .read(cx)
                    .state()
                    .target_worker_id()
                    .map(str::to_string);
                if let Some(wid) = review_worker_id {
                    let active = self.orch.read(cx).worker(&wid).map(|w| w.status.is_active());
                    self.review.update(cx, |view, cx| {
                        view.mark_snapshot_stale(cx);
                        view.set_worker_is_active(active, cx);
                    });
                }
            }
            HostNotice::CloseRequested => self.pending_exit_request = true,
        }
        cx.notify();
    }

    fn refresh_plugin_surfaces(&mut self, cx: &mut Context<Self>) {
        self.plugins.refresh_all(cx);
        cx.notify();
    }

    pub(super) fn handle_orch_event(&mut self, event: &OrchestrationUiEvent, cx: &mut Context<Self>) {
        let OrchestrationUiEvent::Action(action) = event;
        match action.clone() {
            OrchestrationUiAction::OpenWorker { worker_id } => self.status = format!("Viewing worker {worker_id}"),
            OrchestrationUiAction::OpenWorkerReview { worker_id } => {
                self.status = format!("Reviewing worker {worker_id}");
                self.open_worker_review(&worker_id, cx);
            }
            OrchestrationUiAction::OpenWorkerMerge { worker_id } => {
                self.status = format!("Merging worker {worker_id}");
                self.open_worker_review(&worker_id, cx);
                self.review.update(cx, |view, cx| view.open_merge_panel(cx));
            }
            OrchestrationUiAction::SetWorkerOverlayMode { worker_id, mode } => {
                if mode == WorkerOverlayMode::Review {
                    self.status = format!("Reviewing worker {worker_id}");
                    self.open_worker_review(&worker_id, cx);
                } else {
                    self.status = format!("Viewing worker {worker_id}");
                }
            }
            OrchestrationUiAction::CloseWorker | OrchestrationUiAction::CloseSummary | OrchestrationUiAction::Cancel => {}
            OrchestrationUiAction::OpenSummary { session_id } => self.status = format!("Workers summary for {session_id}"),
            OrchestrationUiAction::OpenWorktreePath { path, .. } => self.open_path_status(&path),
            OrchestrationUiAction::StopWorker { worker_id } => {
                let key = format!("stop:{worker_id}");
                self.run_orch_ui_task(
                    key,
                    Some(format!("Stopping worker {worker_id}…")),
                    move || mt_core::orchestration::stop_worker(&worker_id),
                    |view, result, cx| {
                        view.status = match &result {
                            Ok(w) => format!("Stopped {}", w.title),
                            Err(e) => format!("Stop worker failed: {e}"),
                        };
                        view.orch.update(cx, |ui, cx| {
                            ui.apply_stop_result(result);
                            ui.request_refresh(cx);
                        });
                    },
                    cx,
                );
            }
            OrchestrationUiAction::StopAll { parent_session_id } => {
                let key = format!("stop_all:{parent_session_id}");
                self.run_orch_ui_task(
                    key,
                    Some("Stopping all workers…".to_string()),
                    move || mt_core::orchestration::stop_all(&parent_session_id),
                    |view, stopped, cx| {
                        view.status = format!("Stopped {} worker(s)", stopped.len());
                        view.orch.update(cx, |ui, cx| {
                            ui.apply_stop_all_result(stopped);
                            ui.request_refresh(cx);
                        });
                    },
                    cx,
                );
            }
            OrchestrationUiAction::CloseGroup { worker_ids, .. } => {
                self.run_orch_ui_task(
                    "close_group".to_string(),
                    Some("Closing workers…".to_string()),
                    move || mt_core::orchestration::close_workers(&worker_ids),
                    |view, closed, cx| {
                        view.status = format!("Closed {closed} worker(s)");
                        view.orch.update(cx, |ui, cx| ui.request_refresh(cx));
                        view.sync_bot_workers(cx);
                    },
                    cx,
                );
            }
            OrchestrationUiAction::ResumeWorker { worker_id } => {
                let key = format!("resume:{worker_id}");
                if !self.orch_pending_actions.try_begin(&key) {
                    self.status = format!("Resume already in progress for worker {worker_id}");
                } else {
                    let call_id = worker_id.clone();
                    let ok = self.spawn_orch_outcome(move || {
                        let result = mt_core::orchestration::resume_worker(&call_id, None);
                        OrchOutcome::Resume { worker_id: call_id, result }
                    });
                    self.status = if ok {
                        "Resuming worker…".to_string()
                    } else {
                        self.orch_pending_actions.finish(&key);
                        "Resume failed: background runtime is unavailable".to_string()
                    };
                }
            }
            OrchestrationUiAction::ResetCircuitBreaker { parent_session_id } => {
                let key = format!("breaker:{parent_session_id}");
                self.run_orch_ui_task(
                    key,
                    Some("Resetting circuit breaker…".to_string()),
                    move || {
                        let changed = mt_core::orchestration::reset_circuit_breaker(&parent_session_id);
                        (parent_session_id, changed)
                    },
                    |view, (parent_session_id, changed), cx| {
                        view.orch.update(cx, |ui, _| ui.apply_breaker_reset(&parent_session_id, changed));
                        view.status = "Reset orchestration circuit breaker".to_string();
                    },
                    cx,
                );
            }
            OrchestrationUiAction::DecideGate { task_id, approved, note } => {
                self.spawn_orch_outcome(move || OrchOutcome::Gate {
                    result: mt_core::orchestration::decide_gate(&task_id, approved, note.as_deref()),
                });
            }
            OrchestrationUiAction::WorktreeMerge { worker_id } => {
                if self.spawn_orch_outcome(move || {
                    let result = mt_core::orchestration::worktree_merge(&worker_id);
                    OrchOutcome::Merge { worker_id, result }
                }) {
                    self.status = "Merging worker worktree…".to_string();
                }
            }
            OrchestrationUiAction::WorktreeClean { worker_id, force } => {
                self.spawn_orch_outcome(move || {
                    let result = mt_core::orchestration::worktree_clean(&worker_id, force);
                    OrchOutcome::Clean { worker_id, force, result }
                });
            }
            OrchestrationUiAction::SendResultToChat { parent_session_id, formatted_prompt } => {
                if self.terminals.get(&parent_session_id).is_some_and(|t| t.started) {
                    self.pty_client.write(&parent_session_id, &format!("{formatted_prompt}\r"));
                } else if !self.chat.update(cx, |c, cx| c.send_prompt_to_session(&parent_session_id, &formatted_prompt, cx)) {
                    self.pending_orch_prompts.push((parent_session_id.clone(), formatted_prompt));
                }
                self.run_orch_ui_task(
                    format!("dismiss:{parent_session_id}"),
                    None,
                    move || {
                        let _ = mt_core::orchestration::dismiss_notices(&parent_session_id);
                        parent_session_id
                    },
                    |view, parent_session_id, cx| {
                        view.orch.update(cx, |ui, _| ui.confirm_notice_sent(&parent_session_id));
                        view.status = "Sent orchestration result to chat".to_string();
                    },
                    cx,
                );
            }
            OrchestrationUiAction::DismissNotices { parent_session_id } => {
                self.run_orch_ui_task(
                    format!("dismiss:{parent_session_id}"),
                    None,
                    move || {
                        let _ = mt_core::orchestration::dismiss_notices(&parent_session_id);
                        parent_session_id
                    },
                    |view, parent_session_id, cx| {
                        view.orch.update(cx, |ui, _| ui.confirm_notice_sent(&parent_session_id));
                    },
                    cx,
                );
            }
            OrchestrationUiAction::Refresh => self.orch.update(cx, |ui, cx| ui.request_refresh(cx)),
        }
        cx.notify();
    }

    fn handle_bots_event(&mut self, event: BotsViewEvent, cx: &mut Context<Self>) {
        match event {
            BotsViewEvent::OpenBotsTab => self.select_tab(MainTab::Bots, cx),
            BotsViewEvent::CloseBotChat { session_id } => {
                if self.pending_bot_chat.as_ref().is_some_and(|p| p.session_id == session_id) {
                    self.pending_bot_chat = None;
                }
                self.pending_bot_wakes.retain(|(_, sid)| sid != &session_id);
                self.close_bots_chat_session(&session_id, cx);
            }
            BotsViewEvent::OpenBotChat { bot_id, session_id } => {
                self.attention.mark_read(&AttentionKey::bot(bot_id.clone()));
                let initial_prompt = self
                    .pending_bot_chat
                    .as_ref()
                    .filter(|p| p.bot_id == bot_id && p.session_id == session_id)
                    .and_then(|p| p.initial_prompt.clone());
                self.pending_bot_chat = Some(BotChatRequest { bot_id: bot_id.clone(), session_id, initial_prompt });
                self.select_tab(MainTab::Bots, cx);
                self.status = format!("Opening chat for bot {bot_id}");
            }
            BotsViewEvent::ContinueInChat { bot_id, session_id, text, .. } => {
                self.attention.mark_read(&AttentionKey::bot(bot_id.clone()));
                self.pending_bot_chat = Some(BotChatRequest {
                    bot_id: bot_id.clone(),
                    session_id,
                    initial_prompt: text.filter(|t| !t.trim().is_empty()),
                });
                self.select_tab(MainTab::Bots, cx);
                self.status = format!("Continuing bot {bot_id} in chat");
            }
            BotsViewEvent::Takeover { bot_id, .. } => self.status = format!("Handed the project to bot {bot_id}"),
            BotsViewEvent::OpenPath(path) => self.open_path_status(&path),
            BotsViewEvent::OpenUrl(url) => self.open_url_status(&url),
            BotsViewEvent::Toast { message, error } => {
                self.status = message.clone();
                self.set_toast(message, error);
            }
            BotsViewEvent::AttentionNeedsYou { bot_id, item_id, title } => {
                let (bot_name, on_screen) = self
                    .plugins
                    .bots
                    .read(cx, |v| {
                        let name = v.state().snapshot.bots.iter().find(|b| b.id == bot_id).map_or_else(|| "A bot".to_string(), |b| b.name.clone());
                        (name, self.active_tab == MainTab::Bots && self.window_focused && v.bot_on_screen(&bot_id))
                    })
                    .unwrap_or_else(|| ("A bot".to_string(), false));
                self.deliver_notice_request(
                    NotifyRequest {
                        kind: NotifyKind::NeedsInput,
                        key: AttentionKey::item(item_id),
                        title: format!("{bot_name} needs you"),
                        body: title,
                        on_screen,
                        settings: self.settings.notifications.clone(),
                        now: notify::now_ms(),
                    },
                    cx,
                );
            }
            BotsViewEvent::ThreadActivity { bot_id, session_id, working } => {
                let key = format!("{bot_id}:{session_id}");
                if working { self.bot_thread_working.insert(key); } else { self.bot_thread_working.remove(&key); }
            }
            BotsViewEvent::WorkerAction { worker_id, action, .. } => self.handle_bot_worker_action(&worker_id, &action, cx),
            BotsViewEvent::OpenWorker { worker_id } => {
                self.orch.update(cx, |ui, cx| {
                    ui.request_refresh(cx);
                    ui.fire_action(OrchestrationUiAction::OpenWorker { worker_id }, cx);
                });
            }
            BotsViewEvent::SnapshotUpdated => self.warm_bot_soul_cache(None, cx),
        }
        self.drain_bot_thread_notices(cx);
        cx.notify();
    }

    /// Preload bot `SOUL.md` persona descriptions off the UI thread into
    /// `BotsUiState`'s shared soul cache. `chat_persona` itself only reads memory
    /// so it never blocks on disk IO during render or event handling.
    pub(super) fn warm_bot_soul_cache(&mut self, bot_id: Option<&str>, cx: &mut Context<Self>) {
        let Some(bots) = self.plugins.bots.cloned() else { return };
        let (cache, batch) = bots.read(cx).state().reserve_soul_prefetch(bot_id);
        if batch.is_empty() {
            return;
        }
        let task = cx.background_executor().spawn(async move {
            for (bot_id, soul_path) in batch {
                mt_gpui_bots::BotsUiState::fill_shared_soul_file(&cache, &bot_id, &soul_path);
            }
        });
        cx.spawn(async move |this, cx| {
            task.await;
            let _ = this.update(cx, |_view, cx| cx.notify());
        })
        .detach();
    }

    fn drain_bot_thread_notices(&mut self, cx: &mut Context<Self>) {
        let Some(bots) = self.plugins.bots.cloned() else { return };
        for notice in bots.update(cx, |v, _| v.take_thread_notices()) {
            let title = match bots.read(cx).thread_context(&notice.bot_id, &notice.session_id) {
                Some(c) if !c.title.is_empty() && c.title_auto.is_some() => format!("{} · {}", c.bot_name, c.title),
                Some(c) => c.bot_name,
                None => notice.bot_id.clone(),
            };
            let on_screen = self.chat_workspace_visible(cx)
                && self.window_focused
                && self.chat.read(cx).active_tab_id().as_deref() == Some(notice.session_id.as_str());
            self.deliver_notice_request(
                NotifyRequest {
                    kind: match notice.kind {
                        BotThreadNoticeKind::NeedsInput => NotifyKind::NeedsInput,
                        BotThreadNoticeKind::Done => NotifyKind::Done,
                    },
                    key: AttentionKey::bot(notice.bot_id),
                    title,
                    body: notice.body.to_string(),
                    on_screen,
                    settings: self.settings.notifications.clone(),
                    now: notify::now_ms(),
                },
                cx,
            );
        }
    }

    fn deliver_notice_request(&mut self, request: NotifyRequest, cx: &mut Context<Self>) {
        let Some(notice) = self.attention.note(&request) else { return };
        let mut sink = self.os_sink();
        notify::deliver(&notice, &mut sink);
        if notice.flash && self.window_focused {
            self.status = format!("{}: {}", notice.title, notice.body);
        }
        cx.notify();
    }

    fn handle_bot_worker_action(&mut self, worker_id: &str, action: &str, cx: &mut Context<Self>) {
        let Ok(handle) = self.bridge.handle() else {
            self.status = "Worker action failed: background runtime is unavailable".to_string();
            cx.notify();
            return;
        };
        let (sender, worker_id, action) = (self.bridge.sender(), worker_id.to_string(), action.to_string());
        drop(handle.spawn_blocking(move || {
            let outcome = match action.as_str() {
                "diff" => mt_core::orchestration::worktree_diff(&worker_id).map(|s| {
                    format!("Worker diff: {} file(s) changed{}", s.changed_files.len(), if s.truncated { " (truncated)" } else { "" })
                }),
                "merge" => mt_core::orchestration::worktree_merge(&worker_id).map(|r| {
                    if r.merged { "Worker worktree merged".to_string() } else { format!("Merge failed: {}", r.message) }
                }),
                "clean" => mt_core::orchestration::worktree_clean(&worker_id, false).map(|_| "Worker worktree cleaned".to_string()),
                "stop" => mt_core::orchestration::stop_worker(&worker_id).map(|_| "Worker stopped".to_string()),
                other => Err(format!("Unknown worker action: {other}")),
            };
            let text = outcome.unwrap_or_else(|e| format!("Worker {action} failed: {e}"));
            let _ = sender.send(AppMessage::Status(text));
        }));
        self.refresh_plugin_surfaces(cx);
        cx.notify();
    }

    pub(super) fn handle_workflows_event(&mut self, event: &WorkflowsViewEvent, cx: &mut Context<Self>) {
        match event {
            WorkflowsViewEvent::OpenPath(path) => self.open_path_status(path),
            WorkflowsViewEvent::RevealPath(path) => {
                self.status = if mt_core::openers::reveal_path(path) {
                    format!("Revealed {path}")
                } else {
                    format!("Could not reveal {path}")
                };
            }
            WorkflowsViewEvent::OpenStepChat { step_id, session_id, .. } => {
                if session_id.as_deref().is_some_and(|id| self.chat.update(cx, |c, cx| c.focus_session(id, cx))) {
                    self.select_tab(MainTab::Chat, cx);
                    self.status = format!("Opened workflow step {step_id} chat");
                } else {
                    self.status = format!("Opening workflow step {step_id} chat");
                }
            }
            WorkflowsViewEvent::ShowWorkspace => self.select_tab(MainTab::Workflows, cx),
        }
        cx.notify();
    }

    pub(super) fn handle_groups_event(&mut self, event: &GroupsViewEvent, cx: &mut Context<Self>) {
        self.select_tab(MainTab::Groups, cx);
        self.status = match event {
            GroupsViewEvent::GroupSelected { group_id } => format!("Selected group {group_id}"),
            GroupsViewEvent::CreateGroupRequested => "Create a new group".to_string(),
        };
        cx.notify();
    }

    pub(super) fn set_toast(&mut self, text: impl Into<String>, error: bool) {
        self.toast = Some(ToastMessage { text: text.into(), error, at: Instant::now() });
    }

    pub(super) fn report_save_failure(&mut self, error: String) {
        self.status = format!("Workspace save failed: {error}");
        self.state_warning = Some(format!("Could not save workspace: {error}"));
        self.save_error_active = true;
        self.set_toast("Workspace save failed", true);
    }

    pub(super) fn load_shells_and_openers(&mut self) {
        let Ok(handle) = self.bridge.handle() else { return };
        let (sender, preferred_shell) = (self.bridge.sender(), self.settings.shell.clone());
        let sender2 = sender.clone();
        drop(handle.spawn_blocking(move || {
            let default = mt_core::shell::default_shell();
            let mut list: Vec<ShellEntry> = mt_core::shell::list_shells()
                .into_iter()
                .map(|s| ShellEntry { path: s.path, label: s.label })
                .collect();
            let wanted = preferred_shell.as_deref().unwrap_or(default.as_str());
            if let Some(i) = list.iter().position(|s| s.path == wanted) {
                if i > 0 {
                    let first = list.remove(i);
                    list.insert(0, first);
                }
            } else if !wanted.trim().is_empty() {
                let label = std::path::Path::new(wanted)
                    .file_name()
                    .map_or_else(|| wanted.to_string(), |n| n.to_string_lossy().into_owned());
                list.insert(0, ShellEntry { path: wanted.to_string(), label });
            }
            let _ = sender.send(AppMessage::Shells(list));
        }));
        drop(handle.spawn_blocking(move || {
            let all = mt_core::openers::list_openers();
            let openers = all.iter().map(|o| OpenerEntry { id: o.id.clone(), label: o.label.clone() }).collect();
            let file_openers = all.into_iter().filter(|o| o.files).map(|o| LinkOpenEditor { id: o.id, label: o.label }).collect();
            let _ = sender2.send(AppMessage::Openers(openers));
            let _ = sender2.send(AppMessage::FileOpeners(file_openers));
        }));
    }

    fn handle_terminal_created(&mut self, session_id: &str, result: Result<i64, String>, cx: &mut Context<Self>) {
        let Some(view) = self.terminals.get(session_id).map(|t| t.view.clone()) else { return };
        match result {
            Ok(pid) => {
                let was_starting = self.terminals.get_mut(session_id).is_some_and(|tab| {
                    let s = matches!(tab.status, TerminalStatus::Starting);
                    if s { tab.status = TerminalStatus::Running { pid }; }
                    s
                });
                if !was_starting { return; }
                self.status = format!("Terminal running (pid {pid})");
                let (cols, rows) = {
                    let t = view.read(cx);
                    (t.terminal().cols(), t.terminal().rows())
                };
                self.pty_client.resize(session_id, clamp_dimension(cols), clamp_dimension(rows));
                if let Ok(handle) = self.bridge.handle() {
                    let (client, sender) = (Arc::clone(&self.pty_client), self.bridge.sender());
                    drop(handle.spawn_blocking(move || {
                        let titles = client.titles().into_iter().map(|info| {
                            let st = info.last_status.map(|s| mt_gpui_terminal::agent_state::ProgramStatus {
                                state: s.state,
                                app: s.app,
                                kind: s.kind,
                            });
                            (info.id, info.last_title, st)
                        }).collect();
                        let _ = sender.send(AppMessage::PtyTitles(titles));
                    }));
                }
                if !self.e2e_command_sent {
                    if let Ok(cmd) = std::env::var("MT_GPUI_E2E_TERMINAL_CMD") {
                        let cmd = cmd.trim();
                        if !cmd.is_empty() {
                            self.pty_client.write(session_id, &format!("{cmd}\r"));
                            self.e2e_command_sent = true;
                        }
                    }
                }
            }
            Err(error) => {
                if let Some(tab) = self.terminals.get_mut(session_id) {
                    if matches!(tab.status, TerminalStatus::Starting) {
                        tab.status = TerminalStatus::Failed(error.clone());
                        self.status = format!("Terminal failed: {error}");
                        mt_core::log::log("pty", "gpui terminal create failed", Some(&error));
                        self.chat.update(cx, |c, cx| c.close_terminal_follow(session_id, cx));
                    }
                }
            }
        }
    }

    fn apply_pty_titles(
        &mut self,
        titles: Vec<(String, String, Option<mt_gpui_terminal::agent_state::ProgramStatus>)>,
        cx: &mut Context<Self>,
    ) {
        for (id, last_title, last_status) in titles {
            if let Some(status) = last_status { self.feed_session_program_status(&id, status, cx); }
            if !last_title.trim().is_empty() { let _ = self.feed_session_title(&id, &last_title, cx); }
        }
    }

    fn feed_session_program_status(
        &mut self, session_id: &str,
        converted: mt_gpui_terminal::agent_state::ProgramStatus, cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.terminals.get(session_id).map(|t| t.view.clone()) {
            view.update(cx, |v, cx| v.note_program_status(converted, cx));
            return;
        }
        if let Some((prev, next)) = self.update_background_tracker(session_id, |t| t.note_program_status(converted, false)) {
            self.deliver_terminal_agent_signals(session_id, prev.as_ref(), &next, cx);
        }
    }

    fn update_live_title(&mut self, session_id: &str, title: String) -> bool {
        if self.live_titles.get(session_id).map(String::as_str) == Some(title.as_str()) { return false; }
        self.live_titles.insert(session_id.to_string(), title);
        true
    }

    fn feed_session_title(&mut self, session_id: &str, raw_title: &str, cx: &mut Context<Self>) -> bool {
        let trimmed = raw_title.trim();
        if trimmed.is_empty() { return false; }
        if let Some(view) = self.terminals.get(session_id).map(|t| t.view.clone()) {
            view.update(cx, |v, cx| v.note_external_title(trimmed, cx));
            let display = view.read(cx).agent_status().label.unwrap_or_else(|| trimmed.to_string());
            let mut changed = self.update_live_title(session_id, display.clone());
            if let Some(tab) = self.terminals.get_mut(session_id) {
                if tab.title.as_deref() != Some(display.as_str()) { tab.title = Some(display); changed = true; }
            }
            return changed;
        }
        let strip = || {
            let s = mt_gpui_terminal::agent_state::strip_state_prefix(trimmed);
            (!s.is_empty() && !mt_gpui_terminal::agent_state::is_shell_title(&s, None)).then_some(s)
        };
        if let Some((prev, next)) = self.update_background_tracker(session_id, |t| t.note_title(trimmed, false)) {
            let next_title = next.label.clone().or_else(|| {
                (!mt_gpui_terminal::agent_state::is_shell_title(trimmed, None)).then(strip).flatten()
            });
            let changed = next_title.is_some_and(|t| self.update_live_title(session_id, t));
            self.deliver_terminal_agent_signals(session_id, prev.as_ref(), &next, cx);
            return changed;
        }
        strip().is_some_and(|t| self.update_live_title(session_id, t))
    }

    fn update_background_tracker<F>(
        &mut self,
        session_id: &str,
        mutate: F,
    ) -> Option<(Option<AgentStatusSnapshot>, AgentStatusSnapshot)>
    where
        F: FnOnce(&mut mt_gpui_terminal::agent_state::AgentStatusTracker) -> bool,
    {
        let session = self
            .workspace
            .state
            .sessions
            .iter()
            .find(|s| s.id == session_id && s.surface.as_deref() != Some("chat"))
            .cloned()?;
        let tracker = self.background_agent_trackers.entry(session_id.to_string()).or_insert_with(|| {
            let mut t = mt_gpui_terminal::agent_state::AgentStatusTracker::new();
            t.set_command(session.command.clone());
            t.set_session(mt_gpui_terminal::agent_state::SessionNaming {
                title: (!session.title.is_empty()).then_some(session.title.clone()),
                cwd: (!session.cwd.is_empty()).then_some(session.cwd.clone()),
            });
            t
        });
        let previous = Some(tracker.snapshot());
        let changed = mutate(tracker);
        let next = tracker.snapshot();
        changed.then_some((previous, next))
    }

    fn handle_workflow_attention(&mut self, payload: &serde_json::Value, cx: &mut Context<Self>) {
        let Some(event) = parse_workflow_attention_event(payload) else { return };
        let kind = if event.kind == "done" { NotifyKind::Done } else { NotifyKind::NeedsInput };
        let raw_key = workflow_attention_key(&event.run_id, &event.step_id);
        self.deliver_notice_request(
            NotifyRequest {
                kind,
                key: AttentionKey::parse(&raw_key),
                title: event.title,
                body: event.body,
                on_screen: self.active_tab == MainTab::Workflows && self.window_focused,
                settings: self.settings.notifications.clone(),
                now: notify::now_ms(),
            },
            cx,
        );
    }

    pub(super) fn handle_pty_event(&mut self, event: PtyEvent, cx: &mut Context<Self>) {
        match event {
            PtyEvent::Data(payload) => {
                let chars = payload.data.encode_utf16().count() as u32;
                let replay = payload.replay == Some(true);
                if let Some(s) = payload.status {
                    let converted = mt_gpui_terminal::agent_state::ProgramStatus { state: s.state, app: s.app, kind: s.kind };
                    self.feed_session_program_status(&payload.id, converted, cx);
                }
                if let Some(view) = self.terminals.get(&payload.id).map(|t| t.view.clone()) {
                    let bytes = payload.data.as_bytes();
                    view.update(cx, |v, cx| {
                        if let Some(alt) = payload.alt_screen { v.set_alternate_screen(alt, cx); }
                        if replay { v.feed_replay(bytes, cx); } else { v.feed(bytes, cx); }
                    });
                } else if !replay && !payload.data.is_empty() {
                    if let Some((prev, next)) = self.update_background_tracker(&payload.id, |t| t.note_output(false)) {
                        self.deliver_terminal_agent_signals(&payload.id, prev.as_ref(), &next, cx);
                    }
                }
                let title_changed = payload.last_title.is_some_and(|title| self.feed_session_title(&payload.id, &title, cx));
                self.pty_client.ack(&payload.id, chars);
                if title_changed { cx.notify(); }
            }
            PtyEvent::Exit(payload) => {
                self.background_agent_trackers.remove(&payload.id);
                let Some(tab) = self.terminals.get_mut(&payload.id) else { return };
                tab.status = TerminalStatus::Exited { code: payload.exit_code };
                self.status = tab.status.message();
                self.chat.update(cx, |c, cx| c.close_terminal_follow(&payload.id, cx));
                cx.notify();
            }
        }
    }

    fn handle_terminal_event(&mut self, session_id: &str, event: &TerminalViewEvent, cx: &mut Context<Self>) {
        match event {
            TerminalViewEvent::Input(bytes) | TerminalViewEvent::PtyReply(bytes) => {
                if !bytes.is_empty() {
                    self.pty_client.write(session_id, &bytes_to_pty_string(bytes));
                }
            }
            TerminalViewEvent::Resize { cols, rows } => {
                self.pty_client.resize(session_id, clamp_dimension(*cols), clamp_dimension(*rows));
            }
            TerminalViewEvent::Title(title) => {
                let cwd = self.terminals.get_mut(session_id).map(|tab| {
                    tab.title = Some(title.clone());
                    tab.cwd.clone()
                });
                if let Some(cwd) = cwd {
                    self.sync_terminal_naming(session_id, cwd, false, cx);
                }
                cx.notify();
            }
            TerminalViewEvent::ResetTitle => {
                let cwd = self.terminals.get_mut(session_id).and_then(|tab| {
                    tab.title = None;
                    tab.cwd.clone()
                });
                self.sync_terminal_naming(session_id, cwd, false, cx);
                cx.notify();
            }
            TerminalViewEvent::Cwd(cwd) => {
                if let Some(tab) = self.terminals.get_mut(session_id) {
                    tab.cwd = Some(cwd.clone());
                }
                self.sync_terminal_naming(session_id, Some(cwd.clone()), true, cx);
                cx.notify();
            }
            TerminalViewEvent::Bell => {}
            TerminalViewEvent::ClipboardStore(text) => {
                self.copy_text_to_clipboard(text, "Copied to clipboard");
                cx.notify();
            }
            TerminalViewEvent::OpenLink { target, shift } => self.open_link_target(target, *shift, cx),
        }
    }

    pub(super) fn handle_chat_event(&mut self, event: &ChatWorkspaceEvent, cx: &mut Context<Self>) {
        match event {
            ChatWorkspaceEvent::OpenLink(url) => self.open_url_status(url),
            ChatWorkspaceEvent::OpenFile { path, line, column } => self.open_file_link_async(path, *line, *column, false),
            ChatWorkspaceEvent::OpenFileMenu { path, line, column, x, y, ctrl, shift } => {
                if *ctrl {
                    self.open_file_link_async(path, *line, *column, *shift);
                } else {
                    let meta = std::fs::metadata(path);
                    self.open_context_menu(
                        ContextTarget::ChatFileLink {
                            path: path.clone(),
                            line: *line,
                            column: *column,
                            is_directory: meta.as_ref().is_ok_and(|m| m.is_dir()),
                            missing: meta.is_err(),
                            editors: self.file_openers.clone(),
                            reviewer_enabled: self.settings.plugins.pptx_reviewer,
                        },
                        (*x as f32, *y as f32),
                        cx,
                    );
                }
            }
            ChatWorkspaceEvent::Attention { tab_id, kind, title, body } => {
                self.handle_chat_attention(tab_id, *kind, title.clone(), body.clone(), cx);
            }
            ChatWorkspaceEvent::ActiveSessionChanged(tab_id) => {
                self.attention.mark_read(&notify::session_attention_key(tab_id));
                if !self.chat.read(cx).active_is_bot() {
                    self.active_chat_session = Some(tab_id.clone());
                }
            }
            ChatWorkspaceEvent::SessionsChanged => {
                self.sync_chat_sessions_to_state(cx);
                self.persist_state();
            }
            ChatWorkspaceEvent::SwitchToTerminal { tab_id, following } => {
                if *following { self.show_session(tab_id, cx); } else { self.switch_chat_tab_to_terminal(tab_id, cx); }
            }
            ChatWorkspaceEvent::TabContextMenu { tab_id, x, y } => {
                self.open_chat_tab_context(tab_id, (*x as f32, *y as f32), cx);
            }
            ChatWorkspaceEvent::ResetBotMain { bot_id } => {
                self.plugins.bots.update(cx, |v, cx| v.reset_main_session(bot_id, cx));
                self.select_tab(MainTab::Bots, cx);
            }
            ChatWorkspaceEvent::OpenBotThread { bot_id, thread_id } => {
                self.pending_bot_chat = Some(BotChatRequest {
                    bot_id: bot_id.clone(),
                    session_id: thread_id.clone(),
                    initial_prompt: None,
                });
                self.plugins.bots.update(cx, |v, cx| v.open_history_thread(bot_id, thread_id, cx));
                self.select_tab(MainTab::Bots, cx);
                self.status = format!("Opening bot thread {thread_id}");
            }
            ChatWorkspaceEvent::PersistBotBinding { bot_id, thread_id, conversation_id, title, title_auto } => {
                let conv = conversation_id.as_deref().filter(|v| !v.trim().is_empty());
                if let Some(Err(err)) = self.plugins.bots.read(cx, |b| b.persist_thread_binding_opt_sync(bot_id, thread_id, conv, title, *title_auto)) {
                    mt_core::log::log("bots", "persist bot binding failed", Some(&err));
                }
            }
            ChatWorkspaceEvent::OpenReview { tab_id, cwd } => {
                self.open_workspace_review(tab_id.clone(), cwd.clone(), cx);
            }
            ChatWorkspaceEvent::OpenPptxReviewer => self.pick_presentation_to_review(cx),
        }
        cx.notify();
    }

    fn flush_bot_wakes(&mut self, thread_id: &str, cx: &mut Context<Self>) {
        let Some(bots) = self.plugins.bots.cloned() else { return };
        if !self.chat.read(cx).has_bot_session(thread_id) { return; }
        let wakes = bots.update(cx, |v, cx| v.take_pending_wakes(thread_id, cx));
        if wakes.is_empty() { return; }
        let mut remaining = Vec::new();
        for wake in wakes {
            let ok = self.chat.update(cx, |c, cx| c.deliver_prompt_to_bot_session_background(&wake.session_id, &wake.prompt, cx));
            if !ok { remaining.push(wake); }
        }
        if !remaining.is_empty() {
            bots.update(cx, |v, cx| {
                for wake in remaining {
                    v.push_external_event(BotsExternalEvent::Wake(wake), cx);
                }
            });
        }
    }

    fn build_bot_launch(
        &mut self,
        bots: &Entity<BotsView>,
        ctx: &mt_gpui_bots::BotThreadContext,
        initial_prompt: Option<String>,
        cx: &mut Context<Self>,
    ) -> BotChatLaunch {
        self.warm_bot_soul_cache(Some(&ctx.bot_id), cx);
        let persona = bots.read(cx).chat_persona(&ctx.bot_id).map(|p| mt_gpui_chat::view::ChatPersona {
            name: p.name,
            role: p.role,
            avatar: p.avatar,
            accent_color: format!("{:?}", p.accent_color).to_lowercase(),
            subtitle: p.subtitle,
        });
        BotChatLaunch {
            bot_id: ctx.bot_id.clone(),
            bot_name: ctx.bot_name.clone(),
            agent: ctx.agent.clone(),
            cwd: ctx.cwd.clone(),
            title: ctx.title.clone(),
            title_auto: ctx.title_auto,
            is_main: ctx.is_main,
            thread_id: ctx.thread_id.clone(),
            conversation_id: ctx.conversation_id.clone(),
            provider: ctx.provider.clone(),
            model: ctx.model.clone(),
            effort: ctx.effort.clone(),
            permission: ctx.permission.clone(),
            initial_prompt,
            persona,
            worker_id: ctx.worker_id.clone(),
        }
    }

    fn handle_chat_attention(&mut self, tab_id: &str, kind: NotifyKind, title: String, body: String, cx: &mut Context<Self>) {
        let on_screen = self.chat_workspace_visible(cx)
            && self.window_focused
            && self.chat.read(cx).active_tab_id().as_deref() == Some(tab_id);
        let request = notify::chat_notice_request(tab_id, kind, title, body, on_screen, &self.settings.notifications, notify::now_ms());
        self.deliver_notice_request(request, cx);
    }

    pub(super) fn os_sink(&self) -> notify::OsNoticeSink {
        notify::OsNoticeSink {
            platform: self.platform.clone(),
            headless: self.smoke || headless_requested() || self.platform.is_headless(),
            window_focused: self.window_focused,
            sound_config: self.settings.sound_config(),
            sender: self.bridge.sender(),
        }
    }

    pub(super) fn chat_workspace_visible(&self, cx: &mut Context<Self>) -> bool {
        if self.workspace_review.is_some() { return false; }
        if self.active_tab == MainTab::Chat { return true; }
        if self.active_tab != MainTab::Bots { return false; }
        let bot_id = self.chat.read(cx).active_bot_id();
        bot_id.is_some() && self.plugins.bots.read(cx, |b| b.is_chat_slot_visible(bot_id.as_deref())).unwrap_or(false)
    }

    pub(super) fn clear_active_attention(&mut self, cx: &mut Context<Self>) {
        if self.chat_workspace_visible(cx) {
            if let Some(tab_id) = self.chat.read(cx).active_tab_id() {
                self.attention.mark_read(&notify::session_attention_key(&tab_id));
            }
        }
    }

    pub(super) fn positive_coord(value: Option<i64>) -> Option<i64> {
        value.filter(|&n| n > 0)
    }

    fn spawn_open_file(
        &self,
        path: &str,
        line: Option<i64>,
        column: Option<i64>,
        opener_id: Option<String>,
        fallback_default: bool,
    ) {
        let Ok(handle) = self.bridge.handle() else { return };
        let (path, line, column) = (path.to_string(), Self::positive_coord(line), Self::positive_coord(column));
        let label = format_file_label(&path, line, column);
        let (platform, sender) = (Arc::clone(&self.platform), self.bridge.sender());
        drop(handle.spawn_blocking(move || {
            let is_dir = std::fs::metadata(&path).is_ok_and(|m| m.is_dir());
            let opened = match opener_id.as_deref() {
                Some(id) if !is_dir => mt_core::openers::open_file_with(id, &path, line, column),
                _ => false,
            };
            let status = if opened {
                format!("Opened {label}")
            } else if fallback_default {
                match platform.open_path_default(&path) {
                    Ok(()) => format!("Opened {label}"),
                    Err(e) => format!("Open file failed: {e}"),
                }
            } else {
                format!("Could not open {label} with {}", opener_id.unwrap_or_default())
            };
            let _ = sender.send(AppMessage::LinkOpened(status));
        }));
    }

    pub(super) fn open_file_link_async(&mut self, path: &str, line: Option<i64>, column: Option<i64>, force_default: bool) {
        if super::pptx_reviewer::should_route_link_to_reviewer(
            path,
            force_default,
            self.settings.plugins.pptx_reviewer,
        ) {
            if let Ok(handle) = self.bridge.handle() {
                let target = std::path::PathBuf::from(path);
                let sender = self.bridge.sender();
                drop(handle.spawn_blocking(move || {
                    if std::fs::metadata(&target).is_ok_and(|m| m.is_file()) {
                        let _ = sender.send(AppMessage::PptxPicked(Some(target)));
                    } else {
                        let _ = sender.send(AppMessage::LinkOpened(format!(
                            "Presentation file not found: {}",
                            target.display()
                        )));
                    }
                }));
                return;
            }
        }
        let opener = (!force_default).then(|| self.file_openers.first().map(|e| e.id.clone())).flatten();
        self.spawn_open_file(path, line, column, opener, true);
    }

    pub(super) fn open_file_with_opener_async(&mut self, opener_id: &str, path: &str, line: Option<i64>, column: Option<i64>) {
        self.spawn_open_file(path, line, column, Some(opener_id.to_string()), true);
    }

    pub(super) fn reveal_path_async(&mut self, path: &str) {
        let Ok(handle) = self.bridge.handle() else { return };
        let (path, sender) = (path.to_string(), self.bridge.sender());
        drop(handle.spawn_blocking(move || {
            let status = if mt_core::openers::reveal_path(&path) {
                "Revealed in File Explorer"
            } else {
                "Could not reveal that file"
            };
            let _ = sender.send(AppMessage::Status(status.to_string()));
        }));
    }

    fn open_link_target(&mut self, target: &LinkTarget, shift: bool, cx: &mut Context<Self>) {
        match target {
            LinkTarget::Url { url } => self.open_url_status(url),
            LinkTarget::File { path, line, column } => self.open_file_link_async(path, *line, *column, shift),
        }
        cx.notify();
    }

    pub(super) fn ensure_terminal_view(&mut self, session_id: &str, cx: &mut Context<Self>) -> Entity<TerminalView> {
        if let Some(tab) = self.terminals.get(session_id) {
            return tab.view.clone();
        }
        let theme = *self.settings.theme.graphite();
        let font = self.settings.font_size as f32;
        let home = mt_core::paths::home_dir();
        let session = self.workspace.state.sessions.iter().find(|s| s.id == session_id).cloned();
        let link_cwd = session
            .as_ref()
            .map(|s| s.cwd.clone())
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| resolve_terminal_cwd(&self.groups, self.selected_project.as_deref(), &home));
        let base_title = session.as_ref().map(|s| s.title.clone()).filter(|t| !t.is_empty());
        let session_cwd = session.as_ref().map(|s| s.cwd.clone()).filter(|c| !c.is_empty());
        let command = session.as_ref().and_then(|s| s.command.clone());
        let (scrollback, link_openers) = (self.settings.scrollback as usize, self.file_openers.clone());
        self.background_agent_trackers.remove(session_id);
        let reviewer_menu = mt_gpui_terminal::link_panel::ReviewerMenu {
            enabled: self.settings.plugins.pptx_reviewer,
            extensions: &mt_plugin_pptx_reviewer::SUPPORTED_EXTENSIONS,
        };
        let view = cx.new(|cx| {
            let mut v = TerminalView::new(theme, cx);
            v.set_link_cwd(link_cwd.clone());
            v.set_link_openers(link_openers.clone());
            v.set_home_dir(Some(home));
            v.set_reviewer_menu(reviewer_menu);
            v.set_font_size(px(font), cx);
            v.set_scrollback(scrollback, cx);
            v.set_command(command.clone(), cx);
            v.set_session_naming(base_title.clone(), session_cwd.clone());
            v
        });
        let (sid, sid_p, sid_a) = (session_id.to_string(), session_id.to_string(), session_id.to_string());
        let sub = cx.subscribe(&view, move |this, _, ev: &TerminalViewEvent, cx| this.handle_terminal_event(&sid, ev, cx));
        let psub = cx.subscribe(&view, move |this, _, ev: &TerminalPanelEvent, cx| this.handle_terminal_panel_event(&sid_p, ev, cx));
        let asub = cx.subscribe(&view, move |this, _, ev: &TerminalAgentEvent, cx| this.handle_terminal_agent_event(&sid_a, &ev.status, cx));
        let agent = Some(view.read(cx).agent_status());
        self.terminals.insert(
            session_id.to_string(),
            TerminalTab {
                view: view.clone(),
                _subscription: sub,
                _panel_subscription: psub,
                _agent_subscription: asub,
                status: TerminalStatus::Starting,
                title: base_title,
                cwd: session_cwd,
                started: false,
                agent,
            },
        );
        view
    }

    fn handle_terminal_panel_event(&mut self, _session_id: &str, event: &TerminalPanelEvent, cx: &mut Context<Self>) {
        match event {
            TerminalPanelEvent::Action { target, action } => match action {
                LinkPanelAction::Open => match target {
                    LinkTarget::Url { .. } => self.open_link_target(target, false, cx),
                    LinkTarget::File { path, line, column } => self.open_file_link_async(path, *line, *column, false),
                },
                LinkPanelAction::OpenWithDefault => self.open_link_target(target, true, cx),
                LinkPanelAction::OpenInReviewer => match target {
                    LinkTarget::File { path, line, column } => self.open_file_link_async(path, *line, *column, false),
                    LinkTarget::Url { .. } => {}
                },
                LinkPanelAction::Submenu => {}
                LinkPanelAction::OpenInEditor { opener_id, line, column } => {
                    if let LinkTarget::File { path, .. } = target {
                        self.spawn_open_file(path, *line, *column, Some(opener_id.clone()), false);
                    }
                }
                LinkPanelAction::Reveal => match target {
                    LinkTarget::File { path, .. } => {
                        if let Ok(handle) = self.bridge.handle() {
                            let (path, sender) = (path.clone(), self.bridge.sender());
                            drop(handle.spawn_blocking(move || {
                                let status = if mt_core::openers::reveal_path(&path) {
                                    format!("Revealed {path}")
                                } else {
                                    format!("Could not reveal {path}")
                                };
                                let _ = sender.send(AppMessage::LinkOpened(status));
                            }));
                        }
                    }
                    LinkTarget::Url { url } => self.open_url_status(url),
                },
                LinkPanelAction::CopyPath => {
                    let owned;
                    let text = match target {
                        LinkTarget::File { path, .. } => {
                            owned = mt_gpui_terminal::link_panel::display_path(path, cfg!(windows));
                            owned.as_str()
                        }
                        LinkTarget::Url { url } => url.as_str(),
                    };
                    self.copy_text_to_clipboard(text, "Copied path");
                }
                LinkPanelAction::CopyUrl => {
                    let text = match target {
                        LinkTarget::Url { url } => url.as_str(),
                        LinkTarget::File { path, .. } => path.as_str(),
                    };
                    self.copy_text_to_clipboard(text, "Copied URL");
                }
                LinkPanelAction::OpenUrl => match target {
                    LinkTarget::Url { url } => self.open_url_status(url),
                    LinkTarget::File { path, .. } => self.open_path_status(path),
                },
            },
            TerminalPanelEvent::AddToChat { text } => {
                let chars = text.chars().count();
                self.pending_quote = Some(text.clone());
                self.status = format!("Quoted selection ({chars} chars) for chat");
                self.set_toast("Quote ready for chat", false);
            }
        }
        cx.notify();
    }

    fn handle_terminal_agent_event(&mut self, session_id: &str, status: &AgentStatusSnapshot, cx: &mut Context<Self>) {
        let Some(tab) = self.terminals.get_mut(session_id) else { return };
        let previous = tab.agent.clone();
        tab.agent = Some(status.clone());
        if let Some(label) = status.label.as_ref().filter(|l| !l.trim().is_empty()) {
            self.live_titles.insert(session_id.to_string(), label.clone());
        }
        self.deliver_terminal_agent_signals(session_id, previous.as_ref(), status, cx);
    }

    fn deliver_terminal_agent_signals(
        &mut self,
        session_id: &str,
        previous: Option<&AgentStatusSnapshot>,
        status: &AgentStatusSnapshot,
        cx: &mut Context<Self>,
    ) {
        let base_title = self
            .terminals
            .get(session_id)
            .and_then(|t| t.title.clone())
            .filter(|t| !t.trim().is_empty())
            .or_else(|| self.live_titles.get(session_id).cloned())
            .or_else(|| self.workspace.state.sessions.iter().find(|s| s.id == session_id).map(|s| s.title.clone()))
            .unwrap_or_else(|| session_id.to_string());
        let signals = terminal_agent::signals(previous, status, &base_title);
        if signals.is_empty() {
            cx.notify();
            return;
        }
        let on_screen = terminal_agent::is_looking_at(
            self.active_tab == MainTab::Terminal,
            self.window_focused,
            self.active_session.as_deref(),
            session_id,
        );
        for signal in signals {
            let req = notify::chat_notice_request(
                session_id,
                signal.kind,
                signal.title,
                signal.body,
                on_screen,
                &self.settings.notifications,
                notify::now_ms(),
            );
            self.deliver_notice_request(req, cx);
        }
        cx.notify();
    }

    pub(super) fn sync_terminal_focus(&mut self, cx: &mut Context<Self>) {
        let (terminal_tab, focused_window, active) = (
            self.active_tab == MainTab::Terminal,
            self.window_focused,
            self.active_session.clone(),
        );
        let entries: Vec<(String, Entity<TerminalView>)> = self.terminals.iter().map(|(id, t)| (id.clone(), t.view.clone())).collect();
        for (sid, view) in entries {
            let looking = terminal_agent::is_looking_at(terminal_tab, focused_window, active.as_deref(), &sid);
            view.update(cx, |v, cx| {
                v.set_looking_at(looking);
                if looking { v.acknowledge_agent(cx); }
                cx.notify();
            });
            if looking {
                self.attention.mark_read(&notify::session_attention_key(&sid));
            }
        }
        if terminal_tab && active.is_some() {
            self.clear_active_attention(cx);
        }
    }

    pub(super) fn drain_chat_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut mutated = false;
        self.enter_pending_terminal_follow(window, cx);
        let meta = self.chat.read(cx).session_meta();
        if meta != self.last_chat_meta {
            self.last_chat_meta = meta;
            self.sync_chat_sessions_to_state(cx);
            self.persist_state();
            mutated = true;
        }
        for tab_id in self.chat.update(cx, |c, _| c.take_open_terminal_requests()) {
            if self.workspace.state.sessions.iter().any(|s| s.id == tab_id) {
                self.show_session(&tab_id, cx);
            } else if let Some(sid) = self.active_session.clone() {
                self.show_session(&sid, cx);
            } else {
                self.new_terminal_tab(None, None, None, cx);
            }
        }
        for send in self.chat.update(cx, |c, _| c.take_follow_sends()) {
            if self.terminals.get(&send.tab_id).is_some_and(|t| t.started) {
                self.pty_client.write(&send.tab_id, &send.text);
            }
        }
        if !self.pending_orch_prompts.is_empty() {
            for (parent, prompt) in std::mem::take(&mut self.pending_orch_prompts) {
                if self.terminals.get(&parent).is_some_and(|t| t.started) {
                    self.pty_client.write(&parent, &format!("{prompt}\r"));
                } else if !self.chat.update(cx, |c, cx| c.send_prompt_to_session(&parent, &prompt, cx)) {
                    self.pending_orch_prompts.push((parent, prompt));
                }
            }
        }
        match self.orch.read(cx).active_worker_id().map(str::to_string) {
            Some(wid) => {
                if self.chat.read(cx).worker_chat_view(&wid).is_none() {
                    if let Some(worker) = self.orch.read(cx).worker(&wid).cloned() {
                        self.chat.update(cx, |c, cx| c.open_worker_chat(window, cx, worker));
                        self.worker_chat_mounted = true;
                        mutated = true;
                    }
                }
            }
            None if self.worker_chat_mounted => {
                self.worker_chat_mounted = false;
                self.chat.update(cx, |c, cx| c.close_worker_chats(cx));
            }
            None => {}
        }
        if let Some(pending) = self.pending_bot_chat.take() {
            if let Some(bots) = self.plugins.bots.cloned() {
                if let Some(ctx) = bots.read(cx).thread_context(&pending.bot_id, &pending.session_id) {
                    self.active_tab = MainTab::Bots; self.clear_orch_overlay(cx);
                    let prompt = pending.initial_prompt.clone();
                    let launch = self.build_bot_launch(&bots, &ctx, prompt.clone(), cx);
                    self.chat.update(cx, |c, cx| c.open_bot_chat(window, cx, launch, prompt));
                    self.flush_bot_wakes(&pending.session_id, cx);
                    self.status = format!("Chatting with {}", ctx.bot_name);
                    mutated = true;
                }
            }
        }
        if !self.pending_bot_wakes.is_empty() {
            let wakes = std::mem::take(&mut self.pending_bot_wakes);
            if let Some(bots) = self.plugins.bots.cloned() {
                let mut unresolved = Vec::new();
                for (bot_id, session_id) in wakes {
                    if !self.chat.read(cx).has_bot_session(&session_id) {
                        if let Some(ctx) = bots.read(cx).thread_context(&bot_id, &session_id) {
                            let launch = self.build_bot_launch(&bots, &ctx, None, cx);
                            self.chat.update(cx, |c, cx| c.open_bot_chat_buffered(window, cx, launch, None));
                            mutated = true;
                        } else {
                            unresolved.push((bot_id, session_id));
                            continue;
                        }
                    }
                    self.flush_bot_wakes(&session_id, cx);
                }
                self.pending_bot_wakes = unresolved;
            } else {
                self.pending_bot_wakes = wakes;
            }
        }
        for req in self.chat.update(cx, |c, _| c.take_fork_requests()) {
            self.chat.update(cx, |c, cx| c.open_fork_target(window, cx, &req.target, Some(req.title)));
        }
        for req in self.chat.update(cx, |c, _| c.take_continuation_requests()) {
            let bot_id = req.bot_id.clone().filter(|bot_id| {
                self.plugins
                    .bots
                    .read(cx, |v| v.state().snapshot.bots.iter().any(|b| &b.id == bot_id))
                    .unwrap_or(false)
            });
            if let Some(bot_id) = bot_id {
                let agent = match req.target_agent {
                    AgentKind::Pi => mt_plugin_bots::types::BotAgent::Pi,
                    AgentKind::Claude => mt_plugin_bots::types::BotAgent::Claude,
                    AgentKind::Codex => mt_plugin_bots::types::BotAgent::Codex,
                };
                let cwd = Some(req.cwd.trim().to_string()).filter(|cwd| !cwd.is_empty());
                self.plugins.bots.update(cx, |v, cx| {
                    v.continue_in_new_session(
                        &bot_id,
                        Some(agent),
                        cwd,
                        Some(req.title.clone()),
                        req.prompt.clone(),
                        cx,
                    );
                });
                mutated = true;
                continue;
            }
            self.chat.update(cx, |c, cx| c.open_continuation_request(window, cx, &req));
        }
        if let Some(quote) = self.pending_quote.take() {
            self.active_tab = MainTab::Chat; self.clear_orch_overlay(cx);
            mutated = true;
            self.chat.update(cx, |c, cx| c.quote_selection(&quote, "Terminal selection", window, cx));
        }
        let drops = std::mem::take(&mut self.pending_chat_drop);
        if !drops.is_empty() {
            if self.active_tab != MainTab::Bots {
                self.active_tab = MainTab::Chat; self.clear_orch_overlay(cx);
            }
            mutated = true;
            self.chat.update(cx, |c, cx| c.attach_paths(&drops, window, cx));
        }
        if let Some(pick) = self.pending_browser_pick.take() {
            if self.apply_browser_element_pick(pick, window, cx) {
                mutated = true;
            }
        }
        if self.pending_docked_reviewer_open.is_some() || !self.pending_reviewer_rpcs.is_empty() {
            self.drain_reviewer_rpcs(window, cx);
            mutated = true;
        }
        let activities = self.chat.update(cx, |c, _| c.take_bot_thread_activities());
        self.plugins.bots.update(cx, |v, cx| {
            for a in activities {
                v.push_external_event(
                    BotsExternalEvent::ThreadActivity {
                        bot_id: a.bot_id,
                        session_id: a.session_id,
                        working: a.working,
                        attention: a.attention,
                        announce: a.announce,
                    },
                    cx,
                );
            }
        });
        self.drain_bot_thread_notices(cx);
        let step_chats = self
            .plugins
            .workflows
            .update(cx, |v, _| v.take_open_step_chat_requests())
            .unwrap_or_default();
        if !step_chats.is_empty() {
            self.active_tab = MainTab::Chat; self.clear_orch_overlay(cx);
            mutated = true;
            for req in step_chats {
                let open = crate::chat::WorkflowStepChatOpen {
                    run_id: req.run_id.clone(),
                    step_id: req.step_id.clone(),
                    project_id: req.project_id.clone(),
                    title: req.title.clone(),
                    session_id: req.session_id.clone(),
                    agent: req.agent.clone(),
                    cwd: req.cwd.clone(),
                    provider: req.provider.clone(),
                    model: req.model.clone(),
                    effort: req.effort.clone(),
                    permission: req.permission.clone(),
                    resume: req.resume,
                    transcript: req.transcript.clone(),
                    active_tab_id: req.active_tab_id.clone(),
                };
                let actual_tab_id = self.chat.update(cx, |c, cx| c.open_workflow_step_chat(window, cx, open));
                let launched = mt_gpui_workflows::WorkflowsHostUpdate::StepChatLaunched {
                    run_id: req.run_id,
                    step_id: req.step_id,
                    session_id: req.session_id,
                    tab_id: Some(actual_tab_id),
                    agent: Some(req.agent),
                    cwd: Some(req.cwd),
                };
                self.plugins.workflows.update(cx, |v, cx| v.apply_external_events(vec![launched], cx));
            }
        }
        for (bot_id, thread_id, conversation, title, title_auto) in self.chat.read(cx).bot_bindings() {
            let snap = (conversation.clone(), title.clone(), title_auto);
            if self.last_bot_bindings.get(&thread_id) == Some(&snap) { continue; }
            self.last_bot_bindings.insert(thread_id.clone(), snap);
            self.plugins.bots.update(cx, |v, cx| {
                if let Some(cid) = conversation.as_deref().filter(|s| !s.trim().is_empty()) {
                    v.update_thread_conversation(&bot_id, &thread_id, cid, cx);
                }
                v.update_thread_title_opt(&bot_id, &thread_id, &title, title_auto, cx);
            });
        }
        if mutated {
            cx.notify();
        }
    }
}
