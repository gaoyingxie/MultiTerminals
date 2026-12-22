//! Graphite buttons, compact action chips and icon-only buttons.

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    div, px, App, ClickEvent, Div, ElementId, FontWeight, Hsla, IntoElement, RenderOnce,
    SharedString, Stateful, Window,
};
use mt_gpui_theme::gpui_compat::{tooltip_builder, Icon};
use mt_gpui_theme::{Color, GraphiteTheme};

use crate::badge::{tone_palette, Tone};

pub type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Visual hierarchy of a Graphite button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

/// Height / padding / typography scale shared across buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ButtonSize {
    Xs,
    Sm,
    Md,
}

impl ButtonSize {
    /// `(height_px, pad_x_px, gap_px, font_size_px)`.
    pub const fn metrics(self) -> (f32, f32, f32, f32) {
        match self {
            ButtonSize::Xs => (22.0, 7.0, 4.0, 11.0),
            ButtonSize::Sm => (25.0, 9.0, 5.0, 12.0),
            ButtonSize::Md => (28.0, 11.0, 6.0, 12.5),
        }
    }
}

/// Resolved rest and hover colours for a [`ButtonKind`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ButtonPalette {
    pub bg: Hsla,
    pub border: Hsla,
    pub fg: Hsla,
    pub hover_bg: Hsla,
    pub hover_border: Hsla,
    pub hover_fg: Hsla,
}

/// Resolve Graphite rest + hover tokens for a button kind.
pub fn button_palette(theme: &GraphiteTheme, kind: ButtonKind) -> ButtonPalette {
    let clear = gpui::transparent_black();
    match kind {
        // The primary action is an off-white from the ramp with dark text on
        // dark, and its inverse on light; the accent stays for selection.
        ButtonKind::Primary => {
            let (bg, hover_bg, fg) = if theme.scheme.is_dark() {
                (Color::hex(0xe4e6ec), Color::hex(0xf4f5f8), Color::hex(0x101114))
            } else {
                (Color::hex(0x1e2026), Color::hex(0x2f323a), Color::hex(0xffffff))
            };
            ButtonPalette {
                bg: bg.to_hsla(),
                border: clear,
                fg: fg.to_hsla(),
                hover_bg: hover_bg.to_hsla(),
                hover_border: clear,
                hover_fg: fg.to_hsla(),
            }
        }
        ButtonKind::Secondary => ButtonPalette {
            bg: theme.row_hover.to_hsla(),
            border: theme.rule_strong.to_hsla(),
            fg: theme.fg.to_hsla(),
            hover_bg: theme.row_solid.to_hsla(),
            hover_border: theme.rule_strong.to_hsla(),
            hover_fg: theme.fg.to_hsla(),
        },
        ButtonKind::Ghost => ButtonPalette {
            bg: clear,
            border: clear,
            fg: theme.fg_dim.to_hsla(),
            hover_bg: theme.row_hover.to_hsla(),
            hover_border: theme.rule.to_hsla(),
            hover_fg: theme.fg.to_hsla(),
        },
        ButtonKind::Danger => ButtonPalette {
            bg: theme.danger_wash.to_hsla(),
            border: theme.danger.to_hsla().opacity(0.16),
            fg: theme.danger.to_hsla(),
            hover_bg: theme.danger.to_hsla().opacity(0.18),
            hover_border: theme.danger.to_hsla().opacity(0.3),
            hover_fg: theme.danger.to_hsla(),
        },
    }
}

fn wire_interactive(
    mut el: Stateful<Div>,
    disabled: bool,
    tooltip: Option<SharedString>,
    hover_bg: Hsla,
    hover_border: Option<Hsla>,
    hover_fg: Hsla,
    on_click: Option<ClickHandler>,
) -> Stateful<Div> {
    if let Some(tip) = tooltip {
        el = el.tooltip(tooltip_builder(tip));
    }
    if disabled {
        return el.opacity(0.45);
    }
    el = el.cursor_pointer().hover(move |s| {
        let s = s.bg(hover_bg).text_color(hover_fg);
        if let Some(border) = hover_border {
            s.border_color(border)
        } else {
            s
        }
    });
    if let Some(handler) = on_click {
        el = el.on_click(move |event, window, cx| handler(event, window, cx));
    }
    el
}

