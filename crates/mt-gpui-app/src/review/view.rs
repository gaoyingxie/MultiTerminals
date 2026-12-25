//! Native GPUI virtual-scrolled code review view (Graphite style).
//!
//! All `render*` helpers are pure projections of [`ReviewViewState`] — zero I/O,
//! zero locks, zero git calls. Asynchronous loading, feedback delivery, and
//! transactional worktree merges are delegated to the shell via [`ReviewViewEvent`].

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    IntoElement, KeyDownEvent, ListAlignment, ListOffset, ListState, MouseButton, Render,
    SharedString, Subscription, Window,
};
use gpui_component::tooltip::Tooltip;
use mt_core::review::{
    MergeOutcome, MergeStrategy, ReviewComment, ReviewFile, ReviewSnapshot, ReviewTarget,
    WorktreeMergeRequest,
};
use mt_gpui_theme::gpui_compat::{
    new_input_state, new_textarea_state, InputEvent, InputState, TextAreaSpec, TextareaState,
};
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY};
use mt_gpui_ui::{h_stack, v_stack, Button, EmptyState, PillBadge, SectionHead, Tone};

use super::comments::{render_feedback_banner, render_resume_confirm_banner};
use super::merge_panel::{
    render_clean_force_confirm_banner, render_merge_error_box, render_merge_panel,
    render_merge_unavailable_panel,
};
use super::model::{
    file_change_badge, format_file_path, middle_ellipsis_path, origin_label, FeedbackSendDecision,
    ReviewViewState,
};
use super::rows::{change_kind_color, origin_tone, render_commit_row, render_review_row};

const FILE_SIDEBAR_WIDTH: f32 = 240.0;
pub(super) const DIFF_ROW_HEIGHT: f32 = 22.0;

/// Shell actions requested by user interactions inside [`ReviewView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewViewEvent {
    Refresh {
        target: ReviewTarget,
    },
    LoadSingleFile {
        target: ReviewTarget,
        path: String,
    },
    SendFeedback {
        target: ReviewTarget,
        comments: Vec<ReviewComment>,
        confirmed_resume: bool,
    },
    SendConflictFeedback {
        target: ReviewTarget,
        worker_id: String,
        conflicts: Vec<String>,
        target_branch: Option<String>,
    },
    OpenWorkerChat {
        worker_id: String,
    },
    MergeWorktree {
        target: ReviewTarget,
        request: WorktreeMergeRequest,
    },
    CleanWorktree {
        target: ReviewTarget,
        worker_id: String,
        force: bool,
    },
}

