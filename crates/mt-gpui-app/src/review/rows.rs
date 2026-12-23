//! Pure GPUI row renderers for the virtual-scrolled diff list in [`super::ReviewView`].
//!
//! Every function here is a pure projection of immutable review state (zero I/O,
//! zero locks, zero side effects).

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, FontWeight, MouseButton, SharedString};
use gpui_component::tooltip::Tooltip;
use mt_core::review::{
    ChangeOrigin, DiffLineKind, FileChangeKind, ReviewCommit, ReviewLine, ReviewSnapshot,
};
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY};
use mt_gpui_ui::{h_stack, Button, Tone};

use super::comments::{line_anchor, render_comment_card, render_comment_editor};
use super::model::{
    file_change_badge, format_commit_banner, format_file_path, middle_ellipsis_path, FlatReviewRow,
};
use super::view::{ReviewView, DIFF_ROW_HEIGHT};

/// Project one flattened virtual-list row at `ix` into a GPUI element.
pub(super) fn render_review_row(
    view: &ReviewView,
    ix: usize,
    cx: &mut Context<ReviewView>,
) -> AnyElement {
    let Some(row) = view.state().rows.get(ix) else {
        return div().into_any_element();
    };
    let Some(snap) = view.state().snapshot.as_ref() else {
        return div().into_any_element();
    };
    let theme = view.theme();
    let wrap_lines = view.state().wrap_lines;
    let is_focused = view.state().focused_row == Some(ix);
    match *row {
        FlatReviewRow::CommitBanner {
            commit_count,
            has_uncommitted,
        } => render_commit_banner(&theme, snap, commit_count, has_uncommitted),
        FlatReviewRow::FileHeader { file_idx } => render_file_header(&theme, snap, file_idx),
        FlatReviewRow::BinaryNotice { file_idx } => render_binary_notice(&theme, snap, file_idx),
        FlatReviewRow::TruncatedNotice { file_idx } => {
            render_truncated_notice(view, &theme, snap, file_idx, cx)
        }
        FlatReviewRow::HunkHeader { file_idx, hunk_idx } => {
            render_hunk_header(&theme, snap, file_idx, hunk_idx, wrap_lines)
        }
        FlatReviewRow::DiffLine {
            file_idx,
            hunk_idx,
            line_idx,
        } => {
            let Some(file) = snap.files.get(file_idx) else {
                return div().into_any_element();
            };
            let Some(line) = file.hunks.get(hunk_idx).and_then(|h| h.lines.get(line_idx)) else {
                return div().into_any_element();
            };
            let anchor = line_anchor(line);
            let (in_editor, has_comment) = anchor
                .map(|(side, no)| view.state().line_highlight_flags(&file.path, side, no))
                .unwrap_or((false, false));
            render_diff_line(
                &theme,
                file_idx,
                hunk_idx,
                line_idx,
                line,
                anchor.is_some(),
                in_editor,
                has_comment,
                is_focused,
                wrap_lines,
                cx,
            )
        }
        FlatReviewRow::CommentCard { comment_idx } => {
            let Some(comment) = view.state().comments.get(comment_idx) else {
                return div().into_any_element();
            };
            render_comment_card(&theme, comment, cx)
        }
        FlatReviewRow::CommentEditor => {
            let Some(editor) = view.state().editor.as_ref() else {
                return div().into_any_element();
            };
            render_comment_editor(&theme, editor, view.comment_input(), cx)
        }
    }
}

fn render_commit_banner(
    theme: &GraphiteTheme,
    snap: &ReviewSnapshot,
    commit_count: usize,
    has_uncommitted: bool,
) -> AnyElement {
    let branch_meta = snap
        .branch
        .as_deref()
        .map(|b| format!("{b} · base {}", short_ref(&snap.base_ref)))
        .unwrap_or_else(|| format!("base {}", short_ref(&snap.base_ref)));
    h_stack(10.)
        .w_full()
        .min_h(px(28.))
        .px(px(12.))
        .py(px(4.))
        .justify_between()
        .border_b_1()
        .border_color(theme.rule.to_hsla())
        .bg(theme.surface.to_hsla())
        .text_size(px(theme.type_scale.small))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(theme.fg_dim.to_hsla())
                .truncate()
                .child(format_commit_banner(commit_count, has_uncommitted)),
        )
        .child(
            div()
                .flex_none()
                .font_family(MONO_FONT_FAMILY)
                .text_size(px(theme.type_scale.micro))
                .text_color(theme.fg_faint.to_hsla())
                .child(branch_meta),
        )
        .into_any_element()
}

