//! Pure Rust state machine for the virtual-scrolled code review view.
//!
//! No GPUI types or I/O live here so every transition, inline comment mutation,
//! row flattening rule, feedback delivery flow, and merge panel transition stays
//! 100% unit-testable headlessly.

use mt_core::review::{
    ChangeOrigin, FileChangeKind, LineSide, MergeOutcome, MergeStrategy, ReviewComment,
    ReviewFile, ReviewSnapshot, ReviewTarget, WorktreeMergeRequest,
};

use super::comments::{
    extract_excerpt, line_anchor, CommentAnchor, CommentDraftEditor, FeedbackBanner,
};
use super::merge_panel::MergePanelState;

/// One virtual-scrolled row inside the right-hand unified diff list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlatReviewRow {
    CommitBanner {
        commit_count: usize,
        has_uncommitted: bool,
    },
    FileHeader {
        file_idx: usize,
    },
    TruncatedNotice {
        file_idx: usize,
    },
    BinaryNotice {
        file_idx: usize,
    },
    HunkHeader {
        file_idx: usize,
        hunk_idx: usize,
    },
    DiffLine {
        file_idx: usize,
        hunk_idx: usize,
        line_idx: usize,
    },
    CommentCard {
        comment_idx: usize,
    },
    CommentEditor,
}

/// Complete UI state for [`super::ReviewView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewViewState {
    pub target: ReviewTarget,
    pub loading: bool,
    pub error: Option<String>,
    pub snapshot: Option<ReviewSnapshot>,
    pub selected_file: usize,
    pub single_file_loading: Option<String>,
    pub rows: Vec<FlatReviewRow>,
    pub comments: Vec<ReviewComment>,
    next_comment_seq: u64,
    pub editor: Option<CommentDraftEditor>,
    pub sending_feedback: bool,
    pub feedback_banner: Option<FeedbackBanner>,
    pub merge: MergePanelState,
    pub wrap_lines: bool,
    pub focused_row: Option<usize>,
    pub snapshot_loaded_at_secs: Option<i64>,
    pub snapshot_loaded_label: Option<String>,
    pub snapshot_stale: bool,
    pub worker_is_active: Option<bool>,
    pub pending_resume_feedback: bool,
}

impl ReviewViewState {
    pub fn new(target: ReviewTarget) -> Self {
        Self {
            target,
            loading: false,
            error: None,
            snapshot: None,
            selected_file: 0,
            single_file_loading: None,
            rows: Vec::new(),
            comments: Vec::new(),
            next_comment_seq: 1,
            editor: None,
            sending_feedback: false,
            feedback_banner: None,
            merge: MergePanelState::default(),
            wrap_lines: false,
            focused_row: None,
            snapshot_loaded_at_secs: None,
            snapshot_loaded_label: None,
            snapshot_stale: false,
            worker_is_active: None,
            pending_resume_feedback: false,
        }
    }

    /// Switch to a new review target. Returns `true` when the target changed.
    pub fn set_target(&mut self, target: ReviewTarget) -> bool {
        if self.target == target {
            return false;
        }
        self.target = target;
        self.loading = false;
        self.error = None;
        self.snapshot = None;
        self.selected_file = 0;
        self.single_file_loading = None;
        self.rows.clear();
        self.comments.clear();
        self.editor = None;
        self.sending_feedback = false;
        self.feedback_banner = None;
        self.merge.reset();
        self.focused_row = None;
        self.snapshot_loaded_at_secs = None;
        self.snapshot_loaded_label = None;
        self.snapshot_stale = false;
        self.worker_is_active = None;
        self.pending_resume_feedback = false;
        true
    }

    pub fn begin_loading(&mut self) {
        self.loading = true;
        self.error = None;
    }

    pub fn apply_error(&mut self, message: impl Into<String>) {
        self.loading = false;
        self.error = Some(message.into());
        if self.merge.open && self.snapshot.is_none() {
            self.merge.error = Some("Review snapshot is unavailable; refresh first.".to_string());
        }
    }

    /// Apply a freshly loaded snapshot, keeping the previously selected path if
    /// it still exists and otherwise selecting the first file.
    pub fn apply_snapshot(&mut self, snap: ReviewSnapshot) {
        let now = current_unix_secs();
        self.apply_snapshot_at(snap, now);
    }

    /// Deterministic variant of [`Self::apply_snapshot`] accepting an explicit UNIX
    /// timestamp (seconds) so freshness and stale checks stay 100% unit-testable.
    pub fn apply_snapshot_at(&mut self, snap: ReviewSnapshot, now_secs: i64) {
        let prev_path = self.selected_file_record().map(|f| f.path.clone());
        let next_idx = prev_path
            .as_deref()
            .and_then(|path| snap.files.iter().position(|f| f.path == path))
            .unwrap_or(0);
        let same_file = prev_path.as_deref()
            == snap.files.get(next_idx).map(|f| f.path.as_str());
        self.target = snap.target.clone();
        self.loading = false;
        self.error = None;
        self.single_file_loading = None;
        self.selected_file = next_idx;
        self.snapshot = Some(snap);
        self.snapshot_loaded_at_secs = Some(now_secs);
        self.snapshot_loaded_label = Some(format_snapshot_time_utc(now_secs));
        self.snapshot_stale = false;
        self.merge.clear_transient_results();
        if !same_file {
            self.focused_row = None;
        }
        self.rebuild_rows();
    }