/// Lightweight Graphite button: Secondary by default, one solid off-white fill
/// for Primary, a tinted wash for Danger, transparent for Ghost.
#[derive(IntoElement)]
pub struct Button {
    theme: GraphiteTheme,
    id: ElementId,
    label: SharedString,
    kind: ButtonKind,
    size: ButtonSize,
    icon: Option<Icon>,
    tooltip: Option<SharedString>,
    disabled: bool,
    on_click: Option<ClickHandler>,
}

impl Button {
    pub fn new(
        theme: GraphiteTheme,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
    ) -> Self {
        Self {
            theme,
            id: id.into(),
            label: label.into(),
            kind: ButtonKind::Secondary,
            size: ButtonSize::Md,
            icon: None,
            tooltip: None,
            disabled: false,
            on_click: None,
        }
    }

    pub fn kind(mut self, kind: ButtonKind) -> Self { self.kind = kind; self }
    pub fn primary(self) -> Self { self.kind(ButtonKind::Primary) }
    pub fn secondary(self) -> Self { self.kind(ButtonKind::Secondary) }
    pub fn ghost(self) -> Self { self.kind(ButtonKind::Ghost) }
    pub fn danger(self) -> Self { self.kind(ButtonKind::Danger) }
    pub fn size(mut self, size: ButtonSize) -> Self { self.size = size; self }
    pub fn xs(self) -> Self { self.size(ButtonSize::Xs) }
    pub fn sm(self) -> Self { self.size(ButtonSize::Sm) }
    pub fn md(self) -> Self { self.size(ButtonSize::Md) }
    pub fn small(self) -> Self { self.size(ButtonSize::Sm) }
    pub fn icon(mut self, icon: Icon) -> Self { self.icon = Some(icon); self }
    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self { self.tooltip = Some(text.into()); self }
    pub fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }
    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let p = button_palette(&self.theme, self.kind);
        let (height, pad_x, gap, font_size) = self.size.metrics();
        let mut el = div()
            .id(self.id)
            .flex_none().flex().flex_row().items_center().justify_center()
            .gap(px(gap)).h(px(height)).px(px(pad_x))
            .rounded(px(self.theme.metrics.radius))
            .border_1().border_color(p.border).bg(p.bg)
            .text_size(px(font_size)).font_weight(FontWeight::MEDIUM)
            .text_color(p.fg).whitespace_nowrap();
        if let Some(icon) = self.icon {
            el = el.child(icon.text_color(p.fg));
        }
        el = el.child(self.label);
        wire_interactive(el, self.disabled, self.tooltip, p.hover_bg, Some(p.hover_border), p.hover_fg, self.on_click)
    }
}

/// Compact clickable chip for inline filters, quick actions and tag toggles.
#[derive(IntoElement)]
pub struct ActionChip {
    theme: GraphiteTheme,
    id: ElementId,
    label: SharedString,
    tone: Tone,
    active: bool,
    icon: Option<Icon>,
    tooltip: Option<SharedString>,
    disabled: bool,
    on_click: Option<ClickHandler>,
}

impl ActionChip {
    pub fn new(
        theme: GraphiteTheme,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
    ) -> Self {
        Self {
            theme,
            id: id.into(),
            label: label.into(),
            tone: Tone::Neutral,
            active: false,
            icon: None,
            tooltip: None,
            disabled: false,
            on_click: None,
        }
    }

    pub fn tone(mut self, tone: Tone) -> Self { self.tone = tone; self }
    pub fn active(mut self, active: bool) -> Self { self.active = active; self }
    pub fn icon(mut self, icon: Icon) -> Self { self.icon = Some(icon); self }
    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self { self.tooltip = Some(text.into()); self }
    pub fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }
    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for ActionChip {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let effective_tone = if self.active && self.tone == Tone::Neutral {
            Tone::Accent
        } else {
            self.tone
        };
        let p = tone_palette(&self.theme, effective_tone);
        let hover_bg = if effective_tone == Tone::Neutral {
            self.theme.row_active.to_hsla()
        } else {
            p.fg.opacity(0.2)
        };
        let hover_fg = if effective_tone == Tone::Neutral {
            self.theme.fg.to_hsla()
        } else {
            p.fg
        };
        let mut el = div()
            .id(self.id)
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .h(px(22.))
            .px(px(7.))
            .rounded(px(self.theme.metrics.radius))
            .border_1()
            .border_color(p.border)
            .bg(p.bg)
            .text_size(px(self.theme.type_scale.small))
            .font_weight(if self.active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
            .text_color(p.fg)
            .whitespace_nowrap();
        if let Some(icon) = self.icon {
            el = el.child(icon.text_color(p.fg));
        }
        el = el.child(self.label);
        wire_interactive(el, self.disabled, self.tooltip, hover_bg, None, hover_fg, self.on_click)
    }
}

