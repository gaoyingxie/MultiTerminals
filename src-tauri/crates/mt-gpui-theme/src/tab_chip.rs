//! The one tab chip every session / thread strip in the app is built from.
//!
//! Project terminal tabs, project chat tabs, terminal-follow faces and bot
//! thread tabs used to be three unrelated looks: different heights, radii,
//! padding, selected states, close buttons and trailing `+` buttons. This
//! module owns that visual contract so a strip only decides *what* it shows,
//! never *how* a chip is drawn.
//!
//! The helpers return plain [`gpui::Div`] builders on purpose: every caller
//! still owns its own ids, tooltips and event handlers (click, middle-click
//! close, right-click menu, drag start), so the shared part stays pure style
//! and structure.

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, ElementId, FontWeight, Hsla, IntoElement, SharedString, Stateful,
};
use crate::gpui_compat::{colored_icon, icon as compat_icon, svg_icon, tooltip_builder, KitIconName as IconName};
use crate::theme::{GraphiteTheme, MONO_FONT_FAMILY};

/// Height of every tab chip in every strip.
pub const TAB_CHIP_HEIGHT: f32 = 26.0;
/// The longest a chip may grow before its label ellipsises.
pub const TAB_CHIP_MAX_WIDTH: f32 = 210.0;
/// Leading icon size inside a chip.
pub const TAB_CHIP_ICON_SIZE: f32 = 12.0;
/// Trailing action (close / per-tab toggle) hit size inside a chip.
pub const TAB_CHIP_ACTION_SIZE: f32 = 18.0;
/// The trailing `+` / `▾` new-tab buttons.
pub const TAB_CHIP_NEW_SIZE: f32 = 24.0;

/// What every id-bearing chip helper returns, so callers can keep chaining
/// their own handlers and children.
pub type TabChip = Stateful<gpui::Div>;

/// The scrollable row that holds chips plus the trailing `+`.
pub fn tab_strip(id: impl Into<ElementId>) -> TabChip {
    div()
        .id(id)
        .flex()
        .flex_1()
        .min_w_0()
        .flex_row()
        .items_center()
        .gap(px(4.))
        .h_full()
        .overflow_x_scroll()
}