    pub fn mark_snapshot_stale(&mut self) -> bool {
        if self.snapshot.is_some() && !self.snapshot_stale {
            self.snapshot_stale = true;
            true
        } else {
            false
        }
    }

    pub fn needs_refresh_on_open(
        &self,
        target: &ReviewTarget,
        now_secs: i64,
        max_age_secs: i64,
    ) -> bool {
        if self.target != *target {
            return true;
        }
        if self.loading {
            return false;
        }
        if self.snapshot.is_none() || self.snapshot_stale {
            return true;
        }
        match self.snapshot_loaded_at_secs {
            Some(loaded) => now_secs.saturating_sub(loaded) >= max_age_secs,
            None => true,
        }
    }

    pub fn toggle_wrap_lines(&mut self) -> bool {
        self.wrap_lines = !self.wrap_lines;
        self.wrap_lines
    }

    /// Select a changed file by index with strict bounds protection.
    /// Returns `true` when selection actually changed and rows were rebuilt.
    pub fn select_file(&mut self, idx: usize) -> bool {
        let Some(snap) = self.snapshot.as_ref() else {
            return false;
        };
        if idx >= snap.files.len() || idx == self.selected_file {
            return false;
        }
        self.selected_file = idx;
        self.focused_row = None;
        self.rebuild_rows();
        true
    }

    pub fn begin_single_file_loading(&mut self, path: impl Into<String>) {
        self.single_file_loading = Some(path.into());
        self.error = None;
    }

    /// Replace one file in the current snapshot (after on-demand full diff load)
    /// and rebuild the flattened diff rows.
    pub fn apply_single_file(&mut self, file: ReviewFile) -> bool {
        if self.single_file_loading.as_deref() == Some(file.path.as_str()) {
            self.single_file_loading = None;
        }
        let Some(snap) = self.snapshot.as_mut() else {
            return false;
        };
        let Some(slot) = snap.files.iter_mut().find(|existing| existing.path == file.path) else {
            return false;
        };
        *slot = file;
        let (mut adds, mut dels, mut any_truncated) = (0u32, 0u32, false);
        for entry in &snap.files {
            adds = adds.saturating_add(entry.additions);
            dels = dels.saturating_add(entry.deletions);
            any_truncated |= entry.truncated || !entry.diff_loaded;
        }
        snap.total_additions = adds;
        snap.total_deletions = dels;
        snap.truncated = any_truncated;
        self.error = None;
        self.rebuild_rows();
        true
    }

    pub fn apply_single_file_error(&mut self, path: &str, message: impl Into<String>) {
        if self.single_file_loading.as_deref() == Some(path) {
            self.single_file_loading = None;
        }
        self.error = Some(message.into());
    }

    pub fn selected_file_record(&self) -> Option<&ReviewFile> {
        let snap = self.snapshot.as_ref()?;
        snap.files.get(self.selected_file)
    }

    pub fn is_loading_file(&self, path: &str) -> bool {
        self.single_file_loading.as_deref() == Some(path)
    }

    // -----------------------------------------------------------------------
    // Inline comments
    // -----------------------------------------------------------------------

    pub fn comment_count(&self) -> usize {
        self.comments.len()
    }

    pub fn comment_count_for_path(&self, path: &str) -> usize {
        self.comments.iter().filter(|c| c.path == path).count()
    }

    /// Returns `(is_in_active_editor, has_saved_comment)` for highlighting a diff line.
    pub fn line_highlight_flags(&self, path: &str, side: LineSide, line_no: u32) -> (bool, bool) {
        let in_editor = self
            .editor
            .as_ref()
            .is_some_and(|ed| ed.anchor.contains_line(path, side, line_no));
        let has_comment = self.comments.iter().any(|c| {
            let (lo, hi) = if c.start_line <= c.end_line {
                (c.start_line, c.end_line)
            } else {
                (c.end_line, c.start_line)
            };
            c.path == path && c.side == side && line_no >= lo && line_no <= hi
        });
        (in_editor, has_comment)
    }

