//! Graphite surface containers, inset rows, section headings, dividers,
//! metric tiles, callouts and truncating text lines.

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, App, Div, FontWeight, Hsla, IntoElement, RenderOnce, SharedString, Window,
};
use mt_gpui_theme::gpui_compat::Icon;
use mt_gpui_theme::{GraphiteTheme, RADIUS, RADIUS_LG};

use crate::badge::{tone_palette, CountBadge, Tone};

/// Radius aliases kept for downstream crates; the tokens live in `mt_gpui_theme`.
pub const CARD_RADIUS: f32 = RADIUS_LG;
pub const CONTROL_RADIUS: f32 = RADIUS;
pub const INSET_RADIUS: f32 = RADIUS;

/// Shorthand vertical flex stack with a fixed pixel gap.
pub fn v_stack(gap_px: f32) -> Div {
    div().flex().flex_col().gap(px(gap_px))
}

/// Shorthand horizontal flex stack with centred items and a fixed pixel gap.
pub fn h_stack(gap_px: f32) -> Div {
    div().flex().flex_row().items_center().gap(px(gap_px))
}

/// Graphite surface card: 1px `rule` border, `surface` fill, 6px radius.
#[derive(IntoElement)]
pub struct Card {
    theme: GraphiteTheme,
    padding: f32,
    gap: f32,
    elevated: bool,
    children: Vec<AnyElement>,
}

impl Card {
    pub fn new(theme: GraphiteTheme) -> Self {
        Self { theme, padding: 12.0, gap: 8.0, elevated: false, children: Vec::new() }
    }

    pub fn padding(mut self, padding_px: f32) -> Self { self.padding = padding_px.max(0.0); self }
    pub fn gap(mut self, gap_px: f32) -> Self { self.gap = gap_px.max(0.0); self }
    pub fn elevated(mut self, elevated: bool) -> Self { self.elevated = elevated; self }
    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
    pub fn children(mut self, items: impl IntoIterator<Item = AnyElement>) -> Self {
        self.children.extend(items);
        self
    }
}

impl RenderOnce for Card {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let border = if self.elevated { self.theme.rule_strong } else { self.theme.rule };
        let mut el = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(px(self.gap))
            .p(px(self.padding))
            .rounded(px(self.theme.metrics.radius_lg))
            .bg(self.theme.surface.to_hsla())
            .border_1()
            .border_color(border.to_hsla())
            .children(self.children);
        if self.elevated {
            el = el.shadow(self.theme.shadow_sm.to_box_shadows());
        }
        el
    }
}

/// Softer nested row inside a [`Card`] (canvas wash at 55% alpha, 4px radius).
#[derive(IntoElement)]
pub struct InsetRow {
    theme: GraphiteTheme,
    horizontal: bool,
    padding: f32,
    gap: f32,
    children: Vec<AnyElement>,
}

impl InsetRow {
    pub fn new(theme: GraphiteTheme) -> Self {
        Self { theme, horizontal: false, padding: 8.0, gap: 4.0, children: Vec::new() }
    }

    pub fn horizontal(mut self) -> Self { self.horizontal = true; self }
    pub fn padding(mut self, padding_px: f32) -> Self { self.padding = padding_px.max(0.0); self }
    pub fn gap(mut self, gap_px: f32) -> Self { self.gap = gap_px.max(0.0); self }
    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
    pub fn children(mut self, items: impl IntoIterator<Item = AnyElement>) -> Self {
        self.children.extend(items);
        self
    }
}

impl RenderOnce for InsetRow {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut el = div()
            .flex()
            .min_w_0()
            .gap(px(self.gap))
            .p(px(self.padding))
            .rounded(px(self.theme.metrics.radius))
            .bg(self.theme.canvas.to_hsla().opacity(0.55))
            .border_1()
            .border_color(self.theme.rule.to_hsla());
        el = if self.horizontal {
            el.flex_row().items_center().justify_between()
        } else {
            el.flex_col()
        };
        el.children(self.children)
    }
}

/// Section heading inside a page or card: title + optional icon/count + right slot.
#[derive(IntoElement)]
pub struct SectionHead {
    theme: GraphiteTheme,
    title: SharedString,
    icon: Option<Icon>,
    count: Option<usize>,
    right: Option<AnyElement>,
}

impl SectionHead {
    pub fn new(theme: GraphiteTheme, title: impl Into<SharedString>) -> Self {
        Self { theme, title: title.into(), icon: None, count: None, right: None }
    }

    pub fn icon(mut self, icon: Icon) -> Self { self.icon = Some(icon); self }
    pub fn count(mut self, count: usize) -> Self { self.count = Some(count); self }
    pub fn right(mut self, right: impl IntoElement) -> Self {
        self.right = Some(right.into_any_element());
        self
    }
}

impl RenderOnce for SectionHead {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut title_row = h_stack(4.).items_baseline().min_w_0()
            .child(EllipsisLine::new(self.title, self.theme.type_scale.base_md, self.theme.fg.to_hsla()).weight(FontWeight::MEDIUM));
        if let Some(count) = self.count {
            title_row = title_row.child(CountBadge::new(self.theme, count));
        }
        let mut left = h_stack(8.).min_w_0();
        if let Some(icon) = self.icon {
            left = left.child(icon.text_color(self.theme.fg_dim.to_hsla()));
        }
        left = left.child(title_row);
        let mut row = h_stack(8.).w_full().justify_between().child(left);
        if let Some(right) = self.right {
            row = row.child(div().flex_none().child(right));
        }
        row
    }
}

