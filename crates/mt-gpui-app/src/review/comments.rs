//! Inline review comment models, formatting helpers, and pure GPUI row renderers.
//!
//! All state transitions stay pure Rust (no GPUI types or I/O) so they can be
//! verified headlessly in unit tests. Render functions project immutable state
//! into Graphite-styled GPUI elements.

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, ClickEvent, Context, Entity, FontWeight, KeyDownEvent, SharedString,
};
use mt_core::review::{DiffLineKind, LineSide, ReviewComment, ReviewFile, ReviewLine};
use mt_gpui_theme::gpui_compat::{themed_textarea, TextareaState};
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY};
use mt_gpui_ui::{h_stack, v_stack, Button, PillBadge, Tone};

use super::view::ReviewView;

/// Exact diff coordinate that anchors an inline review comment or draft editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentAnchor {
    pub path: String,
    pub side: LineSide,
    pub start_line: u32,
    pub end_line: u32,
}

impl CommentAnchor {
    pub fn single(path: impl Into<String>, side: LineSide, line: u32) -> Self {
        Self {
            path: path.into(),
            side,
            start_line: line,
            end_line: line,
        }
    }

    pub fn normalized_range(&self) -> (u32, u32) {
        if self.start_line <= self.end_line {
            (self.start_line, self.end_line)
        } else {
            (self.end_line, self.start_line)
        }
    }

    pub fn contains_line(&self, path: &str, side: LineSide, line: u32) -> bool {
        let (start, end) = self.normalized_range();
        self.path == path && self.side == side && line >= start && line <= end
    }
}

/// Active inline comment editor attached to a diff line or contiguous line range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentDraftEditor {
    pub anchor: CommentAnchor,
    /// When `Some(id)`, saving updates the existing comment instead of creating a new one.
    pub editing_id: Option<String>,
    pub excerpt: String,
    pub body: String,
    pub error: Option<String>,
}

/// Tone of the top-level feedback delivery banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackBannerKind {
    Success,
    Error,
}

/// Result banner shown after attempting to send review feedback to a worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackBanner {
    pub kind: FeedbackBannerKind,
    pub message: String,
    /// When set, the banner exposes a one-click `Switch to Chat` action.
    pub worker_id_for_chat: Option<String>,
}

impl FeedbackBanner {
    pub fn success(message: impl Into<String>, worker_id_for_chat: Option<String>) -> Self {
        Self {
            kind: FeedbackBannerKind::Success,
            message: message.into(),
            worker_id_for_chat,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            kind: FeedbackBannerKind::Error,
            message: message.into(),
            worker_id_for_chat: None,
        }
    }
}

/// Resolve the comment anchor `(side, line_number)` for a parsed diff line.
///
/// Deletion lines anchor on [`LineSide::Old`]; additions and context lines anchor
/// on [`LineSide::New`] (falling back to `Old` only if `new_line` is absent).
/// `NoNewline` markers carry no line numbers and return `None`.
pub fn line_anchor(line: &ReviewLine) -> Option<(LineSide, u32)> {
    match line.kind {
        DiffLineKind::NoNewline => None,
        DiffLineKind::Del => line.old_line.map(|n| (LineSide::Old, n)),
        DiffLineKind::Add | DiffLineKind::Context => line
            .new_line
            .map(|n| (LineSide::New, n))
            .or_else(|| line.old_line.map(|n| (LineSide::Old, n))),
    }
}

/// Collect code excerpt lines from `file` covering `[start_line..=end_line]` on `side`.
pub fn extract_excerpt(file: &ReviewFile, side: LineSide, start_line: u32, end_line: u32) -> String {
    let (lo, hi) = if start_line <= end_line {
        (start_line, end_line)
    } else {
        (end_line, start_line)
    };
    let mut out = Vec::new();
    for hunk in &file.hunks {
        for line in &hunk.lines {
            let line_no = match side {
                LineSide::Old => line.old_line,
                LineSide::New => line.new_line,
            };
            if let Some(n) = line_no {
                if n >= lo && n <= hi {
                    out.push(line.text.as_str());
                }
            }
        }
    }
    out.join("\n")
}