    /// Open (or extend with `shift_extend`) the inline comment editor on a diff line.
    /// Returns `Some(initial_body)` when the text widget should be synchronized,
    /// or `None` when the line cannot host a comment (e.g. `NoNewline`).
    pub fn open_comment_for_line(
        &mut self,
        file_idx: usize,
        hunk_idx: usize,
        line_idx: usize,
        shift_extend: bool,
    ) -> Option<String> {
        let snap = self.snapshot.as_ref()?;
        let file = snap.files.get(file_idx)?;
        let line = file.hunks.get(hunk_idx)?.lines.get(line_idx)?;
        let (side, line_no) = line_anchor(line)?;

        if let Some(existing) = self.editor.as_mut() {
            if shift_extend
                && existing.editing_id.is_none()
                && existing.anchor.path == file.path
                && existing.anchor.side == side
            {
                let start = existing.anchor.start_line;
                let (lo, hi) = if start <= line_no {
                    (start, line_no)
                } else {
                    (line_no, start)
                };
                existing.anchor.start_line = lo;
                existing.anchor.end_line = hi;
                existing.excerpt = extract_excerpt(file, side, lo, hi);
                existing.error = None;
                let body = existing.body.clone();
                self.rebuild_rows();
                return Some(body);
            }
            if existing.editing_id.is_none()
                && existing.anchor.path == file.path
                && existing.anchor.side == side
                && existing.anchor.start_line == line_no
                && existing.anchor.end_line == line_no
            {
                // Clicking the already-open single-line editor keeps the user's draft intact.
                return Some(existing.body.clone());
            }
            // Protect unsaved non-empty drafts from silent loss when clicking another line.
            if !existing.body.trim().is_empty() {
                if existing.editing_id.is_none()
                    && existing.anchor.path == file.path
                    && existing.anchor.side == side
                {
                    let (cur_lo, cur_hi) = existing.anchor.normalized_range();
                    let lo = cur_lo.min(line_no);
                    let hi = cur_hi.max(line_no);
                    existing.anchor.start_line = lo;
                    existing.anchor.end_line = hi;
                    existing.excerpt = extract_excerpt(file, side, lo, hi);
                    existing.error = None;
                    let body = existing.body.clone();
                    self.rebuild_rows();
                    return Some(body);
                }
                existing.error = Some(
                    "Save or cancel your current draft before commenting on another line."
                        .to_string(),
                );
                return Some(existing.body.clone());
            }
        }

        let excerpt = extract_excerpt(file, side, line_no, line_no);
        self.editor = Some(CommentDraftEditor {
            anchor: CommentAnchor::single(file.path.clone(), side, line_no),
            editing_id: None,
            excerpt,
            body: String::new(),
            error: None,
        });
        self.rebuild_rows();
        Some(String::new())
    }

    /// Open the inline comment editor to edit an existing saved comment.
    /// Returns the comment's existing body so the view can populate the textarea.
    pub fn open_comment_for_edit(&mut self, comment_id: &str) -> Option<String> {
        let comment = self.comments.iter().find(|c| c.id == comment_id)?.clone();
        let body = comment.body.clone();
        self.editor = Some(CommentDraftEditor {
            anchor: CommentAnchor {
                path: comment.path,
                side: comment.side,
                start_line: comment.start_line,
                end_line: comment.end_line,
            },
            editing_id: Some(comment.id),
            excerpt: comment.excerpt,
            body: comment.body,
            error: None,
        });
        self.rebuild_rows();
        Some(body)
    }

    pub fn set_editor_body(&mut self, body: impl Into<String>) {
        if let Some(ed) = self.editor.as_mut() {
            ed.body = body.into();
            if !ed.body.trim().is_empty() {
                ed.error = None;
            }
        }
    }

    pub fn cancel_comment_editor(&mut self) -> bool {
        if self.editor.take().is_some() {
            self.rebuild_rows();
            true
        } else {
            false
        }
    }

    /// Validate and commit the active inline comment draft (insert or update).
    pub fn save_comment_draft(&mut self) -> Result<ReviewComment, &'static str> {
        let Some(ed) = self.editor.as_mut() else {
            return Err("No active comment editor");
        };
        let trimmed = ed.body.trim().to_string();
        if trimmed.is_empty() {
            ed.error = Some("Comment cannot be empty.".to_string());
            return Err("Comment cannot be empty.");
        }
        let Some(ed) = self.editor.take() else {
            return Err("No active comment editor");
        };
        let (start_line, end_line) = ed.anchor.normalized_range();

        let saved = if let Some(edit_id) = ed.editing_id {
            if let Some(existing) = self.comments.iter_mut().find(|c| c.id == edit_id) {
                existing.start_line = start_line;
                existing.end_line = end_line;
                existing.excerpt = ed.excerpt;
                existing.body = trimmed;
                existing.clone()
            } else {
                let created = ReviewComment {
                    id: edit_id,
                    path: ed.anchor.path,
                    side: ed.anchor.side,
                    start_line,
                    end_line,
                    excerpt: ed.excerpt,
                    body: trimmed,
                };
                self.comments.push(created.clone());
                created
            }
        } else {
            let seq = self.next_comment_seq;
            self.next_comment_seq = self.next_comment_seq.saturating_add(1);
            let created = ReviewComment {
                id: format!("rc-{seq}"),
                path: ed.anchor.path,
                side: ed.anchor.side,
                start_line,
                end_line,
                excerpt: ed.excerpt,
                body: trimmed,
            };
            self.comments.push(created.clone());
            created
        };

