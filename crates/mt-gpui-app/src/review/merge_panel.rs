//! Safe worktree Merge / Squash / Cherry-pick panel state machine and GPUI renderer.
//!
//! All state transitions live in [`MergePanelState`] (zero GPUI types, zero I/O)
//! so strategy selection, commit messages, conflict feedback, branch mismatch
//! overrides, and cleanup states are fully unit-testable headlessly.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, Entity, FontWeight};
use mt_core::review::{MergeOutcome, MergeStrategy, ReviewSnapshot, ReviewTarget};
use mt_gpui_theme::gpui_compat::{themed_input, InputState};
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY};
use mt_gpui_ui::{
    h_stack, v_stack, Button, PillBadge, SegmentedControl, SegmentedOption, Tone,
};

use super::view::ReviewView;

/// Pure UI state for the collapsible worktree merge panel in [`super::ReviewView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergePanelState {
    pub open: bool,
    pub strategy: MergeStrategy,
    pub commit_message: String,
    pub auto_clean: bool,
    pub busy: bool,
    pub clean_busy: bool,
    pub outcome: Option<MergeOutcome>,
    pub error: Option<String>,
    pub clean_notice: Option<String>,
    /// Reason reported by the backend when non-forced cleanup found uncommitted or
    /// unmerged work; non-`None` renders an inline confirmation bar before `force=true`.
    pub clean_force_confirm: Option<String>,
}

impl Default for MergePanelState {
    fn default() -> Self {
        Self {
            open: false,
            strategy: MergeStrategy::MergeNoFf,
            commit_message: String::new(),
            auto_clean: false,
            busy: false,
            clean_busy: false,
            outcome: None,
            error: None,
            clean_notice: None,
            clean_force_confirm: None,
        }
    }
}