/// GPUI entity rendering the changed-files sidebar, review toolbar, collapsible
/// merge panel, and virtual-scrolled diff pane with inline comments.
pub struct ReviewView {
    theme: GraphiteTheme,
    state: ReviewViewState,
    list_state: ListState,
    focus_handle: FocusHandle,
    comment_input: Entity<TextareaState>,
    merge_message_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ReviewViewEvent> for ReviewView {}

impl ReviewView {
    pub fn new(
        theme: GraphiteTheme,
        target: ReviewTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let list_state = ListState::new(0, ListAlignment::Top, px(400.))
            .with_uniform_item_height(px(DIFF_ROW_HEIGHT));
        let comment_input = cx.new(|cx| {
            new_textarea_state(
                window,
                cx,
                TextAreaSpec::new("Write review comment…").auto_grow(2, 6),
            )
        });
        let merge_message_input = cx.new(|cx| {
            new_input_state(
                window,
                cx,
                "Optional commit message (defaults to chore(worker): …)",
            )
        });

        let comment_sub = cx.subscribe(&comment_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value().to_string();
                this.state.set_editor_body(value);
            }
        });
        let merge_msg_sub =
            cx.subscribe(&merge_message_input, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().to_string();
                    this.state.set_merge_commit_message(value);
                }
            });

        Self {
            theme,
            state: ReviewViewState::new(target),
            list_state,
            focus_handle: cx.focus_handle(),
            comment_input,
            merge_message_input,
            _subscriptions: vec![comment_sub, merge_msg_sub],
        }
    }

    pub fn state(&self) -> &ReviewViewState {
        &self.state
    }

    pub(super) fn theme(&self) -> GraphiteTheme {
        self.theme
    }

    pub(super) fn comment_input(&self) -> &Entity<TextareaState> {
        &self.comment_input
    }

    pub fn set_theme(&mut self, theme: GraphiteTheme, cx: &mut Context<Self>) {
        if self.theme != theme {
            self.theme = theme;
            cx.notify();
        }
    }

    pub fn set_target(&mut self, target: ReviewTarget, cx: &mut Context<Self>) -> bool {
        let changed = self.state.set_target(target);
        if changed {
            self.sync_list_state_top();
            cx.notify();
        }
        changed
    }

    pub fn begin_loading(&mut self, cx: &mut Context<Self>) {
        self.state.begin_loading();
        cx.notify();
    }

    pub fn apply_snapshot(&mut self, snap: ReviewSnapshot, cx: &mut Context<Self>) {
        self.state.apply_snapshot(snap);
        self.sync_list_state_preserving_scroll();
        cx.notify();
    }

    pub fn apply_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.state.apply_error(error);
        cx.notify();
    }

    pub fn begin_single_file_loading(&mut self, path: String, cx: &mut Context<Self>) {
        self.state.begin_single_file_loading(path);
        cx.notify();
    }

    pub fn apply_single_file(&mut self, file: ReviewFile, cx: &mut Context<Self>) {
        if self.state.apply_single_file(file) {
            self.sync_list_state_preserving_scroll();
        }
        cx.notify();
    }

    pub fn apply_single_file_error(&mut self, path: &str, error: String, cx: &mut Context<Self>) {
        self.state.apply_single_file_error(path, error);
        cx.notify();
    }

    pub fn open_merge_panel(&mut self, cx: &mut Context<Self>) {
        self.state.open_merge_panel();
        cx.notify();
    }

    pub fn dismiss_inline_panel(&mut self, cx: &mut Context<Self>) -> bool {
        let had_editor = self.state.editor.is_some();
        let dismissed = self.state.dismiss_inline_panel();
        if dismissed {
            if had_editor {
                self.sync_list_state_preserving_scroll();
            }
            cx.notify();
        }
        dismissed
    }

    pub fn apply_feedback_sent(
        &mut self,
        sent_count: usize,
        clear_comments: bool,
        worker_label: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.state
            .apply_feedback_sent(sent_count, clear_comments, worker_label);
        if clear_comments {
            self.sync_list_state_preserving_scroll();
        }
        cx.notify();
    }

    pub fn apply_feedback_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.state.apply_feedback_error(error);
        cx.notify();
    }

    pub fn apply_merge_outcome(&mut self, outcome: MergeOutcome, cx: &mut Context<Self>) {
        self.state.apply_merge_outcome(outcome);
        cx.notify();
    }

    pub fn apply_merge_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.state.apply_merge_error(error);
        cx.notify();
    }

    pub fn apply_clean_success(&mut self, cx: &mut Context<Self>) {
        self.state.apply_clean_success();
        cx.notify();
    }

    pub fn apply_clean_error(&mut self, error: String, cx: &mut Context<Self>) {
        if error.contains(mt_core::review::WORKTREE_CLEAN_UNSAFE_ERR_MARKER) {
            self.state.require_clean_force_confirmation(&error);
        } else {
            self.state.apply_clean_error(error);
        }
        cx.notify();
    }

    pub fn set_worker_is_active(&mut self, active: Option<bool>, cx: &mut Context<Self>) {
        if self.state.worker_is_active != active {
            self.state.set_worker_is_active(active);
            cx.notify();
        }
    }

    pub fn require_resume_confirmation(&mut self, cx: &mut Context<Self>) {
        self.state.require_resume_confirmation();
        cx.notify();
    }

    pub fn mark_snapshot_stale(&mut self, cx: &mut Context<Self>) {
        if self.state.mark_snapshot_stale() {
            cx.notify();
        }
    }

    pub fn has_focused_text_input(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.comment_input.read(cx).focus_handle(cx).is_focused(window)
            || self
                .merge_message_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
    }

    /// Handle Review keyboard navigation (`j`/`k`/arrows, `n`/`p`, `Enter`) when no text
    /// input has focus. Returns `true` when the keystroke was consumed.
    pub fn handle_navigation_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.has_focused_text_input(window, cx) {
            return false;
        }
        let mods = &event.keystroke.modifiers;
        if mods.control || mods.platform || mods.alt {
            return false;
        }
        let key = event.keystroke.key.to_ascii_lowercase();
        match key.as_str() {
            "j" | "down" => {
                if let Some(ix) = self.state.move_focused_line(1) {
                    self.list_state.scroll_to_reveal_item(ix);
                    cx.notify();
                    return true;
                }
                false
            }
            "k" | "up" => {
                if let Some(ix) = self.state.move_focused_line(-1) {
                    self.list_state.scroll_to_reveal_item(ix);
                    cx.notify();
                    return true;
                }
                false
            }
            "n" => {
                let prev_file = self.state.selected_file;
                if let Some(ix) = self.state.step_hunk_or_file(1) {
                    if self.state.selected_file != prev_file {
                        self.sync_list_state_top();
                    }
                    self.list_state.scroll_to_reveal_item(ix);
                    cx.notify();
                    return true;
                }
                false
            }
            "p" => {
                let prev_file = self.state.selected_file;
                if let Some(ix) = self.state.step_hunk_or_file(-1) {
                    if self.state.selected_file != prev_file {
                        self.sync_list_state_top();
                    }
                    self.list_state.scroll_to_reveal_item(ix);
                    cx.notify();
                    return true;
                }
                false
            }
            "enter" | "return" => {
                if let Some(initial_body) = self.state.open_comment_at_focused_line() {
                    self.comment_input.update(cx, |s, cx| {
                        if s.value().as_ref() != initial_body.as_str() {
                            s.set_value(initial_body, window, cx);
                        }
                        s.focus(window, cx);
                    });
                    self.sync_list_state_preserving_scroll();
                    if let Some(ix) = self.state.focused_row {
                        self.list_state.scroll_to_reveal_item(ix);
                    }
                    cx.notify();
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    // -----------------------------------------------------------------------
    // User interaction handlers (invoked by child element callbacks)
    // -----------------------------------------------------------------------

    fn select_file(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.state.select_file(idx) {
            self.sync_list_state_top();
            cx.notify();
        }
    }

    pub(super) fn request_refresh(&mut self, cx: &mut Context<Self>) {
        cx.emit(ReviewViewEvent::Refresh {
            target: self.state.target.clone(),
        });
    }

    fn toggle_wrap_lines(&mut self, cx: &mut Context<Self>) {
        self.state.toggle_wrap_lines();
        self.sync_list_state_preserving_scroll();
        cx.notify();
    }

    pub(super) fn request_single_file(&mut self, path: String, cx: &mut Context<Self>) {
        cx.emit(ReviewViewEvent::LoadSingleFile {
            target: self.state.target.clone(),
            path,
        });
    }

    pub(super) fn click_diff_line(
        &mut self,
        file_idx: usize,
        hunk_idx: usize,
        line_idx: usize,
        shift_extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(initial_body) =
            self.state
                .open_comment_for_line(file_idx, hunk_idx, line_idx, shift_extend)
        {
            self.comment_input.update(cx, |s, cx| {
                if s.value().as_ref() != initial_body.as_str() {
                    s.set_value(initial_body, window, cx);
                }
                s.focus(window, cx);
            });
            self.sync_list_state_preserving_scroll();
            cx.notify();
        }
    }

    pub(super) fn edit_comment(
        &mut self,
        comment_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(body) = self.state.open_comment_for_edit(comment_id) {
            self.comment_input.update(cx, |s, cx| {
                s.set_value(body, window, cx);
                s.focus(window, cx);
            });
            self.sync_list_state_preserving_scroll();
            cx.notify();
        }
    }

    pub(super) fn cancel_comment_editor(&mut self, cx: &mut Context<Self>) {
        if self.state.cancel_comment_editor() {
            self.sync_list_state_preserving_scroll();
            cx.notify();
        }
    }

    pub(super) fn save_comment_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.comment_input.read(cx).value().to_string();
        self.state.set_editor_body(body);
        if self.state.save_comment_draft().is_ok() {
            self.comment_input
                .update(cx, |s, cx| s.set_value(String::new(), window, cx));
            self.sync_list_state_preserving_scroll();
        }
        cx.notify();
    }

    pub(super) fn delete_comment(&mut self, comment_id: &str, cx: &mut Context<Self>) {
        if self.state.delete_comment(comment_id) {
            self.sync_list_state_preserving_scroll();
            cx.notify();
        }
    }

    fn request_send_feedback(&mut self, cx: &mut Context<Self>) {
        match self.state.request_send_feedback_or_confirm(false) {
            FeedbackSendDecision::Dispatch(target, comments) => {
                cx.notify();
                cx.emit(ReviewViewEvent::SendFeedback {
                    target,
                    comments,
                    confirmed_resume: false,
                });
            }
            FeedbackSendDecision::NeedsResumeConfirm => {
                cx.notify();
            }
            FeedbackSendDecision::Blocked => {}
        }
    }

    pub(super) fn confirm_send_feedback_resume(&mut self, cx: &mut Context<Self>) {
        if let FeedbackSendDecision::Dispatch(target, comments) =
            self.state.request_send_feedback_or_confirm(true)
        {
            cx.notify();
            cx.emit(ReviewViewEvent::SendFeedback {
                target,
                comments,
                confirmed_resume: true,
            });
        }
    }

    pub(super) fn cancel_resume_confirmation(&mut self, cx: &mut Context<Self>) {
        if self.state.cancel_resume_confirmation() {
            cx.notify();
        }
    }

    pub(super) fn request_send_conflicts(
        &mut self,
        worker_id: String,
        conflicts: Vec<String>,
        target_branch: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.state.begin_sending_conflict_feedback() {
            cx.notify();
            cx.emit(ReviewViewEvent::SendConflictFeedback {
                target: self.state.target.clone(),
                worker_id,
                conflicts,
                target_branch,
            });
        }
    }

    pub(super) fn request_open_worker_chat(&mut self, worker_id: String, cx: &mut Context<Self>) {
        cx.emit(ReviewViewEvent::OpenWorkerChat { worker_id });
    }

    pub(super) fn dismiss_feedback_banner(&mut self, cx: &mut Context<Self>) {
        self.state.dismiss_feedback_banner();
        cx.notify();
    }

    fn toggle_merge_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let opened = self.state.toggle_merge_panel();
        if opened {
            let current = self.state.merge.commit_message.clone();
            self.merge_message_input.update(cx, |s, cx| {
                if s.value().as_ref() != current.as_str() {
                    s.set_value(current, window, cx);
                }
            });
        }
        cx.notify();
    }

    pub(super) fn close_merge_panel(&mut self, cx: &mut Context<Self>) {
        if self.state.close_merge_panel() {
            cx.notify();
        }
    }

    pub(super) fn set_merge_strategy(&mut self, strategy: MergeStrategy, cx: &mut Context<Self>) {
        self.state.set_merge_strategy(strategy);
        cx.notify();
    }

    pub(super) fn toggle_merge_auto_clean(&mut self, cx: &mut Context<Self>) {
        self.state.toggle_merge_auto_clean();
        cx.notify();
    }

    pub(super) fn confirm_merge(&mut self, allow_branch_mismatch: bool, cx: &mut Context<Self>) {
        let msg = self.merge_message_input.read(cx).value().to_string();
        self.state.set_merge_commit_message(msg);
        if let Some(request) = self.state.begin_merge(allow_branch_mismatch) {
            cx.notify();
            cx.emit(ReviewViewEvent::MergeWorktree {
                target: self.state.target.clone(),
                request,
            });
        } else {
            cx.notify();
        }
    }

    pub(super) fn request_clean_worktree(&mut self, cx: &mut Context<Self>) {
        if let Some(worker_id) = self.state.begin_clean_worktree_with_force(false) {
            cx.notify();
            cx.emit(ReviewViewEvent::CleanWorktree {
                target: self.state.target.clone(),
                worker_id,
                force: false,
            });
        } else {
            cx.notify();
        }
    }

    pub(super) fn confirm_force_clean_worktree(&mut self, cx: &mut Context<Self>) {
        if let Some(worker_id) = self.state.confirm_force_clean_worktree() {
            cx.notify();
            cx.emit(ReviewViewEvent::CleanWorktree {
                target: self.state.target.clone(),
                worker_id,
                force: true,
            });
        } else {
            cx.notify();
        }
    }

    pub(super) fn cancel_clean_confirmation(&mut self, cx: &mut Context<Self>) {
        if self.state.cancel_clean_force_confirmation() {
            cx.notify();
        }
    }

    fn sync_list_state_top(&self) {
        self.list_state
            .reset_with_uniform_height(self.state.rows.len(), px(DIFF_ROW_HEIGHT));
    }

    fn sync_list_state_preserving_scroll(&self) {
        let top = self.list_state.logical_scroll_top();
        let len = self.state.rows.len();
        self.list_state
            .reset_with_uniform_height(len, px(DIFF_ROW_HEIGHT));
        if len > 0 && (top.item_ix > 0 || top.offset_in_item > px(0.)) {
            self.list_state.scroll_to(ListOffset {
                item_ix: top.item_ix.min(len - 1),
                offset_in_item: top.offset_in_item,
            });
        }
    }

    // -----------------------------------------------------------------------
    // Pure render projections (zero I/O, zero locks, zero side effects)
    // -----------------------------------------------------------------------

    fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let snap = self.state.snapshot.as_ref();
        let file_count = snap.map_or(0, |s| s.files.len());
        let (total_adds, total_dels) =
            snap.map_or((0, 0), |s| (s.total_additions, s.total_deletions));

        let header = h_stack(6.)
            .flex_none().justify_between().h(px(36.)).px(px(10.))
            .border_b_1().border_color(theme.rule.to_hsla())
            .child(
                div()
                    .flex_1().min_w_0().text_size(px(theme.type_scale.small))
                    .font_weight(FontWeight::SEMIBOLD).text_color(theme.fg.to_hsla()).text_ellipsis()
                    .child(format!("Changed files ({file_count})")),
            )
            .when(file_count > 0, |el| {
                el.child(
                    h_stack(4.)
                        .flex_none().font_family(MONO_FONT_FAMILY).text_size(px(theme.type_scale.micro))
                        .child(div().text_color(theme.ok.to_hsla()).child(format!("+{total_adds}")))
                        .child(div().text_color(theme.danger.to_hsla()).child(format!("-{total_dels}"))),
                )
            });

        let files_scroll = div()
            .id("review-file-list")
            .flex_1().min_h_0().min_w_0().overflow_y_scroll().py(px(4.)).px(px(6.))
            .child(match snap {
                Some(s) if !s.files.is_empty() => v_stack(1.)
                    .w_full()
                    .children(s.files.iter().enumerate().map(|(idx, file)| {
                        self.render_file_row(idx, file, idx == self.state.selected_file, cx)
                    }))
                    .into_any_element(),
                _ => div()
                    .px(px(6.)).py(px(8.)).text_size(px(theme.type_scale.small))
                    .text_color(theme.fg_faint.to_hsla())
                    .child(if self.state.loading {
                        "Loading…"
                    } else if self.state.is_not_git_repo() {
                        "Not a Git repository"
                    } else {
                        "No changed files"
                    })
                    .into_any_element(),
            });

        div()
            .w(px(FILE_SIDEBAR_WIDTH)).flex_none().min_w_0().h_full().flex().flex_col()
            .border_r_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla())
            .child(header)
            .child(files_scroll)
            .children(snap.map(|s| self.render_commits_footer(s)))
            .into_any_element()
    }

    fn render_file_row(
        &self,
        idx: usize,
        file: &ReviewFile,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let comment_count = self.state.comment_count_for_path(&file.path);
        let full_path_tip = SharedString::from(format_file_path(file));
        let display_path = middle_ellipsis_path(&file.path, 24);
        h_stack(6.)
            .id(SharedString::from(format!("review-file-row-{idx}")))
            .w_full().min_w_0().h(px(26.)).px(px(6.))
            .rounded(px(theme.metrics.radius)).cursor_pointer()
            .when(selected, |el| el.bg(theme.session_active.to_hsla()))
            .when(!selected, |el| el.hover(|s| s.bg(theme.row_hover.to_hsla())))
            .tooltip(move |window, cx| Tooltip::new(full_path_tip.clone()).build(window, cx))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.select_file(idx, cx);
            }))
            .child(
                div()
                    .w(px(14.)).flex_none().font_family(MONO_FONT_FAMILY)
                    .text_size(px(theme.type_scale.micro)).font_weight(FontWeight::SEMIBOLD)
                    .text_color(change_kind_color(&theme, &file.kind))
                    .child(file_change_badge(&file.kind)),
            )
            .child(
                div()
                    .flex_1().min_w_0().font_family(MONO_FONT_FAMILY)
                    .text_size(px(theme.type_scale.small))
                    .text_color(if selected { theme.fg.to_hsla() } else { theme.fg_dim.to_hsla() })
                    .truncate()
                    .child(display_path),
            )
            .when(comment_count > 0, |el| {
                el.child(PillBadge::new(theme, comment_count.to_string(), Tone::Accent))
            })
            .when(!file.is_binary, |el| {
                el.child(
                    h_stack(3.)
                        .flex_none().font_family(MONO_FONT_FAMILY).text_size(px(theme.type_scale.micro))
                        .when(file.additions > 0, |e| {
                            e.child(div().text_color(theme.ok.to_hsla()).child(format!("+{}", file.additions)))
                        })
                        .when(file.deletions > 0, |e| {
                            e.child(div().text_color(theme.danger.to_hsla()).child(format!("-{}", file.deletions)))
                        }),
                )
            })
            .when(file.is_binary, |el| {
                el.child(
                    div()
                        .flex_none().text_size(px(theme.type_scale.micro))
                        .text_color(theme.fg_faint.to_hsla()).child("BIN"),
                )
            })
            .into_any_element()
    }

    fn render_commits_footer(&self, snap: &ReviewSnapshot) -> AnyElement {
        let theme = self.theme;
        let is_workspace = self.state.is_workspace_target();
        let mut content = v_stack(4.).w_full();
        if snap.has_uncommitted {
            content = content.child(
                h_stack(6.)
                    .px(px(6.)).py(px(3.)).rounded(px(theme.metrics.radius))
                    .bg(theme.warn.with_alpha(0.12).to_hsla())
                    .child(div().size(px(6.)).flex_none().rounded_full().bg(theme.warn.to_hsla()))
                    .child(
                        div()
                            .flex_1().min_w_0().text_size(px(theme.type_scale.micro))
                            .text_color(theme.warn.to_hsla()).truncate()
                            .child("Uncommitted changes"),
                    ),
            );
        }
        if is_workspace {
            if !snap.has_uncommitted {
                content = content.child(
                    div()
                        .px(px(4.)).text_size(px(theme.type_scale.micro))
                        .text_color(theme.fg_faint.to_hsla()).child("Working tree is clean"),
                );
            }
        } else if snap.commits.is_empty() {
            content = content.child(
                div()
                    .px(px(4.)).text_size(px(theme.type_scale.micro))
                    .text_color(theme.fg_faint.to_hsla()).child("No commits ahead of base"),
            );
        } else {
            content = content.children(snap.commits.iter().map(|c| render_commit_row(&theme, c)));
        }

        let heading = if is_workspace {
            "Working tree".to_string()
        } else {
            format!("Commits ({})", snap.commits.len())
        };

        v_stack(6.)
            .flex_none().max_h(px(180.)).border_t_1().border_color(theme.rule.to_hsla())
            .px(px(10.)).py(px(8.))
            .child(SectionHead::new(theme, heading))
            .child(div().id("review-commits-scroll").flex_1().min_h_0().overflow_y_scroll().child(content))
            .into_any_element()
    }

    fn render_diff_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let selected = self.state.selected_file_record();
        let full_path = selected.map(format_file_path).unwrap_or_else(|| "Review".to_string());
        let path_label = middle_ellipsis_path(&full_path, 56);
        let top_path_tip = selected.map(|_| SharedString::from(full_path.clone()));
        let pending_comments = self.state.comment_count();
        let send_label = if self.state.sending_feedback {
            "Sending…".to_string()
        } else if pending_comments > 0 {
            format!("Send feedback ({pending_comments})")
        } else {
            "Send feedback".to_string()
        };

        let send_btn = {
            let btn = Button::new(theme, "review-send-feedback", send_label)
                .primary().sm().disabled(!self.state.can_send_feedback())
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.request_send_feedback(cx);
                }));
            if let Some(tip) = self.state.send_feedback_tooltip() {
                btn.tooltip(tip)
            } else {
                btn
            }
        };

        let wrap_btn = {
            let label = if self.state.wrap_lines { "Wrap: On" } else { "Wrap" };
            let btn = Button::new(theme, "review-toggle-wrap", label)
                .sm()
                .tooltip("Toggle line wrapping for long diff lines")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.toggle_wrap_lines(cx);
                }));
            if self.state.wrap_lines {
                btn.secondary()
            } else {
                btn.ghost()
            }
        };

        let merge_btn = self.state.show_merge_button().then(|| {
            let label = if self.state.merge.open { "Hide Merge" } else { "Merge…" };
            Button::new(theme, "review-toggle-merge", label)
                .ghost().sm()
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.toggle_merge_panel(window, cx);
                }))
        });

        let freshness_chip = self.state.snapshot_loaded_label.as_ref().map(|label| {
            let (text, color) = if self.state.snapshot_stale {
                (format!("Stale · {label}"), theme.warn.to_hsla())
            } else {
                (label.clone(), theme.fg_faint.to_hsla())
            };
            div()
                .flex_none()
                .text_size(px(theme.type_scale.micro))
                .text_color(color)
                .child(text)
        });

        let refresh_btn = Button::new(
            theme,
            "review-refresh",
            if self.state.loading { "Refreshing…" } else { "Refresh" },
        )
        .ghost().sm().disabled(self.state.loading)
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.request_refresh(cx);
        }));

        let top_bar = h_stack(8.)
            .flex_none().justify_between().h(px(36.)).px(px(12.))
            .border_b_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla())
            .child(
                h_stack(8.)
                    .flex_1().min_w_0()
                    .child(
                        {
                            let path_el = div()
                                .id("review-top-path")
                                .flex_1().min_w_0().font_family(MONO_FONT_FAMILY)
                                .text_size(px(theme.type_scale.small)).font_weight(FontWeight::MEDIUM)
                                .text_color(theme.fg.to_hsla()).truncate()
                                .child(path_label);
                            if let Some(tip) = top_path_tip {
                                path_el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                            } else {
                                path_el
                            }
                        },
                    )
                    .when_some(selected, |el, file| {
                        el.child(PillBadge::new(theme, origin_label(file.origin), origin_tone(file.origin)))
                    })
                    .when(
                        self.state.snapshot.as_ref().is_some_and(|s| s.merged),
                        |el| el.child(PillBadge::new(theme, "Merged", Tone::Ok)),
                    ),
            )
            .child(
                h_stack(6.)
                    .flex_none()
                    .child(send_btn)
                    .child(wrap_btn)
                    .children(merge_btn)
                    .children(freshness_chip)
                    .child(refresh_btn),
            );

        let feedback_bar = self
            .state
            .feedback_banner
            .as_ref()
            .map(|banner| render_feedback_banner(&theme, banner, cx));

        let resume_confirm_bar = self.state.pending_resume_feedback.then(|| {
            render_resume_confirm_banner(&theme, pending_comments, self.state.sending_feedback, cx)
        });

        let clean_force_confirm_bar = self.state.merge.clean_force_confirm.as_deref().map(|reason| {
            render_clean_force_confirm_banner(&theme, reason, self.state.merge.clean_busy, cx)
        });

        let merge_panel = if self.state.merge.open {
            if let Some(snap) = self.state.snapshot.as_ref() {
                Some(render_merge_panel(
                    &theme,
                    snap,
                    &self.state.merge,
                    &self.merge_message_input,
                    self.state.sending_feedback,
                    cx,
                ))
            } else if let Some(err) = self.state.merge.error.as_deref() {
                Some(render_merge_unavailable_panel(
                    &theme,
                    err,
                    self.state.loading,
                    cx,
                ))
            } else {
                None
            }
        } else {
            None
        };

        let error_bar = (!self.state.is_not_git_repo())
            .then(|| self.state.error.as_ref())
            .flatten()
            .map(|err| {
                div()
                    .flex_none().px(px(12.)).py(px(6.))
                    .border_b_1().border_color(theme.danger.with_alpha(0.4).to_hsla())
                    .bg(theme.danger.with_alpha(0.10).to_hsla())
                    .text_size(px(theme.type_scale.small)).text_color(theme.danger.to_hsla())
                    .child(err.clone())
            });

        let body: AnyElement = if self.state.loading && self.state.snapshot.is_none() {
            div()
                .flex_1().min_h_0().flex().items_center().justify_center()
                .text_size(px(theme.type_scale.base_md)).text_color(theme.fg_faint.to_hsla())
                .child("Loading review snapshot…")
                .into_any_element()
        } else if let Some(snap) = self.state.snapshot.as_ref() {
            if snap.files.is_empty() {
                let empty_desc = if self.state.is_workspace_target() {
                    "Working tree is clean — no uncommitted or untracked changes to review."
                } else {
                    "This worktree matches its base commit with no modified or untracked files."
                };
                centered_empty(EmptyState::new(
                    theme,
                    "No changes to review",
                    empty_desc,
                ))
            } else {
                let weak = cx.entity().downgrade();
                gpui::list(self.list_state.clone(), move |ix, _window, cx| {
                    weak.upgrade()
                        .map(|entity| entity.update(cx, |this, cx| render_review_row(this, ix, cx)))
                        .unwrap_or_else(|| div().into_any_element())
                })
                .flex_1()
                .min_h_0()
                .into_any_element()
            }
        } else if self.state.is_not_git_repo() {
            let recheck = Button::new(theme, "review-empty-recheck", "Check again")
                .ghost().sm()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.request_refresh(cx);
                }));
            centered_empty(
                EmptyState::new(
                    theme,
                    "Not a Git repository",
                    "This project folder is not inside a Git repository, so there are no uncommitted Git changes to review.",
                )
                .action(recheck),
            )
        } else {
            let desc = self.state.error.clone().unwrap_or_else(|| {
                "Select Refresh to load changed files for this target.".to_string()
            });
            let retry = Button::new(theme, "review-empty-retry", "Retry")
                .ghost().sm()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.request_refresh(cx);
                }));
            centered_empty(EmptyState::new(theme, "Review unavailable", desc).action(retry))
        };

        let closed_merge_error_bar = (!self.state.merge.open)
            .then(|| self.state.merge.error.as_ref())
            .flatten()
            .map(|err| render_merge_error_box(&theme, err));

        div()
            .flex_1().min_w_0().min_h_0().flex().flex_col().bg(theme.canvas.to_hsla())
            .child(top_bar)
            .children(feedback_bar)
            .children(resume_confirm_bar)
            .children(clean_force_confirm_bar)
            .children(merge_panel)
            .children(closed_merge_error_bar)
            .children(error_bar)
            .child(body)
            .into_any_element()
    }
}

impl Render for ReviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("review-view-root")
            .track_focus(&self.focus_handle)
            .flex_1().min_h_0().min_w_0().size_full().flex().flex_row()
            .bg(self.theme.canvas.to_hsla())
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.handle_navigation_key(event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(self.render_sidebar(cx))
            .child(self.render_diff_pane(cx))
    }
}

fn centered_empty(empty: EmptyState) -> AnyElement {
    div()
        .flex_1().min_h_0().flex().items_center().justify_center().p(px(24.))
        .child(div().w_full().max_w(px(420.)).child(empty))
        .into_any_element()
}