        self.rebuild_rows();
        Ok(saved)
    }

    pub fn delete_comment(&mut self, comment_id: &str) -> bool {
        let before = self.comments.len();
        self.comments.retain(|c| c.id != comment_id);
        let removed = self.comments.len() != before;
        if self
            .editor
            .as_ref()
            .is_some_and(|ed| ed.editing_id.as_deref() == Some(comment_id))
        {
            self.editor = None;
        }
        if removed {
            self.rebuild_rows();
        }
        removed
    }

    // -----------------------------------------------------------------------
    // Send review feedback to worker
    // -----------------------------------------------------------------------

    pub fn target_worker_id(&self) -> Option<&str> {
        match &self.target {
            ReviewTarget::Worker { worker_id } if !worker_id.trim().is_empty() => {
                Some(worker_id.as_str())
            }
            _ => None,
        }
    }

    pub fn target_workspace_session_id(&self) -> Option<&str> {
        match &self.target {
            ReviewTarget::Workspace { session_id, .. } if !session_id.trim().is_empty() => {
                Some(session_id.as_str())
            }
            _ => None,
        }
    }

    pub fn is_workspace_target(&self) -> bool {
        matches!(self.target, ReviewTarget::Workspace { .. })
    }

    /// True when the current error reflects a benign non-Git project directory
    /// rather than a hard failure, so the UI renders a calm read-only state.
    pub fn is_not_git_repo(&self) -> bool {
        self.error
            .as_deref()
            .is_some_and(is_not_git_repository_error)
    }

    pub fn can_send_feedback(&self) -> bool {
        !self.sending_feedback
            && !self.comments.is_empty()
            && (self.target_worker_id().is_some() || self.target_workspace_session_id().is_some())
    }


    /// Explanatory tooltip shown on the `Send feedback` button when disabled.
    pub fn send_feedback_tooltip(&self) -> Option<&'static str> {
        if self.sending_feedback {
            Some("Sending…")
        } else if self.comments.is_empty() {
            Some("Add at least one inline comment first")
        } else if self.target_worker_id().is_none() && self.target_workspace_session_id().is_none() {
            Some("No active session available for feedback")
        } else {
            None
        }
    }

    pub fn set_worker_is_active(&mut self, active: Option<bool>) {
        self.worker_is_active = active;
        if active != Some(false) {
            self.pending_resume_feedback = false;
        }
    }

    /// Evaluate whether `Send feedback` can dispatch immediately or needs a resume confirmation
    /// first (when targeting a finished/stopped worker).
    pub fn request_send_feedback_or_confirm(
        &mut self,
        confirmed_resume: bool,
    ) -> FeedbackSendDecision {
        if !self.can_send_feedback() {
            return FeedbackSendDecision::Blocked;
        }
        if !confirmed_resume
            && self.target_worker_id().is_some()
            && self.worker_is_active == Some(false)
        {
            self.pending_resume_feedback = true;
            return FeedbackSendDecision::NeedsResumeConfirm;
        }
        self.pending_resume_feedback = false;
        match self.begin_sending_feedback() {
            Some((target, comments)) => FeedbackSendDecision::Dispatch(target, comments),
            None => FeedbackSendDecision::Blocked,
        }
    }

    /// Fallback when the shell discovers the worker already finished at dispatch time.
    pub fn require_resume_confirmation(&mut self) {
        self.sending_feedback = false;
        self.worker_is_active = Some(false);
        self.pending_resume_feedback = true;
    }

    pub fn cancel_resume_confirmation(&mut self) -> bool {
        if self.pending_resume_feedback {
            self.pending_resume_feedback = false;
            true
        } else {
            false
        }
    }
    /// Begin an asynchronous feedback send for all drafted inline comments.
    pub fn begin_sending_feedback(&mut self) -> Option<(ReviewTarget, Vec<ReviewComment>)> {
        if !self.can_send_feedback() {
            return None;
        }
        self.sending_feedback = true;
        self.feedback_banner = None;
        Some((self.target.clone(), self.comments.clone()))
    }

    /// Begin an asynchronous conflict resolution prompt send to the worker.
    pub fn begin_sending_conflict_feedback(&mut self) -> bool {
        if self.sending_feedback || self.target_worker_id().is_none() {
            return false;
        }
        self.sending_feedback = true;
        self.feedback_banner = None;
        true
    }

    pub fn apply_feedback_sent(
        &mut self,
        sent_count: usize,
        clear_comments: bool,
        target_label: Option<&str>,
    ) {
        self.sending_feedback = false;
        if clear_comments {
            self.comments.clear();
            self.editor = None;
            self.rebuild_rows();
        }
        let default_label = if self.is_workspace_target() {
            "chat"
        } else {
            "worker"
        };
        let target_name = target_label
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.target_worker_id())
            .unwrap_or(default_label);
        let message = if clear_comments {
            let noun = if sent_count == 1 {
                "review comment"
            } else {
                "review comments"
            };
            format!("Sent {sent_count} {noun} to {target_name}.")
        } else {
            format!("Sent conflict resolution prompt to {target_name}.")
        };
        let worker_id = self.target_worker_id().map(str::to_string);
        self.feedback_banner = Some(FeedbackBanner::success(message, worker_id));
    }

    pub fn apply_feedback_error(&mut self, err: impl Into<String>) {
        self.sending_feedback = false;
        let dest = if self.is_workspace_target() {
            "chat"
        } else {
            "worker"
        };
        self.feedback_banner = Some(FeedbackBanner::error(format!(
            "Failed to send feedback to {dest}: {}",
            err.into()
        )));
    }

    pub fn dismiss_feedback_banner(&mut self) {
        self.feedback_banner = None;
    }

    // -----------------------------------------------------------------------
    // Safe Merge / Squash / Cherry-pick panel
    // -----------------------------------------------------------------------

    pub fn can_open_merge_panel(&self) -> bool {
        self.target_worker_id().is_some()
            && self.snapshot.as_ref().is_some_and(|s| !s.cleaned)
    }

    /// True when the toolbar should expose a `Merge…` trigger (either a live uncleaned
    /// snapshot exists, or snapshot loading failed so clicking it surfaces an actionable error).
    pub fn show_merge_button(&self) -> bool {
        self.can_open_merge_panel()
            || (self.target_worker_id().is_some()
                && self.snapshot.is_none()
                && self.error.is_some())
    }

    pub fn toggle_merge_panel(&mut self) -> bool {
        if !self.merge.open {
            if self.can_open_merge_panel() {
                return self.merge.toggle();
            }
            if self.target_worker_id().is_some() && self.snapshot.is_none() {
                self.merge.open();
                self.merge.error =
                    Some("Review snapshot is unavailable; refresh first.".to_string());
                return true;
            }
            return false;
        }
        self.merge.toggle()
    }

    pub fn open_merge_panel(&mut self) {
        if self.target_worker_id().is_none() {
            return;
        }
        self.merge.open();
        if self.snapshot.is_none() && !self.loading {
            self.merge.error = Some("Review snapshot is unavailable; refresh first.".to_string());
        }
    }

    pub fn close_merge_panel(&mut self) -> bool {
        if self.merge.open {
            self.merge.close();
            true
        } else {
            false
        }
    }

    /// Close the top-most inline panel (comment editor -> resume confirmation -> merge panel).
    pub fn dismiss_inline_panel(&mut self) -> bool {
        if self.cancel_comment_editor() {
            return true;
        }
        if self.cancel_resume_confirmation() {
            return true;
        }
        if self.cancel_clean_force_confirmation() {
            return true;
        }
        self.close_merge_panel()
    }

    pub fn set_merge_strategy(&mut self, strategy: MergeStrategy) {
        self.merge.set_strategy(strategy);
    }

    pub fn toggle_merge_auto_clean(&mut self) {
        self.merge.toggle_auto_clean();
    }

    pub fn set_merge_commit_message(&mut self, msg: impl Into<String>) {
        self.merge.set_commit_message(msg);
    }

    /// Validate and construct a [`WorktreeMergeRequest`] for background execution.
    pub fn begin_merge(&mut self, allow_branch_mismatch: bool) -> Option<WorktreeMergeRequest> {
        if self.merge.busy {
            return None;
        }
        let worker_id = self.target_worker_id()?.to_string();
        if self.snapshot.as_ref().is_some_and(|s| s.cleaned) {
            self.merge.error = Some("Worktree has already been cleaned.".to_string());
            return None;
        }
        if self.snapshot.as_ref().is_some_and(|s| s.merged) {
            self.merge.error = Some("This worktree has already been merged.".to_string());
            return None;
        }
        self.merge.busy = true;
        self.merge.error = None;
        self.merge.clean_notice = None;
        Some(WorktreeMergeRequest {
            worker_id,
            strategy: self.merge.strategy,
            auto_clean: self.merge.auto_clean,
            allow_branch_mismatch,
            commit_message: self.merge.trimmed_commit_message(),
        })
    }

    pub fn apply_merge_outcome(&mut self, outcome: MergeOutcome) {
        self.merge.busy = false;
        self.merge.error = None;
        if let MergeOutcome::Merged { cleaned, .. } = &outcome {
            if let Some(snap) = self.snapshot.as_mut() {
                snap.merged = true;
                if *cleaned {
                    snap.cleaned = true;
                }
            }
        }
        self.merge.outcome = Some(outcome);
    }

    pub fn apply_merge_error(&mut self, err: impl Into<String>) {
        self.merge.busy = false;
        self.merge.outcome = None;
        self.merge.error = Some(err.into());
    }

    pub fn begin_clean_worktree(&mut self) -> Option<String> {
        self.begin_clean_worktree_with_force(false)
    }

    pub fn begin_clean_worktree_with_force(&mut self, force: bool) -> Option<String> {
        if self.merge.clean_busy || self.merge.busy {
            return None;
        }
        if self.worker_is_active == Some(true) {
            self.merge.clean_force_confirm = None;
            self.merge.clean_notice = None;
            self.merge.error = Some(
                "Worker is still active; stop the worker before cleaning its worktree.".to_string(),
            );
            return None;
        }
        let worker_id = self.target_worker_id()?.to_string();
        self.merge.clean_busy = true;
        self.merge.error = None;
        self.merge.clean_notice = None;
        if !force {
            self.merge.clean_force_confirm = None;
        }
        Some(worker_id)
    }

    pub fn require_clean_force_confirmation(&mut self, reason: &str) {
        self.merge.clean_busy = false;
        self.merge.error = None;
        self.merge.clean_notice = None;
        self.merge.clean_force_confirm = Some(reason.to_string());
    }

    pub fn cancel_clean_force_confirmation(&mut self) -> bool {
        self.merge.clean_force_confirm.take().is_some()
    }

    pub fn confirm_force_clean_worktree(&mut self) -> Option<String> {
        if self.merge.clean_force_confirm.is_none() {
            return None;
        }
        if self.worker_is_active == Some(true) {
            self.merge.clean_busy = false;
            self.merge.clean_force_confirm = None;
            self.merge.error = Some(
                "Worker is still active; stop the worker before cleaning its worktree.".to_string(),
            );
            return None;
        }
        if self.merge.clean_busy || self.merge.busy {
            return None;
        }
        let worker_id = self.target_worker_id()?.to_string();
        self.merge.clean_force_confirm = None;
        self.merge.clean_busy = true;
        self.merge.error = None;
        self.merge.clean_notice = None;
        Some(worker_id)
    }

    pub fn apply_clean_success(&mut self) {
        self.merge.clean_busy = false;
        self.merge.clean_force_confirm = None;
        if let Some(snap) = self.snapshot.as_mut() {
            snap.cleaned = true;
        }
        if let Some(MergeOutcome::Merged { cleaned, .. }) = self.merge.outcome.as_mut() {
            *cleaned = true;
        }
        self.merge.clean_notice = Some("Worktree and temporary branch cleaned.".to_string());
    }

    pub fn apply_clean_error(&mut self, err: impl Into<String>) {
        self.merge.clean_busy = false;
        self.merge.clean_force_confirm = None;
        self.merge.error = Some(format!("Worktree cleanup failed: {}", err.into()));
    }

    // -----------------------------------------------------------------------
    // Virtual-scroll row flattening
    // -----------------------------------------------------------------------

    /// Flatten the currently selected file's diff + inline comments/editor into
    /// virtual-scroll rows.
    pub fn rebuild_rows(&mut self) {
        self.rows.clear();
        let Some(snap) = self.snapshot.as_ref() else {
            self.selected_file = 0;
            return;
        };
        if snap.files.is_empty() {
            self.selected_file = 0;
            return;
        }
        if self.selected_file >= snap.files.len() {
            self.selected_file = 0;
        }
        let file_idx = self.selected_file;
        let Some(file) = snap.files.get(file_idx) else {
            return;
        };

        if !snap.commits.is_empty() || snap.has_uncommitted {
            self.rows.push(FlatReviewRow::CommitBanner {
                commit_count: snap.commits.len(),
                has_uncommitted: snap.has_uncommitted,
            });
        }
        self.rows.push(FlatReviewRow::FileHeader { file_idx });

        if file.is_binary {
            self.rows.push(FlatReviewRow::BinaryNotice { file_idx });
            return;
        }

        let mut placed_comments = vec![false; self.comments.len()];
        let mut editor_placed = false;

        for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
            self.rows.push(FlatReviewRow::HunkHeader { file_idx, hunk_idx });
            for (line_idx, line) in hunk.lines.iter().enumerate() {
                self.rows.push(FlatReviewRow::DiffLine {
                    file_idx,
                    hunk_idx,
                    line_idx,
                });

                if let Some((side, line_no)) = line_anchor(line) {
                    for (comment_idx, comment) in self.comments.iter().enumerate() {
                        let (_, end_line) = if comment.start_line <= comment.end_line {
                            (comment.start_line, comment.end_line)
                        } else {
                            (comment.end_line, comment.start_line)
                        };
                        if !placed_comments[comment_idx]
                            && comment.path == file.path
                            && comment.side == side
                            && end_line == line_no
                        {
                            placed_comments[comment_idx] = true;
                            if self.editor.as_ref().is_some_and(|ed| {
                                ed.editing_id.as_deref() == Some(comment.id.as_str())
                            }) {
                                self.rows.push(FlatReviewRow::CommentEditor);
                                editor_placed = true;
                            } else {
                                self.rows.push(FlatReviewRow::CommentCard { comment_idx });
                            }
                        }
                    }

                    if !editor_placed {
                        if let Some(ed) = self.editor.as_ref() {
                            let (_, ed_end) = ed.anchor.normalized_range();
                            if ed.editing_id.is_none()
                                && ed.anchor.path == file.path
                                && ed.anchor.side == side
                                && ed_end == line_no
                            {
                                self.rows.push(FlatReviewRow::CommentEditor);
                                editor_placed = true;
                            }
                        }
                    }
                }
            }
        }

        // Fallback: keep any comment or editor for this file visible even if its
        // anchor line moved out of the current hunk after a refresh.
        for (comment_idx, comment) in self.comments.iter().enumerate() {
            if !placed_comments[comment_idx] && comment.path == file.path {
                if !editor_placed
                    && self
                        .editor
                        .as_ref()
                        .is_some_and(|ed| ed.editing_id.as_deref() == Some(comment.id.as_str()))
                {
                    self.rows.push(FlatReviewRow::CommentEditor);
                    editor_placed = true;
                } else {
                    self.rows.push(FlatReviewRow::CommentCard { comment_idx });
                }
            }
        }
        if !editor_placed
            && self
                .editor
                .as_ref()
                .is_some_and(|ed| ed.anchor.path == file.path)
        {
            self.rows.push(FlatReviewRow::CommentEditor);
        }

        if file.truncated || !file.diff_loaded {
            self.rows.push(FlatReviewRow::TruncatedNotice { file_idx });
        }
        if let Some(ix) = self.focused_row {
            if ix >= self.rows.len() {
                self.focused_row = None;
            }
        }
    }

    // -----------------------------------------------------------------------
    // Keyboard navigation (pure state machine)
    // -----------------------------------------------------------------------

    fn is_commentable_diff_row(&self, row_idx: usize) -> bool {
        let Some(FlatReviewRow::DiffLine {
            file_idx,
            hunk_idx,
            line_idx,
        }) = self.rows.get(row_idx)
        else {
            return false;
        };
        self.snapshot
            .as_ref()
            .and_then(|s| s.files.get(*file_idx))
            .and_then(|f| f.hunks.get(*hunk_idx))
            .and_then(|h| h.lines.get(*line_idx))
            .and_then(line_anchor)
            .is_some()
    }

    /// Move keyboard focus to the next (`delta > 0`) or previous (`delta < 0`) commentable diff line.
    pub fn move_focused_line(&mut self, delta: isize) -> Option<usize> {
        if self.rows.is_empty() || delta == 0 {
            return None;
        }
        let commentable: Vec<usize> = (0..self.rows.len())
            .filter(|&i| self.is_commentable_diff_row(i))
            .collect();
        if commentable.is_empty() {
            return None;
        }
        let next = match self.focused_row {
            None => {
                if delta > 0 {
                    commentable[0]
                } else {
                    *commentable.last()?
                }
            }
            Some(cur) => {
                if delta > 0 {
                    commentable
                        .iter()
                        .copied()
                        .find(|&ix| ix > cur)
                        .unwrap_or(*commentable.last()?)
                } else {
                    commentable
                        .iter()
                        .rev()
                        .copied()
                        .find(|&ix| ix < cur)
                        .unwrap_or(commentable[0])
                }
            }
        };
        self.focused_row = Some(next);
        Some(next)
    }

    /// Open the inline comment editor on the currently focused diff line (or the first commentable line).
    pub fn open_comment_at_focused_line(&mut self) -> Option<String> {
        let row_idx = self
            .focused_row
            .filter(|&ix| self.is_commentable_diff_row(ix))
            .or_else(|| self.move_focused_line(1))?;
        let FlatReviewRow::DiffLine {
            file_idx,
            hunk_idx,
            line_idx,
        } = *self.rows.get(row_idx)?
        else {
            return None;
        };
        self.focused_row = Some(row_idx);
        self.open_comment_for_line(file_idx, hunk_idx, line_idx, false)
    }

    /// Jump to the next/previous hunk within the current file, or advance to the
    /// next/previous changed file once at the file boundary.
    pub fn step_hunk_or_file(&mut self, delta: isize) -> Option<usize> {
        if delta == 0 {
            return None;
        }
        // Collect the first commentable DiffLine row inside each hunk of the current file.
        let mut hunk_targets: Vec<usize> = Vec::new();
        let mut in_hunk = false;
        for (ix, row) in self.rows.iter().enumerate() {
            match row {
                FlatReviewRow::HunkHeader { .. } => {
                    in_hunk = true;
                }
                FlatReviewRow::DiffLine { .. } if in_hunk && self.is_commentable_diff_row(ix) => {
                    hunk_targets.push(ix);
                    in_hunk = false;
                }
                _ => {}
            }
        }

        if delta > 0 {
            if let Some(cur) = self.focused_row {
                if let Some(next_hunk_row) = hunk_targets.iter().copied().find(|&ix| ix > cur) {
                    self.focused_row = Some(next_hunk_row);
                    return Some(next_hunk_row);
                }
            } else if let Some(&first_hunk_row) = hunk_targets.first() {
                self.focused_row = Some(first_hunk_row);
                return Some(first_hunk_row);
            }
        } else if let Some(cur) = self.focused_row {
            // Find the hunk containing `cur` so jumping backwards goes to the previous hunk start.
            let prev_hunk_row = hunk_targets
                .iter()
                .rev()
                .copied()
                .find(|&ix| ix < cur);
            if let Some(target_row) = prev_hunk_row {
                self.focused_row = Some(target_row);
                return Some(target_row);
            }
        } else if let Some(&last_hunk_row) = hunk_targets.last() {
            self.focused_row = Some(last_hunk_row);
            return Some(last_hunk_row);
        }

        let file_count = self.snapshot.as_ref().map_or(0, |s| s.files.len());
        if file_count <= 1 {
            return None;
        }
        let target_file = if delta > 0 {
            self.selected_file.checked_add(1).filter(|&i| i < file_count)?
        } else {
            self.selected_file.checked_sub(1)?
        };
        if !self.select_file(target_file) {
            return None;
        }
        let first_or_last = if delta > 0 {
            (0..self.rows.len()).find(|&i| self.is_commentable_diff_row(i))
        } else {
            (0..self.rows.len())
                .rev()
                .find(|&i| self.is_commentable_diff_row(i))
        };
        self.focused_row = first_or_last;
        first_or_last.or(Some(0))
    }
}