/// Square icon-only action button (26px default) with optional tooltip.
#[derive(IntoElement)]
pub struct IconButton {
    theme: GraphiteTheme,
    id: ElementId,
    icon: Icon,
    kind: ButtonKind,
    size: f32,
    tooltip: Option<SharedString>,
    disabled: bool,
    on_click: Option<ClickHandler>,
}

impl IconButton {
    pub fn new(theme: GraphiteTheme, id: impl Into<ElementId>, icon: Icon) -> Self {
        Self {
            theme,
            id: id.into(),
            icon,
            kind: ButtonKind::Ghost,
            size: 26.0,
            tooltip: None,
            disabled: false,
            on_click: None,
        }
    }

    pub fn kind(mut self, kind: ButtonKind) -> Self { self.kind = kind; self }
    pub fn danger(self) -> Self { self.kind(ButtonKind::Danger) }
    pub fn secondary(self) -> Self { self.kind(ButtonKind::Secondary) }
    pub fn size(mut self, size_px: f32) -> Self { self.size = size_px.max(18.0); self }
    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self { self.tooltip = Some(text.into()); self }
    pub fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }
    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for IconButton {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let p = button_palette(&self.theme, self.kind);
        let el = div()
            .id(self.id)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(self.size))
            .rounded(px(self.theme.metrics.radius))
            .border_1()
            .border_color(p.border)
            .bg(p.bg)
            .text_color(p.fg)
            .child(self.icon);
        wire_interactive(el, self.disabled, self.tooltip, p.hover_bg, Some(p.hover_border), p.hover_fg, self.on_click)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_gpui_theme::gpui_compat::{icon, KitIconName};

    #[test]
    fn button_palettes_stay_distinct_in_both_themes() {
        for theme in [GraphiteTheme::dark(), GraphiteTheme::light()] {
            let primary = button_palette(&theme, ButtonKind::Primary);
            // Primary is the one solid, high-contrast fill: an off-white from
            // the ramp with dark text on dark, and its inverse on light.
            let (bg, fg) = if theme.scheme.is_dark() {
                (Color::hex(0xe4e6ec), Color::hex(0x101114))
            } else {
                (Color::hex(0x1e2026), Color::hex(0xffffff))
            };
            assert_eq!(primary.bg, bg.to_hsla());
            assert_eq!(primary.fg, fg.to_hsla());
            assert_eq!(primary.border.a, 0.0);
            assert!(fg.contrast_ratio(bg) >= 4.5);
            let ghost = button_palette(&theme, ButtonKind::Ghost);
            assert_eq!(ghost.bg.a, 0.0);
            assert_eq!(ghost.border.a, 0.0);
            assert!(ghost.hover_bg.a > 0.0);

            let danger = button_palette(&theme, ButtonKind::Danger);
            assert_eq!(danger.fg, theme.danger.to_hsla());
            assert!(danger.bg.a > 0.0 && danger.bg.a < 0.25);
            assert!(danger.border.a > 0.0 && danger.border.a <= 0.16);

            let secondary = button_palette(&theme, ButtonKind::Secondary);
            assert_eq!(secondary.fg, theme.fg.to_hsla());
        }
    }

    #[test]
    fn button_sizes_and_builders_work() {
        let (h_xs, _, _, f_xs) = ButtonSize::Xs.metrics();
        let (h_sm, _, _, f_sm) = ButtonSize::Sm.metrics();
        let (h_md, _, _, f_md) = ButtonSize::Md.metrics();
        assert!(h_xs < h_sm && h_sm < h_md);
        assert!(f_xs < f_sm && f_sm < f_md);

        let dark = GraphiteTheme::dark();
        let btn = Button::new(dark, "save-btn", "Save").primary().sm().disabled(true).tooltip("Save");
        assert_eq!(btn.kind, ButtonKind::Primary);
        assert_eq!(btn.size, ButtonSize::Sm);
        assert!(btn.disabled);

        let chip = ActionChip::new(dark, "filter-active", "Active").active(true).tone(Tone::Ok);
        assert!(chip.active && chip.tone == Tone::Ok);

        let icon_btn = IconButton::new(dark, "add", icon(KitIconName::Plus, 13.0)).size(10.0).danger();
        assert_eq!(icon_btn.size, 18.0);
        assert_eq!(icon_btn.kind, ButtonKind::Danger);
    }
}
