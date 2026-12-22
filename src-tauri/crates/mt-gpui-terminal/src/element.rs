//! Custom GPUI `Element` that paints the terminal grid.
//!
//! Paint order: default canvas, merged background quads (selection wins),
//! block cursor, shaped text runs per row (wide spacers skipped, combining
//! marks kept, hidden cells blanked), underline/beam cursors, scrollbar +
//! jump-to-bottom button, IME preedit at the cursor cell, and finally the link
//! hover panel.

use gpui::{
    fill, font, outline, point, px, relative, size, App, BorderStyle, Bounds, Element, ElementId,
    ElementInputHandler, Entity, FontStyle, FontWeight, GlobalElementId, Hsla, InspectorElementId,
    LayoutId, Pixels, SharedString, StrikethroughStyle, Style, TextAlign, TextRun,
    UnderlineStyle, Window,
};
use mt_gpui_theme::Color;

use crate::ime::CompositionState;
use crate::link_panel::{self, LinkPanelContent};
use crate::scrollbar::{ScrollbarGeometry, JUMP_BUTTON, SCROLLBAR_WIDTH};
use crate::terminal::{CursorShape, GridSnapshot};
use crate::view::{PaintMetrics, PanelPaint, TerminalView};

pub struct TerminalElement {
    view: Entity<TerminalView>,
}

impl TerminalElement {
    pub fn new(view: Entity<TerminalView>) -> Self {
        Self { view }
    }
}

pub struct PrepaintState {
    snapshot: GridSnapshot,
    metrics: PaintMetrics,
    hovered_link: Option<mt_workspace_model::logical_lines::BufferRange>,
    panel: Option<PanelPaint>,
    scrollbar: Option<ScrollbarGeometry>,
    composition: CompositionState,
    blink_on: bool,
    install_focus_hooks: bool,
    ime_anchor: (usize, usize),
}

#[derive(Clone, Copy, PartialEq)]
struct RunStyle {
    fg: Color,
    bold: bool,
    italic: bool,
    underline: bool,
    strikethrough: bool,
}

fn make_run(style: RunStyle, len: usize, family: &SharedString) -> TextRun {
    let mut font = font(family.clone());
    if style.bold {
        font.weight = FontWeight::BOLD;
    }
    if style.italic {
        font.style = FontStyle::Italic;
    }
    let color = style.fg.to_hsla();
    TextRun {
        len,
        font,
        color,
        background_color: None,
        underline: style.underline.then_some(UnderlineStyle {
            thickness: px(1.0),
            color: Some(color),
            wavy: false,
        }),
        strikethrough: style.strikethrough.then_some(StrikethroughStyle {
            thickness: px(1.0),
            color: Some(color),
        }),
    }
}

fn cell_rect(bounds: Bounds<Pixels>, metrics: &PaintMetrics, row: usize, col: usize) -> Bounds<Pixels> {
    let origin = point(
        bounds.left() + metrics.cell_width * col,
        bounds.top() + metrics.line_height * row,
    );
    Bounds::new(
        origin,
        size(metrics.cell_width.max(px(1.0)), metrics.line_height),
    )
}