/// Short single-letter badge shown in the changed-files sidebar.
pub fn file_change_badge(kind: &FileChangeKind) -> &'static str {
    match kind {
        FileChangeKind::Modified => "M",
        FileChangeKind::Added => "A",
        FileChangeKind::Deleted => "D",
        FileChangeKind::Renamed { .. } => "R",
        FileChangeKind::Untracked => "?",
        FileChangeKind::TypeChanged => "T",
    }
}

/// Human-readable origin label for a changed file.
pub fn origin_label(origin: ChangeOrigin) -> &'static str {
    match origin {
        ChangeOrigin::Committed => "Committed",
        ChangeOrigin::Uncommitted => "Uncommitted",
        ChangeOrigin::Both => "Committed + Uncommitted",
    }
}

/// Format a file path, preserving rename source when present.
pub fn format_file_path(file: &ReviewFile) -> String {
    match &file.kind {
        FileChangeKind::Renamed { from } if from != &file.path => format!("{from} → {}", file.path),
        _ => match file.old_path.as_deref() {
            Some(old) if old != file.path => format!("{old} → {}", file.path),
            _ => file.path.clone(),
        },
    }
}

/// Format the commit/uncommitted summary line for [`FlatReviewRow::CommitBanner`].
pub fn format_commit_banner(commit_count: usize, has_uncommitted: bool) -> String {
    let commits_part = match commit_count {
        0 => None,
        1 => Some("1 commit ahead of base".to_string()),
        n => Some(format!("{n} commits ahead of base")),
    };
    match (commits_part, has_uncommitted) {
        (Some(c), true) => format!("{c} · Uncommitted changes present"),
        (Some(c), false) => c,
        (None, true) => "Uncommitted working tree changes".to_string(),
        (None, false) => "No commits ahead of base".to_string(),
    }
}

