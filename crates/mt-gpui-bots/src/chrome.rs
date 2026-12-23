//! Thin Bots-specific UI composition helpers built directly on [`mt_gpui_ui`].
//!
//! All foundational primitives (`Button`, `IconButton`, `ActionChip`, `PillBadge`,
//! `CountBadge`, `StatusDot`, `Card`, `InsetRow`, `SectionHead`, `Hairline`,
//! `StatTile`, `Callout`, `EllipsisLine`, `FormField`, `SegmentedControl`,
//! `PageHeader`, `PageBody`, `EmptyState`, `ModalShell`, `PopoverShell`,
//! `AvatarCircle`, `compute_split_layout`) live in `mt_gpui_ui`.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, Div, ElementId, FontWeight, Hsla, SharedString, Stateful};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::assets::IconName;
use mt_gpui_theme::gpui_compat::tooltip_builder;
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY};
use mt_gpui_ui::{
    compute_split_layout, h_stack, Button, EllipsisLine, IconButton, SplitLayoutSpec, StatusDot,
    Tone, CONTROL_RADIUS,
};

/// Sized icon from the shared GPUI compat buffer, re-exported so every Bots
/// surface builds icons through one constructor.
pub(crate) use mt_gpui_theme::gpui_compat::icon as icon_px;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BotsResponsiveLayout {
    pub inspector_width: f32,
    pub inspector_overlay: bool,
    pub show_inspector: bool,
}

/// Compute responsive column widths for the Bots workspace via `mt_gpui_ui::compute_split_layout`.
pub fn compute_responsive_layout(
    window_width: f32,
    user_inspector_open: bool,
    narrow_inspector_open: bool,
) -> BotsResponsiveLayout {
    // The Bots sidebar is always rendered by the host, so only the inspector metrics matter here.
    let m = compute_split_layout(
        window_width,
        SplitLayoutSpec::default(),
        false,
        user_inspector_open,
        narrow_inspector_open,
    );
    BotsResponsiveLayout {
        inspector_width: m.inspector_width,
        inspector_overlay: m.inspector_overlay,
        show_inspector: m.show_inspector,
    }
}

pub(crate) fn btn(theme: GraphiteTheme, id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(theme, id, label)
}

pub(crate) fn icon_btn(
    theme: GraphiteTheme,
    id: impl Into<ElementId>,
    name: IconName,
    tooltip: impl Into<SharedString>,
) -> IconButton {
    IconButton::new(theme, id, icon_px(name, 14.)).size(24.).tooltip(tooltip)
}

/// Section heading in the shared `SectionHead` voice: sentence case, 12.5px
/// medium, so the sidebar and the right panel resolve one heading style.
pub(crate) fn section_head(theme: GraphiteTheme, title: impl Into<SharedString>) -> Div {
    h_stack(8.)
        .min_w_0()
        .child(EllipsisLine::new(title, theme.type_scale.base_md, theme.fg.to_hsla()).weight(FontWeight::MEDIUM))
}

/// Quiet mono meta text for counts, state words and agent names.
pub(crate) fn quiet_meta(theme: GraphiteTheme, text: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .font_family(MONO_FONT_FAMILY)
        .text_size(px(theme.type_scale.micro))
        .text_color(theme.fg_faint.to_hsla())
        .child(text.into())
}

/// Quiet status marker: a 5px semantic dot plus mono meta text.
pub(crate) fn status_mark(theme: GraphiteTheme, tone: Tone, text: impl Into<SharedString>) -> Div {
    h_stack(4.).flex_none().child(StatusDot::tone(&theme, tone).size(5.)).child(quiet_meta(theme, text))
}

pub(crate) fn text_input(theme: GraphiteTheme, state: &gpui::Entity<InputState>) -> Input {
    Input::new(state)
        .w_full()
        .rounded(px(CONTROL_RADIUS))
        .border_1()
        .border_color(theme.rule.to_hsla())
        .bg(theme.canvas.to_hsla())
}

pub(crate) fn text_area(theme: GraphiteTheme, state: &gpui::Entity<TextareaState>) -> Textarea {
    Textarea::new(state)
        .w_full()
        .rounded(px(CONTROL_RADIUS))
        .border_1()
        .border_color(theme.rule.to_hsla())
        .bg(theme.canvas.to_hsla())
}