impl MergePanelState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn clear_transient_results(&mut self) {
        self.outcome = None;
        self.error = None;
        self.clean_notice = None;
    }

    pub fn open(&mut self) {
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn toggle(&mut self) -> bool {
        self.open = !self.open;
        self.open
    }

    pub fn set_strategy(&mut self, strategy: MergeStrategy) {
        if self.strategy != strategy {
            self.strategy = strategy;
            self.error = None;
        }
    }

    pub fn toggle_auto_clean(&mut self) {
        self.auto_clean = !self.auto_clean;
    }

    pub fn set_commit_message(&mut self, message: impl Into<String>) {
        self.commit_message = message.into();
    }

    pub fn confirm_label(&self) -> &'static str {
        if self.busy {
            return "Merging…";
        }
        match self.strategy {
            MergeStrategy::MergeNoFf => "Confirm Merge",
            MergeStrategy::SquashMerge => "Confirm Squash",
            MergeStrategy::CherryPick => "Confirm Cherry-pick",
        }
    }

    pub fn confirm_label_for(&self, merged: bool) -> &'static str {
        if merged {
            "Merged"
        } else {
            self.confirm_label()
        }
    }

    pub fn strategy_hint(&self) -> &'static str {
        match self.strategy {
            MergeStrategy::MergeNoFf => {
                "Creates a merge commit (--no-ff) preserving full branch history."
            }
            MergeStrategy::SquashMerge => {
                "Combines all worker commits into a single commit on the base branch."
            }
            MergeStrategy::CherryPick => {
                "Replays worker commits one by one onto the current base branch."
            }
        }
    }

    pub fn commit_message_placeholder(&self) -> &'static str {
        match self.strategy {
            MergeStrategy::CherryPick => {
                "Optional commit message (used only if auto-committing dirty worktree)"
            }
            MergeStrategy::MergeNoFf | MergeStrategy::SquashMerge => {
                "Optional commit message (defaults to chore(worker): …)"
            }
        }
    }

    pub fn trimmed_commit_message(&self) -> Option<String> {
        let trimmed = self.commit_message.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

/// Format the first 8 hex chars of a commit SHA for compact display.
pub fn short_commit_sha(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

/// Format a bounded file list with a `(+N more)` suffix when `total > files.len()`.
pub fn format_file_list_with_more(files: &[String], total: usize) -> String {
    let joined = files.join(", ");
    let effective_total = total.max(files.len());
    if effective_total > files.len() {
        format!("{joined} (+{} more)", effective_total - files.len())
    } else {
        joined
    }
}

/// Render the collapsible safe merge panel below the review top bar.
pub(super) fn render_merge_panel(
    theme: &GraphiteTheme,
    snap: &ReviewSnapshot,
    panel: &MergePanelState,
    msg_input: &Entity<InputState>,
    sending_feedback: bool,
    cx: &mut Context<ReviewView>,
) -> AnyElement {
    let worker_id = match &snap.target {
        ReviewTarget::Worker { worker_id } => Some(worker_id.clone()),
        ReviewTarget::Workspace { .. } => None,
    };
    let branch_name = snap.branch.as_deref().unwrap_or("(detached)");
    let base_name = snap
        .base_branch
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&snap.base_ref);

    let weak = cx.entity().downgrade();
    let strategy_picker = SegmentedControl::new(
        *theme,
        "review-merge-strategy",
        vec![
            SegmentedOption::new(MergeStrategy::MergeNoFf, "Merge (--no-ff)"),
            SegmentedOption::new(MergeStrategy::SquashMerge, "Squash"),
            SegmentedOption::new(MergeStrategy::CherryPick, "Cherry-pick"),
        ],
        panel.strategy,
    )
    .on_select(move |strategy, _, cx| {
        if let Some(entity) = weak.upgrade() {
            entity.update(cx, |this, cx| this.set_merge_strategy(strategy, cx));
        }
    });

    let header = h_stack(8.)
        .justify_between()
        .flex_wrap()
        .child(
            h_stack(8.)
                .flex_1()
                .min_w_0()
                .flex_wrap()
                .child(
                    div()
                        .text_size(px(theme.type_scale.small))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.fg.to_hsla())
                        .child("Merge worktree into base"),
                )
                .child(
                    div()
                        .font_family(MONO_FONT_FAMILY)
                        .text_size(px(theme.type_scale.micro))
                        .text_color(theme.fg_dim.to_hsla())
                        .child(format!("{branch_name} → {base_name}")),
                )
                .when(snap.has_uncommitted, |el| {
                    el.child(PillBadge::new(
                        *theme,
                        "Uncommitted changes will be auto-committed",
                        Tone::Warn,
                    ))
                })
                .when(snap.merged, |el| {
                    el.child(PillBadge::new(*theme, "Already merged", Tone::Ok))
                }),
        )
        .child(
            Button::new(*theme, "review-merge-close", "Close")
                .ghost()
                .xs()
                .disabled(panel.busy)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.close_merge_panel(cx);
                })),
        );

    let clean_label = if panel.auto_clean {
        "[x] Auto-clean worktree after merge"
    } else {
        "[ ] Auto-clean worktree after merge"
    };

    let controls_row = h_stack(8.)
        .justify_between()
        .flex_wrap()
        .child(
            Button::new(*theme, "review-merge-auto-clean", clean_label)
                .ghost()
                .xs()
                .disabled(panel.busy)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.toggle_merge_auto_clean(cx);
                })),
        )
        .child(
            h_stack(6.)
                .flex_none()
                .child(
                    Button::new(*theme, "review-merge-cancel", "Cancel")
                        .ghost()
                        .sm()
                        .disabled(panel.busy)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.close_merge_panel(cx);
                        })),
                )
                .child(
                    {
                        let confirm_btn = Button::new(
                            *theme,
                            "review-merge-confirm",
                            panel.confirm_label_for(snap.merged),
                        )
                        .primary()
                        .sm()
                        .disabled(panel.busy || snap.cleaned || snap.merged || worker_id.is_none())
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.confirm_merge(false, cx);
                        }));
                        if snap.merged {
                            confirm_btn.tooltip("This worktree has already been merged.")
                        } else {
                            confirm_btn
                        }
                    },
                ),
        );

    let mut box_el = v_stack(8.)
        .flex_none()
        .w_full()
        .px(px(12.))
        .py(px(10.))
        .border_b_1()
        .border_color(theme.rule_strong.to_hsla())
        .bg(theme.surface.to_hsla())
        .child(header)
        .child(
            h_stack(10.)
                .flex_wrap()
                .child(strategy_picker)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(theme.type_scale.micro))
                        .text_color(theme.fg_faint.to_hsla())
                        .child(panel.strategy_hint()),
                ),
        )
        .child(div().w_full().child(themed_input(theme, msg_input)))
        .child(controls_row);

    if snap.main_repo_untracked_total > 0 && !snap.merged {
        let summary = format_file_list_with_more(
            &snap.main_repo_untracked_files,
            snap.main_repo_untracked_total,
        );
        box_el = box_el.child(
            div()
                .px(px(10.))
                .py(px(6.))
                .rounded(px(theme.metrics.radius))
                .border_1()
                .border_color(theme.warn.with_alpha(0.4).to_hsla())
                .bg(theme.warn.with_alpha(0.10).to_hsla())
                .text_size(px(theme.type_scale.micro))
                .text_color(theme.warn.to_hsla())
                .child(format!(
                    "Heads up: main repository has {} untracked item(s) ({summary}). Unrelated untracked files will not block merge unless they conflict with incoming changes.",
                    snap.main_repo_untracked_total
                )),
        );
    }

    if let Some(err) = panel.error.as_ref() {
        box_el = box_el.child(render_merge_error_box(theme, err));
    }

    if let Some(outcome) = panel.outcome.as_ref() {
        box_el = box_el.child(render_merge_outcome_box(
            theme,
            snap,
            panel,
            outcome,
            worker_id.as_deref(),
            sending_feedback,
            cx,
        ));
    }

    if let Some(notice) = panel.clean_notice.as_ref() {
        box_el = box_el.child(
            div()
                .px(px(10.))
                .py(px(6.))
                .rounded(px(theme.metrics.radius))
                .border_1()
                .border_color(theme.ok.with_alpha(0.45).to_hsla())
                .bg(theme.ok.with_alpha(0.10).to_hsla())
                .text_size(px(theme.type_scale.small))
                .text_color(theme.ok.to_hsla())
                .child(notice.clone()),
        );
    }

    box_el.into_any_element()
}