/// Classify whether a snapshot error string means the target directory is not inside a Git repository.
pub fn is_not_git_repository_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("not inside a git repository") || lower.contains("not a git repository")
}

/// Decision returned by [`ReviewViewState::request_send_feedback_or_confirm`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedbackSendDecision {
    Blocked,
    NeedsResumeConfirm,
    Dispatch(ReviewTarget, Vec<ReviewComment>),
}

/// Shorten a long file path using middle ellipsis while keeping the filename visible.
pub fn middle_ellipsis_path(path: &str, max_chars: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= max_chars || max_chars < 5 {
        return path.to_string();
    }
    if let Some((from, to)) = path.split_once(" → ") {
        let to_len = to.chars().count();
        if to_len + 4 < max_chars {
            let from_budget = max_chars - to_len - 3;
            let short_from = middle_ellipsis_path(from, from_budget.max(5));
            return format!("{short_from} → {to}");
        }
    }
    let sep_pos = path.rfind(['/', '\\']);
    if let Some(byte_pos) = sep_pos {
        let file_name = &path[byte_pos + 1..];
        let file_chars = file_name.chars().count();
        // Reserve room for `…/` plus the full filename when it fits.
        if file_chars + 2 < max_chars {
            let prefix_budget = max_chars - file_chars - 2;
            let prefix: String = chars.iter().take(prefix_budget).collect();
            let prefix_trimmed = prefix.trim_end_matches(['/', '\\']);
            return format!("{prefix_trimmed}…/{file_name}");
        }
    }
    let head = (max_chars - 1) / 2;
    let tail = max_chars - 1 - head;
    let start: String = chars.iter().take(head).collect();
    let end: String = chars.iter().skip(chars.len() - tail).collect();
    format!("{start}…{end}")
}

/// Format a UNIX timestamp (seconds) as `HH:MM UTC` without external dependencies.
pub fn format_snapshot_time_utc(unix_secs: i64) -> String {
    let day_secs = unix_secs.rem_euclid(86_400);
    let hours = day_secs / 3_600;
    let minutes = (day_secs % 3_600) / 60;
    format!("{hours:02}:{minutes:02} UTC")
}

/// Current UNIX timestamp in whole seconds (used outside render functions).
pub fn current_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