pub(crate) fn clamp_text(text: impl Into<SharedString>, size: f32, color: Hsla, lines: usize) -> Div {
    div().text_size(px(size)).text_color(color).line_clamp(lines).child(text.into())
}

pub(crate) fn meta_item(theme: GraphiteTheme, icon: IconName, text: impl Into<SharedString>) -> Div {
    h_stack(4.)
        .text_size(px(theme.type_scale.micro))
        .text_color(theme.fg_faint.to_hsla())
        .child(icon_px(icon, 11.))
        .child(text.into())
}

pub(crate) fn icon_line(theme: GraphiteTheme, icon: IconName, text: impl Into<SharedString>) -> Div {
    h_stack(5.)
        .min_w_0()
        .text_color(theme.fg_faint.to_hsla())
        .child(icon_px(icon, 11.))
        .child(EllipsisLine::new(text, theme.type_scale.micro, theme.fg_faint.to_hsla()))
}

pub(crate) fn icon_line_tip(
    theme: GraphiteTheme,
    id: impl Into<SharedString>,
    icon: IconName,
    text: impl Into<SharedString>,
) -> Stateful<Div> {
    let text: SharedString = text.into();
    let tip = text.clone();
    icon_line(theme, icon, text).id(ElementId::Name(id.into())).tooltip(tooltip_builder(tip))
}

pub(crate) fn card_title_row(
    theme: GraphiteTheme,
    title: impl Into<SharedString>,
    badges: Vec<AnyElement>,
) -> Div {
    h_stack(10.)
        .justify_between()
        .child(
            div().flex_1().min_w_0().child(
                EllipsisLine::new(title, theme.type_scale.base_lg, theme.fg.to_hsla()).semibold(),
            ),
        )
        .child(h_stack(5.).flex_none().children(badges))
}

/// Compact 30×16 Graphite pill switch for boolean toggles (Look-around, auto-clean, etc.).
pub(crate) fn toggle_switch(
    theme: GraphiteTheme,
    id: impl Into<SharedString>,
    checked: bool,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    let track_bg = if checked { theme.accent } else { theme.row_active }.to_hsla();
    let track_border = if checked { theme.accent_ring } else { theme.rule_strong }.to_hsla();
    let thumb = if checked { theme.canvas } else { theme.fg_dim }.to_hsla();
    h_stack(7.)
        .id(ElementId::Name(id.into()))
        .flex_none()
        .cursor_pointer()
        .child(
            div()
                .flex_none()
                .w(px(30.)).h(px(16.)).px(px(2.))
                .rounded(px(99.))
                .border_1().border_color(track_border).bg(track_bg)
                .flex().items_center()
                .when(checked, |el| el.justify_end())
                .when(!checked, |el| el.justify_start())
                .child(div().size(px(11.)).rounded_full().bg(thumb)),
        )
        .child(
            div()
                .text_size(px(theme.type_scale.small))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.fg.to_hsla())
                .child(label.into()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_gpui_ui::{tone_palette, Tone};

    #[test]
    fn tone_palette_is_translucent() {
        let theme = GraphiteTheme::dark();
        let p = tone_palette(&theme, Tone::Ok);
        assert!(p.bg.a < 0.2 && p.border.a < 0.5);
        assert_eq!(p.fg, theme.ok.to_hsla());
    }

    #[test]
    fn responsive_layout_prevents_center_crush_at_1296_and_1024() {
        let wide = compute_responsive_layout(1296.0, true, false);
        assert!(!wide.inspector_overlay && wide.show_inspector);
        assert!(wide.inspector_width >= 320.0 && wide.inspector_width <= 380.0);
        // Only the host sidebar and the docked inspector take width from the centre pane.
        assert!(1296.0 - 258.0 - wide.inspector_width >= 420.0);

        let narrow = compute_responsive_layout(1024.0, true, false);
        assert!(narrow.inspector_overlay && !narrow.show_inspector);
        assert!(1024.0 - 258.0 >= 500.0);

        let narrow_open = compute_responsive_layout(1024.0, true, true);
        assert!(narrow_open.inspector_overlay && narrow_open.show_inspector);
    }
}