fn render_file_header(theme: &GraphiteTheme, snap: &ReviewSnapshot, file_idx: usize) -> AnyElement {
    let Some(file) = snap.files.get(file_idx) else {
        return div().into_any_element();
    };
    h_stack(8.)
        .w_full()
        .min_h(px(30.))
        .px(px(12.))
        .py(px(5.))
        .border_b_1()
        .border_color(theme.rule.to_hsla())
        .bg(theme.row_hover.to_hsla())
        .child(
            div()
                .flex_none()
                .font_family(MONO_FONT_FAMILY)
                .text_size(px(theme.type_scale.micro))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(change_kind_color(theme, &file.kind))
                .child(file_change_badge(&file.kind)),
        )
        .child(
            {
                let full_path = format_file_path(file);
                let display_path = middle_ellipsis_path(&full_path, 64);
                let tooltip_path = SharedString::from(full_path);
                div()
                    .id(SharedString::from(format!("review-file-hdr-{file_idx}")))
                    .flex_1()
                    .min_w_0()
                    .font_family(MONO_FONT_FAMILY)
                    .text_size(px(theme.type_scale.small))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.fg.to_hsla())
                    .truncate()
                    .tooltip(move |window, cx| Tooltip::new(tooltip_path.clone()).build(window, cx))
                    .child(display_path)
            },
        )
        .child(
            div()
                .flex_none()
                .text_size(px(theme.type_scale.micro))
                .text_color(theme.fg_faint.to_hsla())
                .child("Click or Enter to comment · j/k move · n/p next/prev"),
        )
        .child(
            h_stack(6.)
                .flex_none()
                .font_family(MONO_FONT_FAMILY)
                .text_size(px(theme.type_scale.micro))
                .child(div().text_color(theme.ok.to_hsla()).child(format!("+{}", file.additions)))
                .child(
                    div()
                        .text_color(theme.danger.to_hsla())
                        .child(format!("-{}", file.deletions)),
                ),
        )
        .into_any_element()
}

fn render_binary_notice(
    theme: &GraphiteTheme,
    snap: &ReviewSnapshot,
    file_idx: usize,
) -> AnyElement {
    let name = snap
        .files
        .get(file_idx)
        .map(|f| f.path.as_str())
        .unwrap_or("File");
    div()
        .w_full()
        .px(px(14.))
        .py(px(12.))
        .text_size(px(theme.type_scale.small))
        .text_color(theme.fg_faint.to_hsla())
        .child(format!("Binary file ({name}) — text diff is unavailable."))
        .into_any_element()
}

fn render_truncated_notice(
    view: &ReviewView,
    theme: &GraphiteTheme,
    snap: &ReviewSnapshot,
    file_idx: usize,
    cx: &mut Context<ReviewView>,
) -> AnyElement {
    let Some(file) = snap.files.get(file_idx) else {
        return div().into_any_element();
    };
    let loading_this = view.state().is_loading_file(&file.path);
    let load_path = file.path.clone();
    h_stack(10.)
        .w_full()
        .justify_between()
        .px(px(12.))
        .py(px(8.))
        .border_t_1()
        .border_b_1()
        .border_color(theme.warn.with_alpha(0.35).to_hsla())
        .bg(theme.warn.with_alpha(0.10).to_hsla())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(theme.type_scale.small))
                .text_color(theme.fg.to_hsla())
                .child("Diff output was truncated for this file."),
        )
        .child(
            Button::new(
                *theme,
                SharedString::from(format!("review-load-full-{file_idx}")),
                if loading_this {
                    "Loading…"
                } else {
                    "Load full diff for this file"
                },
            )
            .ghost()
            .sm()
            .disabled(loading_this)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.request_single_file(load_path.clone(), cx);
            })),
        )
        .into_any_element()
}