fn truncate_to_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[allow(clippy::too_many_arguments)]
fn paint_text_line(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    origin: gpui::Point<Pixels>,
    font_size: Pixels,
    line_height: Pixels,
    family: &SharedString,
    color: Hsla,
    underline: bool,
) {
    if text.is_empty() {
        return;
    }
    let run = TextRun {
        len: text.len(),
        font: font(family.clone()),
        color,
        background_color: None,
        underline: underline.then_some(UnderlineStyle {
            thickness: px(1.0),
            color: Some(color),
            wavy: false,
        }),
        strikethrough: None,
    };
    let line = window.text_system().shape_line(
        SharedString::from(text.to_owned()),
        font_size,
        &[run],
        None,
    );
    let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let view = self.view.clone();
        let state = view.update(cx, |view, cx| {
            view.prepare_frame(bounds, window, cx);
            PrepaintState {
                snapshot: view.snapshot(),
                metrics: view.paint_metrics(),
                hovered_link: view.hovered_link_range(),
                panel: view.paint_panel(),
                scrollbar: view.scrollbar_geometry(),
                composition: view.composition().clone(),
                blink_on: view.cursor_blink_visible(),
                install_focus_hooks: view.install_focus_hooks(),
                ime_anchor: view.ime_anchor_cell(),
            }
        });
        state
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.view.read(cx).focus_handle_ref().clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );
        if prepaint.install_focus_hooks {
            let weak_in = self.view.downgrade();
            window
                .on_focus_in(&focus_handle, cx, move |_window, cx| {
                    let _ = weak_in.update(cx, |view, cx| view.handle_focus_change(true, cx));
                })
                .detach();
            let weak_out = self.view.downgrade();
            window
                .on_focus_out(&focus_handle, cx, move |_event, _window, cx| {
                    let _ = weak_out.update(cx, |view, cx| view.handle_focus_change(false, cx));
                })
                .detach();
        }

        let snapshot = &prepaint.snapshot;
        let metrics = &prepaint.metrics;
        let colors = metrics.colors;
        let theme = colors.theme;
        let cell_w = metrics.cell_width;
        let line_h = metrics.line_height;
        let default_bg = colors.background();
        let default_bg_hsla = default_bg.to_hsla();

        // Canvas background first, so empty cells need no quad of their own.
        window.paint_quad(fill(bounds, default_bg_hsla));

        // Pass 1: merged background quads per row (selection wins).
        for row in 0..snapshot.rows {
            let y = bounds.top() + line_h * row;
            let mut col = 0;
            while col < snapshot.cols {
                let cell = &snapshot.cells[row * snapshot.cols + col];
                let bg = if cell.selected {
                    colors.selection_background()
                } else {
                    cell.bg
                };
                if bg == default_bg {
                    col += 1;
                    continue;
                }
                let start = col;
                col += 1;
                while col < snapshot.cols {
                    let next = &snapshot.cells[row * snapshot.cols + col];
                    let next_bg = if next.selected {
                        colors.selection_background()
                    } else {
                        next.bg
                    };
                    if next_bg != bg {
                        break;
                    }
                    col += 1;
                }
                let x = bounds.left() + cell_w * start;
                let width = cell_w * (col - start);
                window.paint_quad(fill(
                    Bounds::new(point(x, y), size(width, line_h)),
                    bg.to_hsla(),
                ));
            }
        }

        let cursor = snapshot
            .cursor
            .filter(|c| c.is_visible() && (!c.blinking || prepaint.blink_on));

        // Block cursor sits behind the glyph; the glyph uses cursor_accent.
        if let Some(cursor) = cursor {
            if cursor.shape == CursorShape::Block {
                window.paint_quad(fill(
                    cell_rect(bounds, metrics, cursor.row, cursor.col),
                    colors.cursor().to_hsla(),
                ));
            }
        }

        // Pass 2: text. One shape_line per visible row, runs grouped by style.
        for row in 0..snapshot.rows {
            let mut last_col: Option<usize> = None;
            for col in 0..snapshot.cols {
                let cell = &snapshot.cells[row * snapshot.cols + col];
                if cell.spacer {
                    continue;
                }
                if cell.ch != ' ' && cell.ch != '\0' || cell.combining_len > 0 {
                    last_col = Some(col);
                }
            }
            let Some(last_col) = last_col else {
                continue;
            };

            let mut text = String::new();
            let mut runs: Vec<TextRun> = Vec::new();
            let mut current: Option<RunStyle> = None;
            let mut current_len = 0usize;

            for col in 0..=last_col {
                let cell = &snapshot.cells[row * snapshot.cols + col];
                if cell.spacer {
                    continue;
                }
                let ch = if cell.hidden {
                    ' '
                } else {
                    match cell.ch {
                        '\0' | '\n' | '\r' => ' ',
                        other => other,
                    }
                };
                let block_cursor_here = matches!(
                    cursor,
                    Some(c) if c.shape == CursorShape::Block && c.row == row && c.col == col
                );
                let link_here = prepaint.hovered_link.as_ref().is_some_and(|range| {
                    crate::links::range_contains_viewport_cell(snapshot, range, row, col)
                });
                let style = RunStyle {
                    fg: if block_cursor_here {
                        colors.cursor_accent()
                    } else {
                        cell.fg
                    },
                    bold: cell.bold,
                    italic: cell.italic,
                    underline: cell.underline || link_here,
                    strikethrough: cell.strikethrough,
                };
                if current != Some(style) {
                    if let Some(prev) = current {
                        if current_len > 0 {
                            runs.push(make_run(prev, current_len, &metrics.font_family));
                        }
                    }
                    current = Some(style);
                    current_len = 0;
                }
                text.push(ch);
                current_len += ch.len_utf8();
                if !cell.hidden && cell.combining_len > 0 {
                    for &mark in &cell.combining[..cell.combining_len as usize] {
                        if mark != '\0' {
                            text.push(mark);
                            current_len += mark.len_utf8();
                        }
                    }
                }
            }
            if let Some(prev) = current {
                if current_len > 0 {
                    runs.push(make_run(prev, current_len, &metrics.font_family));
                }
            }
            if runs.is_empty() || text.is_empty() {
                continue;
            }

            let line = window.text_system().shape_line(
                SharedString::from(text),
                metrics.font_size,
                &runs,
                None,
            );
            let origin = point(bounds.left(), bounds.top() + line_h * row);
            let _ = line.paint(origin, line_h, TextAlign::Left, None, window, cx);
        }

        // Pass 3: non-block cursors sit above the text.
        if let Some(cursor) = cursor {
            let rect = cell_rect(bounds, metrics, cursor.row, cursor.col);
            let cursor_color = colors.cursor().to_hsla();
            match cursor.shape {
                CursorShape::Block | CursorShape::Hidden => {}
                CursorShape::Underline => {
                    let h = px(2.0);
                    let y = rect.bottom() - h;
                    window.paint_quad(fill(
                        Bounds::new(point(rect.left(), y), size(rect.size.width, h)),
                        cursor_color,
                    ));
                }
                CursorShape::Beam => {
                    let w = px(2.0);
                    window.paint_quad(fill(
                        Bounds::new(rect.origin, size(w, rect.size.height)),
                        cursor_color,
                    ));
                }
                CursorShape::HollowBlock => {
                    window.paint_quad(outline(rect, cursor_color, BorderStyle::Solid));
                }
            }
        }

        // Pass 4: scrollbar + jump-to-bottom button.
        if let Some(geo) = &prepaint.scrollbar {
            let thumb = Bounds::new(
                point(
                    bounds.left() + px(geo.track_x as f32),
                    bounds.top() + px(geo.thumb_top as f32),
                ),
                size(px(SCROLLBAR_WIDTH as f32), px(geo.thumb_height as f32)),
            );
            window.paint_quad(fill(thumb, theme.thumb.to_hsla()));
            if let Some(button) = geo.jump_button {
                let rect = Bounds::new(
                    point(
                        bounds.left() + px(button.x as f32),
                        bounds.top() + px(button.y as f32),
                    ),
                    size(px(button.size as f32), px(button.size as f32)),
                );
                window.paint_quad(fill(rect, theme.row_solid.to_hsla()));
                window.paint_quad(outline(rect, theme.rule_strong.to_hsla(), BorderStyle::Solid));
                let label_w = px(8.0);
                paint_text_line(
                    window,
                    cx,
                    "↓",
                    point(
                        rect.left() + (px(JUMP_BUTTON as f32) - label_w) / 2.0,
                        rect.top() + px(1.0),
                    ),
                    metrics.font_size * 0.8,
                    px(JUMP_BUTTON as f32),
                    &metrics.font_family,
                    theme.fg.to_hsla(),
                    false,
                );
            }
        }

        // Pass 5: IME preedit at the anchor cell (underlined, clipped to grid).
        if prepaint.composition.is_active() {
            let (row, col) = prepaint.ime_anchor;
            let max_cols = snapshot.cols.saturating_sub(col).max(1);
            let span = prepaint.composition.cell_span(max_cols).max(1);
            let x = bounds.left() + cell_w * col;
            let y = bounds.top() + line_h * row;
            let width = cell_w * span;
            window.paint_quad(fill(
                Bounds::new(point(x, y), size(width, line_h)),
                colors.selection_background().to_hsla(),
            ));
            paint_text_line(
                window,
                cx,
                &prepaint.composition.text,
                point(x, y),
                metrics.font_size,
                line_h,
                &metrics.font_family,
                colors.foreground().to_hsla(),
                true,
            );
        }

        // Pass 6: link hover panel (topmost, clamped inside the terminal).
        if let Some(panel) = &prepaint.panel {
            paint_link_panel(window, cx, bounds, metrics, panel);
        }
    }
}