/// 1px Graphite `rule` hairline (horizontal by default, or vertical).
#[derive(Clone, Copy, IntoElement)]
pub struct Hairline {
    theme: GraphiteTheme,
    vertical: bool,
    strong: bool,
}

impl Hairline {
    pub fn new(theme: GraphiteTheme) -> Self { Self { theme, vertical: false, strong: false } }
    pub fn vertical(mut self) -> Self { self.vertical = true; self }
    pub fn strong(mut self) -> Self { self.strong = true; self }
}

impl RenderOnce for Hairline {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let color = if self.strong { self.theme.divider } else { self.theme.rule }.to_hsla();
        if self.vertical {
            div().flex_none().w(px(1.)).h_full().bg(color)
        } else {
            div().flex_none().h(px(1.)).w_full().bg(color)
        }
    }
}

/// Compact metric tile: quiet micro label above one prominent value.
#[derive(Clone, IntoElement)]
pub struct StatTile {
    theme: GraphiteTheme,
    label: SharedString,
    value: SharedString,
    sublabel: Option<SharedString>,
    tone: Option<Tone>,
}

impl StatTile {
    pub fn new(
        theme: GraphiteTheme,
        label: impl Into<SharedString>,
        value: impl Into<SharedString>,
    ) -> Self {
        Self { theme, label: label.into(), value: value.into(), sublabel: None, tone: None }
    }

    pub fn sublabel(mut self, text: impl Into<SharedString>) -> Self { self.sublabel = Some(text.into()); self }
    pub fn tone(mut self, tone: Tone) -> Self { self.tone = Some(tone); self }
}

impl RenderOnce for StatTile {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let value_color = match self.tone {
            Some(tone) => tone_palette(&self.theme, tone).fg,
            None => self.theme.fg.to_hsla(),
        };
        let micro = self.theme.type_scale.micro;
        let faint = self.theme.fg_faint.to_hsla();
        let mut el = div()
            .flex_1()
            .min_w(px(120.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(self.theme.metrics.radius_lg))
            .bg(self.theme.surface.to_hsla())
            .border_1()
            .border_color(self.theme.rule.to_hsla())
            .child(div().text_size(px(micro)).text_color(faint).child(self.label))
            .child(
                div()
                    .text_size(px(self.theme.type_scale.base_lg))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(value_color)
                    .child(self.value),
            );
        if let Some(sub) = self.sublabel {
            el = el.child(div().text_size(px(micro)).text_color(faint).child(sub));
        }
        el
    }
}

/// Tinted inline callout for notices, warnings, errors and confirmations.
#[derive(IntoElement)]
pub struct Callout {
    theme: GraphiteTheme,
    tone: Tone,
    icon: Option<Icon>,
    text: SharedString,
    action: Option<AnyElement>,
}

impl Callout {
    pub fn new(theme: GraphiteTheme, tone: Tone, text: impl Into<SharedString>) -> Self {
        Self { theme, tone, icon: None, text: text.into(), action: None }
    }

    pub fn icon(mut self, icon: Icon) -> Self { self.icon = Some(icon); self }
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

impl RenderOnce for Callout {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let p = tone_palette(&self.theme, self.tone);
        let mut row = div()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(8.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(self.theme.metrics.radius))
            .border_1()
            .border_color(p.border)
            .bg(p.bg);
        if let Some(icon) = self.icon {
            row = row.child(div().flex_none().pt(px(1.)).child(icon.text_color(p.fg)));
        }
        row = row.child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(self.theme.type_scale.small))
                .text_color(p.fg)
                .child(self.text),
        );
        if let Some(action) = self.action {
            row = row.child(div().flex_none().child(action));
        }
        row
    }
}

/// Single-line text that ellipsises cleanly instead of stretching its parent.
#[derive(Clone, IntoElement)]
pub struct EllipsisLine {
    text: SharedString,
    size: f32,
    color: Hsla,
    weight: FontWeight,
}

impl EllipsisLine {
    pub fn new(text: impl Into<SharedString>, size: f32, color: Hsla) -> Self {
        Self { text: text.into(), size, color, weight: FontWeight::NORMAL }
    }

    pub fn weight(mut self, weight: FontWeight) -> Self { self.weight = weight; self }
    pub fn semibold(self) -> Self { self.weight(FontWeight::SEMIBOLD) }
}

impl RenderOnce for EllipsisLine {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .text_size(px(self.size))
            .font_weight(self.weight)
            .text_color(self.color)
            .child(self.text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_primitives_build_in_dark_and_light() {
        for theme in [GraphiteTheme::dark(), GraphiteTheme::light()] {
            let _card = Card::new(theme)
                .padding(12.0)
                .gap(8.0)
                .elevated(true)
                .child(SectionHead::new(theme, "Summary").count(3))
                .child(Hairline::new(theme))
                .child(InsetRow::new(theme).horizontal().child(EllipsisLine::new(
                    "C:/Users/dev/project/src/main.rs",
                    theme.type_scale.small,
                    theme.fg_dim.to_hsla(),
                )))
                .child(StatTile::new(theme, "Runs", "42").sublabel("today").tone(Tone::Ok))
                .child(Callout::new(theme, Tone::Warn, "Check configuration"));
        }
    }
}