/// One chip container. `selected` draws the Graphite active tab (fill, hairline
/// ring and the accent rail every strip used to draw slightly differently).
pub fn tab_chip(
    theme: &GraphiteTheme,
    id: impl Into<ElementId>,
    selected: bool,
) -> TabChip {
    let chip = div()
        .id(id)
        .group(SharedString::from("mt-tab-chip"))
        .relative()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.))
        .h(px(TAB_CHIP_HEIGHT))
        .pl(px(8.))
        .pr(px(4.))
        .max_w(px(TAB_CHIP_MAX_WIDTH))
        .min_w_0()
        .rounded(px(theme.metrics.radius_lg))
        .border_1()
        .cursor_pointer()
        .text_size(px(theme.type_scale.base_sm))
        .font_weight(if selected {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .text_color(if selected {
            theme.fg.to_hsla()
        } else {
            theme.fg_dim.to_hsla()
        });
    if selected {
        chip.bg(theme.tab_active.to_hsla())
            .border_color(theme.tab_active_ring.to_hsla())
            .shadow(theme.tab_active_shadow.to_box_shadows())
            .child(
                div()
                    .absolute()
                    .left(px(4.))
                    .top(px(5.))
                    .bottom(px(5.))
                    .w(px(2.))
                    .rounded(px(1.))
                    .bg(theme.accent.to_hsla()),
            )
    } else {
        chip.border_color(gpui::transparent_black())
            .hover(|style| style.bg(theme.row_hover.to_hsla()))
    }
}

/// The chip's title. Always `min_w_0` + ellipsis so a long session title
/// shrinks the chip instead of pushing the strip wider than the window.
pub fn tab_chip_label(text: impl Into<SharedString>, selected: bool) -> gpui::Div {
    div()
        .min_w_0()
        .overflow_hidden()
        .text_ellipsis()
        .whitespace_nowrap()
        .font_weight(if selected {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .child(text.into())
}

/// The chip's leading icon: agent brand tint when present, else state graphite.
pub fn tab_chip_icon(theme: &GraphiteTheme, path: impl Into<SharedString>, selected: bool, agent_tint: Option<Hsla>) -> AnyElement {
    svg_icon(path, TAB_CHIP_ICON_SIZE, agent_tint.unwrap_or_else(|| if selected { theme.fg_dim.to_hsla() } else { theme.fg_faint.to_hsla() })).into_any_element()
}

/// A 5px status dot (terminal state, worker state, attention).
pub fn tab_chip_status_dot(color: Hsla) -> gpui::Div {
    div().flex_none().size(px(5.)).rounded_full().bg(color)
}

/// A tiny inline tag inside a chip (`Auto`, `Claude`, agent badge text).
pub fn tab_chip_tag(theme: &GraphiteTheme, text: impl Into<SharedString>) -> gpui::Div {
    div()
        .font_family(MONO_FONT_FAMILY)
        .flex_none()
        .text_size(px(theme.type_scale.micro))
        .font_weight(FontWeight::NORMAL)
        .text_color(theme.fg_faint.to_hsla())
        .child(text.into())
}

/// The compact `×` every closable chip carries. It only shows on hover of the
/// chip group unless the chip is selected.
pub fn tab_chip_close_button(
    theme: &GraphiteTheme,
    id: impl Into<ElementId>,
    selected: bool,
) -> TabChip {
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(TAB_CHIP_ACTION_SIZE))
        .rounded(px(theme.metrics.radius))
        .cursor_pointer()
        .opacity(if selected { 0.85 } else { 0.0 })
        .group_hover(SharedString::from("mt-tab-chip"), |style| {
            style.opacity(1.0)
        })
        .text_color(theme.fg_faint.to_hsla())
        .hover(|style| {
            style
                .bg(theme.row_hover.to_hsla())
                .text_color(theme.fg.to_hsla())
        })
        .child(compat_icon(IconName::X, 12.))
}

/// A trailing icon action inside a chip (the per-tab Terminal ↔ Chat toggle).
pub fn tab_chip_action_button(
    theme: &GraphiteTheme,
    id: impl Into<ElementId>,
    icon: IconName,
    tooltip: impl Into<SharedString>,
    active: bool,
) -> TabChip {
    let tooltip = tooltip_builder(tooltip);
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(TAB_CHIP_ACTION_SIZE))
        .rounded(px(theme.metrics.radius))
        .cursor_pointer()
        .opacity(if active { 1.0 } else { 0.55 })
        .hover(|style| style.bg(theme.row_hover.to_hsla()).opacity(1.0))
        .tooltip(tooltip)
        .child(colored_icon(
            icon,
            12.,
            if active {
                theme.fg.to_hsla()
            } else {
                theme.fg_faint.to_hsla()
            },
        ))
}

/// The trailing `+` that starts a new tab in the strip.
pub fn tab_chip_new_button(
    theme: &GraphiteTheme,
    id: impl Into<ElementId>,
    tooltip: impl Into<SharedString>,
) -> TabChip {
    let tooltip = tooltip_builder(tooltip);
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(TAB_CHIP_NEW_SIZE))
        .rounded(px(theme.metrics.radius))
        .border_1()
        .border_color(gpui::transparent_black())
        .text_color(theme.fg_faint.to_hsla())
        .cursor_pointer()
        .hover(move |style| {
            style
                .bg(theme.row_hover.to_hsla())
                .border_color(theme.rule.to_hsla())
                .text_color(theme.fg.to_hsla())
        })
        .tooltip(tooltip)
        .child(compat_icon(IconName::Plus, 12.))
}

/// The chevron beside `+` that opens the "new tab with…" menu.
pub fn tab_chip_menu_button(
    theme: &GraphiteTheme,
    id: impl Into<ElementId>,
    tooltip: impl Into<SharedString>,
) -> TabChip {
    let tooltip = tooltip_builder(tooltip);
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .w(px(18.))
        .h(px(TAB_CHIP_NEW_SIZE))
        .rounded(px(theme.metrics.radius))
        .border_1()
        .border_color(gpui::transparent_black())
        .text_color(theme.fg_faint.to_hsla())
        .cursor_pointer()
        .hover(move |style| {
            style
                .bg(theme.row_hover.to_hsla())
                .border_color(theme.rule.to_hsla())
                .text_color(theme.fg.to_hsla())
        })
        .tooltip(tooltip)
        .child(compat_icon(IconName::ChevronDown, 12.))
}

/// A strip that sits inside the window title bar's drag area must swallow the
/// press itself: Windows reads a bare press as a caption drag and the release
/// never arrives, so the click (and the middle-click close) would be lost.
pub fn titlebar_press_guard() -> gpui::Div {
    div()
        .flex_none()
        .occlude()
        .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_mouse_down(gpui::MouseButton::Middle, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chip_metrics_are_one_contract_for_every_strip() {
        assert_eq!(TAB_CHIP_HEIGHT, 26.0);
        assert_eq!(TAB_CHIP_ICON_SIZE, 12.0);
        assert_eq!(TAB_CHIP_ACTION_SIZE, 18.0);
        assert_eq!(TAB_CHIP_NEW_SIZE, 24.0);
        assert!(TAB_CHIP_MAX_WIDTH > 100.0);
    }
}