fn render_hunk_header(
    theme: &GraphiteTheme,
    snap: &ReviewSnapshot,
    file_idx: usize,
    hunk_idx: usize,
    wrap_lines: bool,
) -> AnyElement {
    let Some(hunk) = snap
        .files
        .get(file_idx)
        .and_then(|f| f.hunks.get(hunk_idx))
    else {
        return div().into_any_element();
    };
    let el = div()
        .id(SharedString::from(format!(
            "review-hunk-hdr-{file_idx}-{hunk_idx}"
        )))
        .w_full()
        .min_h(px(24.))
        .px(px(12.))
        .py(px(3.))
        .bg(theme.accent_wash_weak.to_hsla())
        .border_t_1()
        .border_b_1()
        .border_color(theme.rule.to_hsla())
        .font_family(MONO_FONT_FAMILY)
        .text_size(px(theme.type_scale.micro))
        .text_color(theme.accent.to_hsla());
    let el = if wrap_lines {
        el.whitespace_normal()
    } else {
        let tip = SharedString::from(hunk.header.clone());
        el.whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
    };
    el.child(hunk.header.clone()).into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_diff_line(
    theme: &GraphiteTheme,
    file_idx: usize,
    hunk_idx: usize,
    line_idx: usize,
    line: &ReviewLine,
    commentable: bool,
    in_editor: bool,
    has_comment: bool,
    is_focused: bool,
    wrap_lines: bool,
    cx: &mut Context<ReviewView>,
) -> AnyElement {
    let (row_bg, sign, sign_color, text_color) = match line.kind {
        DiffLineKind::Add => (
            Some(theme.ok.with_alpha(0.12).to_hsla()),
            "+",
            theme.ok.to_hsla(),
            theme.fg.to_hsla(),
        ),
        DiffLineKind::Del => (
            Some(theme.danger.with_alpha(0.12).to_hsla()),
            "-",
            theme.danger.to_hsla(),
            theme.fg.to_hsla(),
        ),
        DiffLineKind::Context => (None, " ", theme.fg_faint.to_hsla(), theme.fg_dim.to_hsla()),
        DiffLineKind::NoNewline => (
            None,
            "\\",
            theme.fg_faint.to_hsla(),
            theme.fg_faint.to_hsla(),
        ),
    };
    let old_no = line.old_line.map(|n| n.to_string()).unwrap_or_default();
    let new_no = line.new_line.map(|n| n.to_string()).unwrap_or_default();
    let hover_bg = theme.row_hover.to_hsla();

    let mut el = h_stack(0.)
        .id(SharedString::from(format!(
            "review-diff-line-{file_idx}-{hunk_idx}-{line_idx}"
        )))
        .w_full()
        .min_h(px(DIFF_ROW_HEIGHT))
        .font_family(MONO_FONT_FAMILY)
        .text_size(px(theme.type_scale.small));

    if in_editor {
        el = el
            .bg(theme.accent_wash.to_hsla())
            .border_l_2()
            .border_color(theme.accent.to_hsla());
    } else if is_focused {
        el = el
            .bg(theme.row_hover.to_hsla())
            .border_l_2()
            .border_color(theme.accent.with_alpha(0.85).to_hsla());
    } else if let Some(bg) = row_bg {
        el = el.bg(bg);
        if has_comment {
            el = el
                .border_l_2()
                .border_color(theme.accent.with_alpha(0.65).to_hsla());
        }
    } else if has_comment {
        el = el
            .border_l_2()
            .border_color(theme.accent.with_alpha(0.65).to_hsla());
    }

    if !wrap_lines && !line.text.is_empty() {
        let full_text = SharedString::from(line.text.clone());
        el = el.tooltip(move |window, cx| Tooltip::new(full_text.clone()).build(window, cx));
    }
    if commentable {
        el = el
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.click_diff_line(
                    file_idx,
                    hunk_idx,
                    line_idx,
                    event.modifiers().shift,
                    window,
                    cx,
                );
            }));
    }

    el.child(line_number_cell(theme, old_no))
        .child(line_number_cell(theme, new_no))
        .child(
            div()
                .w(px(18.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .text_color(sign_color)
                .child(sign),
        )
        .child(
            {
                let text_cell = div()
                    .flex_1()
                    .min_w_0()
                    .pr(px(12.))
                    .text_color(text_color);
                let text_cell = if wrap_lines {
                    text_cell.whitespace_normal()
                } else {
                    text_cell
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                };
                text_cell.child(line.text.clone())
            },
        )
        .into_any_element()
}

fn line_number_cell(theme: &GraphiteTheme, text: String) -> AnyElement {
    div()
        .w(px(46.))
        .flex_none()
        .px(px(6.))
        .border_r_1()
        .border_color(theme.rule.to_hsla())
        .text_align(gpui::TextAlign::Right)
        .text_size(px(theme.type_scale.micro))
        .text_color(theme.fg_faint.to_hsla())
        .child(text)
        .into_any_element()
}

pub(super) fn render_commit_row(theme: &GraphiteTheme, commit: &ReviewCommit) -> AnyElement {
    h_stack(6.)
        .w_full()
        .min_w_0()
        .px(px(4.))
        .py(px(2.))
        .child(
            div()
                .flex_none()
                .font_family(MONO_FONT_FAMILY)
                .text_size(px(theme.type_scale.micro))
                .text_color(theme.accent.to_hsla())
                .child(commit.short_sha.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(theme.type_scale.micro))
                .text_color(theme.fg_dim.to_hsla())
                .truncate()
                .child(commit.subject.clone()),
        )
        .into_any_element()
}

pub(super) fn change_kind_color(theme: &GraphiteTheme, kind: &FileChangeKind) -> gpui::Hsla {
    match kind {
        FileChangeKind::Added => theme.ok.to_hsla(),
        FileChangeKind::Deleted => theme.danger.to_hsla(),
        FileChangeKind::Untracked => theme.warn.to_hsla(),
        FileChangeKind::Modified | FileChangeKind::Renamed { .. } | FileChangeKind::TypeChanged => {
            theme.accent.to_hsla()
        }
    }
}

pub(super) fn origin_tone(origin: ChangeOrigin) -> Tone {
    match origin {
        ChangeOrigin::Committed => Tone::Ok,
        ChangeOrigin::Uncommitted => Tone::Warn,
        ChangeOrigin::Both => Tone::Accent,
    }
}

fn short_ref(reference: &str) -> &str {
    if reference.len() > 8 && reference.bytes().all(|b| b.is_ascii_hexdigit()) {
        reference.get(..8).unwrap_or(reference)
    } else {
        reference
    }
}