/// Format a human-readable line coordinate badge such as `L42`, `L10-L14`, or `L8 (old)`.
pub fn format_line_span(side: LineSide, start_line: u32, end_line: u32) -> String {
    let (lo, hi) = if start_line <= end_line {
        (start_line, end_line)
    } else {
        (end_line, start_line)
    };
    let range = if lo == hi {
        format!("L{lo}")
    } else {
        format!("L{lo}-L{hi}")
    };
    match side {
        LineSide::Old => format!("{range} (old)"),
        LineSide::New => range,
    }
}

/// Render an existing inline review comment card inside the diff virtual list.
pub(super) fn render_comment_card(
    theme: &GraphiteTheme,
    comment: &ReviewComment,
    cx: &mut Context<ReviewView>,
) -> AnyElement {
    let edit_id = comment.id.clone();
    let delete_id = comment.id.clone();
    let span = format_line_span(comment.side, comment.start_line, comment.end_line);

    let header = h_stack(8.)
        .justify_between()
        .child(
            h_stack(6.)
                .flex_1()
                .min_w_0()
                .child(PillBadge::new(*theme, span, Tone::Accent))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(MONO_FONT_FAMILY)
                        .text_size(px(theme.type_scale.micro))
                        .text_color(theme.fg_faint.to_hsla())
                        .truncate()
                        .child(comment.path.clone()),
                ),
        )
        .child(
            h_stack(4.)
                .flex_none()
                .child(
                    Button::new(
                        *theme,
                        SharedString::from(format!("review-comment-edit-{}", comment.id)),
                        "Edit",
                    )
                    .ghost()
                    .xs()
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.edit_comment(&edit_id, window, cx);
                    })),
                )
                .child(
                    Button::new(
                        *theme,
                        SharedString::from(format!("review-comment-del-{}", comment.id)),
                        "Delete",
                    )
                    .ghost()
                    .xs()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.delete_comment(&delete_id, cx);
                    })),
                ),
        );

    div()
        .w_full()
        .px(px(12.))
        .py(px(6.))
        .bg(theme.canvas.to_hsla())
        .child(
            v_stack(6.)
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(theme.metrics.radius))
                .border_1()
                .border_color(theme.accent.with_alpha(0.35).to_hsla())
                .bg(theme.surface.to_hsla())
                .child(header)
                .child(
                    div()
                        .w_full()
                        .text_size(px(theme.type_scale.small))
                        .text_color(theme.fg.to_hsla())
                        .child(comment.body.clone()),
                ),
        )
        .into_any_element()
}

/// Render the active inline comment composer card inside the diff virtual list.
pub(super) fn render_comment_editor(
    theme: &GraphiteTheme,
    editor: &CommentDraftEditor,
    comment_input: &Entity<TextareaState>,
    cx: &mut Context<ReviewView>,
) -> AnyElement {
    let (start, end) = editor.anchor.normalized_range();
    let span = format_line_span(editor.anchor.side, start, end);
    let is_editing = editor.editing_id.is_some();
    let save_label = if is_editing {
        "Update Comment"
    } else {
        "Save Comment"
    };
    let heading = if is_editing {
        "Edit inline comment"
    } else {
        "Add inline comment"
    };

    let header = h_stack(8.)
        .justify_between()
        .child(
            h_stack(6.)
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(theme.type_scale.small))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.fg.to_hsla())
                        .child(heading),
                )
                .child(PillBadge::new(*theme, span, Tone::Accent))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(MONO_FONT_FAMILY)
                        .text_size(px(theme.type_scale.micro))
                        .text_color(theme.fg_faint.to_hsla())
                        .truncate()
                        .child(editor.anchor.path.clone()),
                ),
        )
        .child(
            div()
                .flex_none()
                .text_size(px(theme.type_scale.micro))
                .text_color(theme.fg_faint.to_hsla())
                .child("Ctrl+Enter to save · Shift+click for range · Esc to cancel"),
        );

    let actions = h_stack(6.)
        .justify_end()
        .child(
            Button::new(*theme, "review-comment-cancel", "Cancel")
                .ghost()
                .sm()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.cancel_comment_editor(cx);
                })),
        )
        .child(
            Button::new(*theme, "review-comment-save", save_label)
                .primary()
                .sm()
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.save_comment_editor(window, cx);
                })),
        );

    div()
        .w_full()
        .px(px(12.))
        .py(px(6.))
        .bg(theme.canvas.to_hsla())
        .child(
            v_stack(8.)
                .w_full()
                .p(px(10.))
                .rounded(px(theme.metrics.radius))
                .border_1()
                .border_color(theme.accent.with_alpha(0.55).to_hsla())
                .bg(theme.surface.to_hsla())
                .child(header)
                .child(
                    div()
                        .w_full()
                        .capture_key_down(cx.listener(
                            |this, event: &KeyDownEvent, window, cx| {
                                let key = event.keystroke.key.to_ascii_lowercase();
                                let mod_pressed = event.keystroke.modifiers.control
                                    || event.keystroke.modifiers.platform;
                                if mod_pressed && (key == "enter" || key == "return") {
                                    cx.stop_propagation();
                                    this.save_comment_editor(window, cx);
                                }
                            },
                        ))
                        .child(themed_textarea(theme, comment_input, 72.0)),
                )
                .when_some(editor.error.clone(), |el, err| {
                    el.child(
                        div()
                            .text_size(px(theme.type_scale.micro))
                            .text_color(theme.danger.to_hsla())
                            .child(err),
                    )
                })
                .child(actions),
        )
        .into_any_element()
}