/// Render an inline warning confirmation bar before a forced worktree cleanup.
pub(super) fn render_clean_force_confirm_banner(
    theme: &GraphiteTheme,
    reason: &str,
    busy: bool,
    cx: &mut Context<ReviewView>,
) -> AnyElement {
    let clean_detail = reason
        .split(mt_core::review::WORKTREE_CLEAN_UNSAFE_ERR_MARKER)
        .nth(1)
        .map(str::trim)
        .unwrap_or(reason)
        .trim_start_matches(':')
        .trim()
        .to_string();
    h_stack(10.)
        .flex_none()
        .justify_between()
        .flex_wrap()
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(theme.warn.with_alpha(0.45).to_hsla())
        .bg(theme.warn.with_alpha(0.10).to_hsla())
        .child(
            v_stack(2.)
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(theme.type_scale.small))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.warn.to_hsla())
                        .child(
                            "Worktree has uncommitted changes or unmerged new commits. Force cleanup will permanently delete this content.",
                        ),
                )
                .child(
                    div()
                        .text_size(px(theme.type_scale.micro))
                        .text_color(theme.fg_dim.to_hsla())
                        .child(clean_detail),
                ),
        )
        .child(
            h_stack(6.)
                .flex_none()
                .child(
                    Button::new(*theme, "review-clean-confirm-cancel", "Cancel")
                        .ghost()
                        .xs()
                        .disabled(busy)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.cancel_clean_confirmation(cx);
                        })),
                )
                .child(
                    Button::new(
                        *theme,
                        "review-clean-confirm-force",
                        if busy { "Cleaning…" } else { "Force clean worktree" },
                    )
                    .primary()
                    .xs()
                    .disabled(busy)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.confirm_force_clean_worktree(cx);
                    })),
                ),
        )
        .into_any_element()
}