fn paint_link_panel(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    metrics: &PaintMetrics,
    panel: &PanelPaint,
) {
    let theme = metrics.colors.theme;
    let rect = Bounds::new(
        point(
            bounds.left() + px(panel.rect.x as f32),
            bounds.top() + px(panel.rect.y as f32),
        ),
        size(px(panel.rect.width as f32), px(panel.rect.height as f32)),
    );
    window.paint_quad(fill(rect, theme.surface.to_hsla()));
    window.paint_quad(outline(
        rect,
        theme.rule_strong.to_hsla(),
        BorderStyle::Solid,
    ));
    let pad = px(8.0);
    let max_chars = ((panel.rect.width - 16.0) / 7.2).floor().max(4.0) as usize;
    let header_size = metrics.font_size * 0.85;
    let small_size = metrics.font_size * 0.8;

    paint_text_line(
        window,
        cx,
        &truncate_to_chars(&panel.content.header, max_chars),
        point(rect.left() + pad, rect.top() + px(10.0)),
        header_size,
        px(16.0),
        &metrics.font_family,
        theme.fg.to_hsla(),
        false,
    );

    let mut y = 12.0 + 18.0;
    let _ = &mut y;
    let content: &LinkPanelContent = &panel.content;
    if let Some(preview) = &content.preview {
        y += 8.0;
        if let Some(error) = &preview.error {
            paint_text_line(
                window,
                cx,
                &truncate_to_chars(&error.message(), max_chars),
                point(rect.left() + pad, rect.top() + px(y as f32)),
                small_size,
                px(17.0),
                &metrics.font_family,
                theme.danger.to_hsla(),
                false,
            );
            y += 17.0;
        } else {
            let digits = preview
                .lines
                .iter()
                .map(|l| l.number)
                .max()
                .unwrap_or(1)
                .to_string()
                .len();
            for line in &preview.lines {
                if line.focus {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(rect.left() + px(4.0), rect.top() + px(y as f32)),
                            size(px(panel.rect.width as f32 - 8.0), px(17.0)),
                        ),
                        theme.accent_wash.to_hsla(),
                    ));
                }
                let text = format!("{:>width$} {}", line.number, line.text, width = digits);
                paint_text_line(
                    window,
                    cx,
                    &truncate_to_chars(&text, max_chars),
                    point(rect.left() + pad, rect.top() + px(y as f32)),
                    small_size,
                    px(17.0),
                    &metrics.font_family,
                    if line.focus {
                        theme.fg.to_hsla()
                    } else {
                        theme.fg_dim.to_hsla()
                    },
                    false,
                );
                y += 17.0;
            }
        }
    }
    if let Some(url) = &content.url {
        y += 8.0;
        paint_text_line(
            window,
            cx,
            &truncate_to_chars(&url.host, max_chars),
            point(rect.left() + pad, rect.top() + px(y as f32)),
            small_size,
            px(17.0),
            &metrics.font_family,
            theme.accent.to_hsla(),
            false,
        );
        y += 17.0;
        if !url.path.is_empty() {
            paint_text_line(
                window,
                cx,
                &truncate_to_chars(&url.path, max_chars),
                point(rect.left() + pad, rect.top() + px(y as f32)),
                small_size,
                px(17.0),
                &metrics.font_family,
                theme.fg_dim.to_hsla(),
                false,
            );
        }
    }

    let rows_top = link_panel::panel_rows_top(content);
    for (index, row) in content.rows.iter().enumerate() {
        let row_y = rows_top + index as f64 * link_panel::PANEL_ROW_H;
        paint_link_panel_row(
            window,
            cx,
            metrics,
            rect,
            row_y,
            row,
            panel.hovered_row == Some(index),
            max_chars,
        );
    }
    // Second level (editor chooser) drawn above the panel beside its row.
    if let Some(submenu) = &panel.submenu {
        if let Some(parent) = content.rows.get(submenu.parent_row) {
            let srect = Bounds::new(
                point(
                    bounds.left() + px(submenu.rect.x as f32),
                    bounds.top() + px(submenu.rect.y as f32),
                ),
                size(
                    px(submenu.rect.width as f32),
                    px(submenu.rect.height as f32),
                ),
            );
            window.paint_quad(fill(srect, theme.surface.to_hsla()));
            window.paint_quad(outline(
                srect,
                theme.rule_strong.to_hsla(),
                BorderStyle::Solid,
            ));
            let sub_max_chars = ((submenu.rect.width - 16.0) / 7.2).floor().max(4.0) as usize;
            for (index, row) in parent.submenu.iter().enumerate() {
                let row_y = link_panel::SUBMENU_PAD
                    + index as f64 * link_panel::PANEL_ROW_H;
                paint_link_panel_row(
                    window,
                    cx,
                    metrics,
                    srect,
                    row_y,
                    row,
                    submenu.hovered_row == Some(index),
                    sub_max_chars,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_link_panel_row(
    window: &mut Window,
    cx: &mut App,
    metrics: &PaintMetrics,
    panel_rect: Bounds<Pixels>,
    row_y: f64,
    row: &link_panel::LinkPanelRow,
    hovered: bool,
    max_chars: usize,
) {
    let theme = metrics.colors.theme;
    let small_size = metrics.font_size * 0.8;
    let pad = px(8.0);
    if hovered {
        window.paint_quad(fill(
            Bounds::new(
                point(
                    panel_rect.left() + px(4.0),
                    panel_rect.top() + px(row_y as f32),
                ),
                size(
                    px(panel_rect.size.width.as_f32() - 8.0),
                    px(link_panel::PANEL_ROW_H as f32),
                ),
            ),
            theme.row_hover.to_hsla(),
        ));
    }
    paint_text_line(
        window,
        cx,
        &truncate_to_chars(&row.label, max_chars.saturating_sub(6)),
        point(
            panel_rect.left() + pad,
            panel_rect.top() + px((row_y + 3.0) as f32),
        ),
        small_size,
        px(18.0),
        &metrics.font_family,
        if hovered {
            theme.fg.to_hsla()
        } else {
            theme.fg_dim.to_hsla()
        },
        false,
    );
    if !row.submenu.is_empty() {
        // A row carries a hint OR a chevron in the same slot (old `.chevron`
        // in `.has-submenu`); never both, so every label starts at the same x.
        let chevron_x = (panel_rect.size.width.as_f32() - 8.0 - 7.0).max(8.0);
        paint_text_line(
            window,
            cx,
            "›",
            point(
                panel_rect.left() + px(chevron_x),
                panel_rect.top() + px((row_y + 3.0) as f32),
            ),
            metrics.font_size * 0.85,
            px(18.0),
            &metrics.font_family,
            theme.fg_faint.to_hsla(),
            false,
        );
    } else if let Some(hint) = &row.hint {
        let hint_chars = hint.chars().count();
        let hint_x =
            (panel_rect.size.width.as_f32() - 8.0 - hint_chars as f32 * 6.6).max(8.0);
        paint_text_line(
            window,
            cx,
            &truncate_to_chars(hint, 24),
            point(
                panel_rect.left() + px(hint_x),
                panel_rect.top() + px((row_y + 4.0) as f32),
            ),
            metrics.font_size * 0.72,
            px(16.0),
            &metrics.font_family,
            theme.fg_faint.to_hsla(),
            false,
        );
    }
}