/// Render the feedback delivery result banner (success with Switch to Chat, or error).
pub(super) fn render_feedback_banner(
    theme: &GraphiteTheme,
    banner: &FeedbackBanner,
    cx: &mut Context<ReviewView>,
) -> AnyElement {
    let (border, bg, fg) = match banner.kind {
        FeedbackBannerKind::Success => (
            theme.ok.with_alpha(0.45).to_hsla(),
            theme.ok.with_alpha(0.10).to_hsla(),
            theme.ok.to_hsla(),
        ),
        FeedbackBannerKind::Error => (
            theme.danger.with_alpha(0.45).to_hsla(),
            theme.danger.with_alpha(0.10).to_hsla(),
            theme.danger.to_hsla(),
        ),
    };
    let chat_worker = banner.worker_id_for_chat.clone();

    h_stack(10.)
        .flex_none()
        .justify_between()
        .px(px(12.))
        .py(px(7.))
        .border_b_1()
        .border_color(border)
        .bg(bg)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(theme.type_scale.small))
                .text_color(fg)
                .child(banner.message.clone()),
        )
        .child(
            h_stack(6.)
                .flex_none()
                .when_some(chat_worker, |el, worker_id| {
                    el.child(
                        Button::new(*theme, "review-feedback-open-chat", "Switch to Chat")
                            .primary()
                            .xs()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.request_open_worker_chat(worker_id.clone(), cx);
                            })),
                    )
                })
                .child(
                    Button::new(*theme, "review-feedback-dismiss", "Dismiss")
                        .ghost()
                        .xs()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.dismiss_feedback_banner(cx);
                        })),
                ),
        )
        .into_any_element()
}

/// Render a lightweight inline confirmation bar before sending feedback to a finished worker.
pub(super) fn render_resume_confirm_banner(
    theme: &GraphiteTheme,
    comment_count: usize,
    sending: bool,
    cx: &mut Context<ReviewView>,
) -> AnyElement {
    let confirm_label = if comment_count == 1 {
        "Send & Resume (1)"
    } else {
        "Send & Resume"
    };
    h_stack(10.)
        .flex_none()
        .justify_between()
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(theme.warn.with_alpha(0.45).to_hsla())
        .bg(theme.warn.with_alpha(0.10).to_hsla())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(theme.type_scale.small))
                .text_color(theme.warn.to_hsla())
                .child("This worker has finished. Sending feedback will resume it."),
        )
        .child(
            h_stack(6.)
                .flex_none()
                .child(
                    Button::new(*theme, "review-resume-confirm-cancel", "Cancel")
                        .ghost()
                        .xs()
                        .disabled(sending)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.cancel_resume_confirmation(cx);
                        })),
                )
                .child(
                    Button::new(*theme, "review-resume-confirm-send", confirm_label)
                        .primary()
                        .xs()
                        .disabled(sending)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.confirm_send_feedback_resume(cx);
                        })),
                ),
        )
        .into_any_element()
}