/// Render an explicit error panel when the user invokes Merge while the review snapshot is unavailable.
pub(super) fn render_merge_unavailable_panel(
    theme: &GraphiteTheme,
    message: &str,
    loading: bool,
    cx: &mut Context<ReviewView>,
) -> AnyElement {
    h_stack(10.)
        .flex_none()
        .w_full()
        .justify_between()
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(theme.danger.with_alpha(0.45).to_hsla())
        .bg(theme.danger.with_alpha(0.10).to_hsla())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(theme.type_scale.small))
                .text_color(theme.danger.to_hsla())
                .child(message.to_string()),
        )
        .child(
            h_stack(6.)
                .flex_none()
                .child(
                    Button::new(*theme, "review-merge-unavail-retry", "Refresh")
                        .ghost()
                        .xs()
                        .disabled(loading)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.request_refresh(cx);
                        })),
                )
                .child(
                    Button::new(*theme, "review-merge-unavail-close", "Close")
                        .ghost()
                        .xs()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.close_merge_panel(cx);
                        })),
                ),
        )
        .into_any_element()
}

pub(super) fn render_merge_error_box(theme: &GraphiteTheme, err: &str) -> AnyElement {
    v_stack(4.)
        .px(px(10.))
        .py(px(8.))
        .rounded(px(theme.metrics.radius))
        .border_1()
        .border_color(theme.danger.with_alpha(0.45).to_hsla())
        .bg(theme.danger.with_alpha(0.10).to_hsla())
        .child(
            div()
                .text_size(px(theme.type_scale.small))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.danger.to_hsla())
                .child(err.to_string()),
        )
        .into_any_element()
}

fn render_merge_outcome_box(
    theme: &GraphiteTheme,
    snap: &ReviewSnapshot,
    panel: &MergePanelState,
    outcome: &MergeOutcome,
    worker_id: Option<&str>,
    sending_feedback: bool,
    cx: &mut Context<ReviewView>,
) -> AnyElement {
    match outcome {
        MergeOutcome::Merged {
            commit,
            commit_count,
            auto_committed,
            cleaned,
            message,
            warning,
            ..
        } => {
            let show_clean_btn = !*cleaned && !snap.cleaned && worker_id.is_some();
            let clean_btn_label = if panel.clean_busy {
                "Cleaning…"
            } else {
                "Clean up worktree"
            };
            let sha_short = short_commit_sha(commit).to_string();
            let mut detail = format!("New commit {sha_short} · {commit_count} commit(s)");
            if *auto_committed {
                detail.push_str(" · auto-committed dirty changes");
            }
            if *cleaned {
                detail.push_str(" · worktree cleaned");
            }

            h_stack(10.)
                .justify_between()
                .flex_wrap()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(theme.metrics.radius))
                .border_1()
                .border_color(theme.ok.with_alpha(0.45).to_hsla())
                .bg(theme.ok.with_alpha(0.10).to_hsla())
                .child(
                    v_stack(3.)
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(theme.type_scale.small))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.ok.to_hsla())
                                .child(message.clone()),
                        )
                        .child(
                            div()
                                .font_family(MONO_FONT_FAMILY)
                                .text_size(px(theme.type_scale.micro))
                                .text_color(theme.fg_dim.to_hsla())
                                .child(detail),
                        )
                        .when_some(warning.clone(), |el, warn| {
                            el.child(
                                div()
                                    .text_size(px(theme.type_scale.micro))
                                    .text_color(theme.warn.to_hsla())
                                    .child(warn),
                            )
                        }),
                )
                .when(show_clean_btn, |el| {
                    el.child(
                        Button::new(*theme, "review-merge-clean-wt", clean_btn_label)
                            .ghost()
                            .sm()
                            .disabled(panel.clean_busy)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.request_clean_worktree(cx);
                            })),
                    )
                })
                .into_any_element()
        }
        MergeOutcome::NothingToMerge { message } => div()
            .px(px(10.))
            .py(px(8.))
            .rounded(px(theme.metrics.radius))
            .border_1()
            .border_color(theme.rule_strong.to_hsla())
            .bg(theme.canvas.to_hsla())
            .text_size(px(theme.type_scale.small))
            .text_color(theme.fg_dim.to_hsla())
            .child(message.clone())
            .into_any_element(),
        MergeOutcome::DirtyMainRepo { files, total, message } => v_stack(4.)
            .px(px(10.))
            .py(px(8.))
            .rounded(px(theme.metrics.radius))
            .border_1()
            .border_color(theme.warn.with_alpha(0.45).to_hsla())
            .bg(theme.warn.with_alpha(0.10).to_hsla())
            .child(
                div()
                    .text_size(px(theme.type_scale.small))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.warn.to_hsla())
                    .child(message.clone()),
            )
            .when(!files.is_empty(), |el| {
                el.child(
                    div()
                        .font_family(MONO_FONT_FAMILY)
                        .text_size(px(theme.type_scale.micro))
                        .text_color(theme.fg_dim.to_hsla())
                        .child(format!("Dirty files: {}", format_file_list_with_more(files, *total))),
                )
            })
            .child(
                div()
                    .text_size(px(theme.type_scale.micro))
                    .text_color(theme.fg_faint.to_hsla())
                    .child("Suggestion: commit or stash uncommitted changes in the main repository, then retry."),
            )
            .into_any_element(),
        MergeOutcome::BranchMismatch {
            expected,
            actual,
            message,
        } => h_stack(10.)
            .justify_between()
            .flex_wrap()
            .px(px(10.))
            .py(px(8.))
            .rounded(px(theme.metrics.radius))
            .border_1()
            .border_color(theme.warn.with_alpha(0.45).to_hsla())
            .bg(theme.warn.with_alpha(0.10).to_hsla())
            .child(
                v_stack(3.)
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(theme.type_scale.small))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.warn.to_hsla())
                            .child(message.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(theme.type_scale.micro))
                            .text_color(theme.fg_faint.to_hsla())
                            .child(format!(
                                "Expected '{expected}', main repo is currently on '{actual}'."
                            )),
                    ),
            )
            .child(
                Button::new(
                    *theme,
                    "review-merge-allow-mismatch",
                    format!("Merge into '{actual}' anyway"),
                )
                .primary()
                .sm()
                .disabled(panel.busy || snap.merged || snap.cleaned)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.confirm_merge(true, cx);
                })),
            )
            .into_any_element(),
        MergeOutcome::RepoMergeInProgress { state, message } => v_stack(4.)
            .px(px(10.))
            .py(px(8.))
            .rounded(px(theme.metrics.radius))
            .border_1()
            .border_color(theme.danger.with_alpha(0.45).to_hsla())
            .bg(theme.danger.with_alpha(0.10).to_hsla())
            .child(
                div()
                    .text_size(px(theme.type_scale.small))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.danger.to_hsla())
                    .child(message.clone()),
            )
            .child(
                div()
                    .text_size(px(theme.type_scale.micro))
                    .text_color(theme.fg_faint.to_hsla())
                    .child(format!(
                        "Suggestion: finish or abort the ongoing {state} in the main repository before retrying."
                    )),
            )
            .into_any_element(),
        MergeOutcome::Conflicts { files, message } => {
            let conflicts_clone = files.clone();
            let target_branch = snap.base_branch.clone();
            let wid_for_btn = worker_id.map(str::to_string);
            h_stack(10.)
                .justify_between()
                .flex_wrap()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(theme.metrics.radius))
                .border_1()
                .border_color(theme.danger.with_alpha(0.45).to_hsla())
                .bg(theme.danger.with_alpha(0.10).to_hsla())
                .child(
                    v_stack(4.)
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(theme.type_scale.small))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.danger.to_hsla())
                                .child(message.clone()),
                        )
                        .when(!files.is_empty(), |el| {
                            el.child(
                                div()
                                    .font_family(MONO_FONT_FAMILY)
                                    .text_size(px(theme.type_scale.micro))
                                    .text_color(theme.fg_dim.to_hsla())
                                    .child(format!("Conflicting files: {}", files.join(", "))),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(theme.type_scale.micro))
                                .text_color(theme.fg_faint.to_hsla())
                                .child(
                                    "The merge was automatically aborted so the main repository stays clean. Ask the worker to rebase/merge base and resolve conflicts.",
                                ),
                        ),
                )
                .when_some(wid_for_btn, |el, wid| {
                    el.child(
                        Button::new(
                            *theme,
                            "review-merge-send-conflicts",
                            if sending_feedback {
                                "Sending…"
                            } else {
                                "Send conflicts to Worker"
                            },
                        )
                        .primary()
                        .sm()
                        .disabled(sending_feedback)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.request_send_conflicts(
                                wid.clone(),
                                conflicts_clone.clone(),
                                target_branch.clone(),
                                cx,
                            );
                        })),
                    )
                })
                .into_any_element()
        }
    }
}
