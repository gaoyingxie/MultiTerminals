//! Workflows-specific declarative chrome built on [`mt_gpui_ui`], plus responsive layout metrics.

use gpui::prelude::*;
use gpui::{
    div, px, relative, AnyElement, CursorStyle, Div, ElementId, FontWeight, Hsla, SharedString,
    Stateful,
};
use mt_gpui_theme::gpui_compat::{colored_icon, ComponentIconName as IconName};
use mt_gpui_theme::{Color, GraphiteTheme, MONO_FONT_FAMILY};
use mt_gpui_ui::{
    h_stack, v_stack, Button, Callout, EllipsisLine, IconButton, PillBadge, StatusDot, Tone,
};
/// Sized icon from the shared GPUI compat buffer, re-exported so every Workflows
/// surface builds icons through one constructor.
pub(crate) use mt_gpui_theme::gpui_compat::icon as icon_px;

use mt_plugin_workflows::types::{
    WorkflowReviewVerdict, WorkflowRun, WorkflowRunStatus, WorkflowStepStatus,
};

use crate::state::{review_verdict_is_reject, review_verdict_label};

pub(crate) const DEFAULT_INSPECTOR_WIDTH: f32 = 290.0;
pub(crate) const MIN_INSPECTOR_WIDTH: f32 = 260.0;
pub(crate) const INSPECTOR_OVERLAY_BREAKPOINT: f32 = 1180.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkflowsResponsiveLayout {
    pub inspector_width: f32,
    pub inspector_overlay: bool,
    pub show_inspector: bool,
}

pub fn compute_responsive_layout(
    window_width: f32,
    inspector_visible: bool,
    inspector_width: f32,
    narrow_inspector_open: bool,
) -> WorkflowsResponsiveLayout {
    let w = if window_width.is_finite() && window_width > 0.0 { window_width } else { 1296.0 };
    let narrow = w < INSPECTOR_OVERLAY_BREAKPOINT;
    let max_insp = if narrow { (w - 300.0).clamp(MIN_INSPECTOR_WIDTH, 420.0) } else { 640.0 };
    WorkflowsResponsiveLayout {
        inspector_width: inspector_width.clamp(MIN_INSPECTOR_WIDTH, max_insp),
        inspector_overlay: narrow,
        show_inspector: if narrow { narrow_inspector_open } else { inspector_visible },
    }
}

pub(crate) fn wash(color: Color, alpha: f32) -> Hsla { color.with_alpha(alpha).to_hsla() }
pub(crate) fn btn(theme: GraphiteTheme, id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button { Button::new(theme, id, label).sm() }
pub(crate) fn icon_btn(theme: GraphiteTheme, id: impl Into<ElementId>, icon: IconName, tooltip: impl Into<SharedString>) -> IconButton { IconButton::new(theme, id, icon_px(icon, 14.)).size(24.).tooltip(tooltip) }
pub(crate) fn steps_label(steps: usize) -> String { if steps == 1 { "1 step".into() } else { format!("{steps} steps") } }

pub(crate) fn tone_color(theme: &GraphiteTheme, tone: Tone) -> Color {
    match tone {
        Tone::Accent => theme.accent,
        Tone::Ok => theme.ok,
        Tone::Warn => theme.warn,
        Tone::Danger => theme.danger,
        Tone::Neutral => theme.fg_faint,
    }
}

pub(crate) fn run_status_tone(status: WorkflowRunStatus) -> Tone {
    match status {
        WorkflowRunStatus::Running => Tone::Accent,
        WorkflowRunStatus::WaitingGate | WorkflowRunStatus::WaitingSignoff => Tone::Warn,
        WorkflowRunStatus::Completed => Tone::Ok,
        WorkflowRunStatus::Failed => Tone::Danger,
        WorkflowRunStatus::Cancelled | WorkflowRunStatus::Interrupted => Tone::Neutral,
    }
}

pub(crate) fn step_status_tone(status: WorkflowStepStatus) -> Tone {
    match status {
        WorkflowStepStatus::Running => Tone::Accent,
        WorkflowStepStatus::WaitingGate | WorkflowStepStatus::WaitingSignoff => Tone::Warn,
        WorkflowStepStatus::Completed => Tone::Ok,
        WorkflowStepStatus::Failed => Tone::Danger,
        _ => Tone::Neutral,
    }
}

pub(crate) fn step_status_color(theme: &GraphiteTheme, status: WorkflowStepStatus) -> Color {
    if status == WorkflowStepStatus::Ready { theme.done } else { tone_color(theme, step_status_tone(status)) }
}

pub(crate) fn section_label(theme: GraphiteTheme, label: impl Into<SharedString>) -> Div {
    div().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg_faint.to_hsla()).child(label.into())
}

pub(crate) fn hint(theme: GraphiteTheme, text: impl Into<SharedString>) -> Div {
    div().text_size(px(11.)).text_color(theme.fg_faint.to_hsla()).child(text.into())
}

pub(crate) fn body_copy(theme: GraphiteTheme, text: impl Into<SharedString>) -> Div {
    div().text_size(px(12.)).text_color(theme.fg_dim.to_hsla()).line_height(relative(1.5)).child(text.into())
}

pub(crate) fn panel_card(theme: GraphiteTheme) -> Div {
    v_stack(8.).min_w_0().p(px(12.)).rounded(px(5.)).bg(theme.canvas.to_hsla()).border_1().border_color(theme.rule.to_hsla())
}

pub(crate) fn panel_body() -> Div { v_stack(12.).p(px(14.)).min_w_0() }

pub(crate) fn mono_box(theme: GraphiteTheme, id: impl Into<ElementId>, max_h: Option<f32>, text: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .p(px(10.))
        .rounded(px(4.))
        .bg(theme.surface.to_hsla())
        .border_1()
        .border_color(theme.rule.to_hsla())
        .font_family(MONO_FONT_FAMILY)
        .text_size(px(11.5))
        .line_height(relative(1.5))
        .text_color(theme.fg.to_hsla())
        .when_some(max_h, |d, h| d.max_h(px(h)).overflow_y_scroll())
        .child(text.into())
}

pub(crate) fn callout(theme: GraphiteTheme, tone: Tone, message: impl Into<SharedString>) -> Callout {
    let icon = match tone {
        Tone::Danger => IconName::CircleAlert,
        Tone::Warn => IconName::TriangleAlert,
        _ => IconName::Info,
    };
    Callout::new(theme, tone, message).icon(icon_px(icon, 13.))
}

pub(crate) fn banner_strip(theme: GraphiteTheme, inner: impl IntoElement) -> Div {
    div().flex_none().px(px(10.)).py(px(6.)).bg(theme.surface.to_hsla()).border_b_1().border_color(theme.rule.to_hsla()).child(inner)
}

pub(crate) fn status_dot_ring(color: Color, size: f32, active: bool) -> AnyElement {
    let inner = StatusDot::new(color.to_hsla()).size(size);
    if !active { return inner.into_any_element(); }
    div()
        .flex_none().flex().items_center().justify_center()
        .size(px(size + 6.0)).rounded_full().bg(wash(color, 0.16))
        .child(inner)
        .into_any_element()
}

fn tab_shell(theme: GraphiteTheme, id: impl Into<ElementId>, active: bool, fg: Color) -> Stateful<Div> {
    let clear = gpui::transparent_black();
    div()
        .id(id)
        .flex().items_center().justify_center().gap(px(5.)).h(px(26.)).px(px(10.))
        .rounded(px(4.)).border_1().text_size(px(12.))
        .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
        .cursor(CursorStyle::PointingHand)
        .bg(if active { theme.tab_active.to_hsla() } else { clear })
        .border_color(if active { theme.tab_active_ring.to_hsla() } else { clear })
        .text_color(fg.to_hsla())
        .when(!active, |d| d.hover(move |s| s.bg(theme.row_hover.to_hsla()).text_color(theme.fg.to_hsla())))
}

pub(crate) fn ghost_tab(theme: GraphiteTheme, id: impl Into<ElementId>, label: impl Into<SharedString>, active: bool) -> Stateful<Div> {
    tab_shell(theme, id, active, if active { theme.fg } else { theme.fg_dim }).flex_none().child(label.into())
}

pub(crate) fn kv_line(theme: GraphiteTheme, label: impl Into<SharedString>, value: impl Into<SharedString>) -> Div {
    h_stack(8.).min_w_0()
        .child(div().flex_none().w(px(88.)).child(EllipsisLine::new(label, 11., theme.fg_faint.to_hsla())))
        .child(div().flex_1().min_w_0().child(EllipsisLine::new(value, 11.5, theme.fg.to_hsla())))
}

pub(crate) fn select_chip(theme: GraphiteTheme, id: impl Into<ElementId>, label: impl Into<SharedString>, value: impl Into<SharedString>) -> Stateful<Div> {
    let hover_border = theme.accent_ring.to_hsla();
    div()
        .id(id)
        .flex().flex_row().items_center().gap(px(6.)).h(px(26.)).px(px(8.)).min_w_0()
        .rounded(px(theme.metrics.radius)).border_1().border_color(theme.rule_strong.to_hsla())
        .bg(theme.canvas.to_hsla()).cursor(CursorStyle::PointingHand)
        .hover(move |s| s.border_color(hover_border).bg(theme.row_hover.to_hsla()))
        .child(div().flex_none().text_size(px(11.)).text_color(theme.fg_faint.to_hsla()).whitespace_nowrap().child(label.into()))
        .child(div().flex_1().min_w_0().child(EllipsisLine::new(value, 12., theme.fg.to_hsla()).weight(FontWeight::MEDIUM)))
        .child(colored_icon(IconName::ChevronsUpDown, 12., theme.fg_faint.to_hsla()))
}

pub(crate) fn icon_badge(theme: GraphiteTheme, icon: IconName, size: f32, color: Color) -> Div {
    div()
        .flex_none().flex().items_center().justify_center().size(px(size))
        .rounded(px(theme.metrics.radius)).bg(wash(color, 0.12)).border_1().border_color(wash(color, 0.3))
        .child(colored_icon(icon, (size * 0.5).max(10.), color.to_hsla()))
}

pub(crate) fn template_card(
    theme: GraphiteTheme,
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    description: impl Into<SharedString>,
    steps: usize,
    builtin: bool,
    selected: bool,
) -> Stateful<Div> {
    let desc: SharedString = description.into();
    let has_desc = !desc.trim().is_empty();
    let hover_border = theme.accent_ring_strong.to_hsla();
    let hover_bg = theme.row_hover.to_hsla();
    div()
        .id(id)
        .flex().flex_col().gap(px(7.)).w_full().min_w_0().p(px(10.))
        .rounded(px(theme.metrics.radius_lg)).border_1()
        .border_color(if selected { theme.accent_ring } else { theme.rule }.to_hsla())
        .bg(if selected { theme.accent_wash } else { theme.canvas }.to_hsla())
        .cursor(CursorStyle::PointingHand)
        .hover(move |s| s.border_color(hover_border).bg(hover_bg))
        .child(
            h_stack(8.).items_start().min_w_0()
                .child(icon_badge(theme, IconName::LayoutDashboard, 26., if selected { theme.accent } else { theme.fg_faint }))
                .child(
                    v_stack(2.).flex_1().min_w_0()
                        .child(EllipsisLine::new(name, 12.5, theme.fg.to_hsla()).semibold())
                        .when(has_desc, |d| d.child(EllipsisLine::new(desc, 11., theme.fg_dim.to_hsla()))),
                ),
        )
        .child(
            h_stack(5.)
                .child(PillBadge::new(theme, steps_label(steps), Tone::Neutral))
                .child(PillBadge::new(theme, if builtin { "built-in" } else { "custom" }, Tone::Neutral)),
        )
}

pub(crate) fn decision_hero_card(
    theme: GraphiteTheme,
    accent: Color,
    border: Hsla,
    title: impl Into<SharedString>,
    badge_text: impl Into<SharedString>,
    badge_tone: Tone,
    desc: impl Into<SharedString>,
) -> Div {
    panel_card(theme)
        .gap(px(10.))
        .border_color(border)
        .child(
            h_stack(8.).flex_wrap()
                .child(StatusDot::new(accent.to_hsla()).size(8.))
                .child(div().flex_1().min_w_0().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg.to_hsla()).child(title.into()))
                .child(PillBadge::new(theme, badge_text, badge_tone)),
        )
        .child(body_copy(theme, desc))
}

pub(crate) fn verdict_card(
    theme: GraphiteTheme,
    reviewer_title: &str,
    verdict: &WorkflowReviewVerdict,
    run: &WorkflowRun,
) -> AnyElement {
    let rejected = review_verdict_is_reject(verdict);
    let (tone, accent) = if rejected { (Tone::Danger, theme.danger) } else { (Tone::Ok, theme.ok) };
    let mut card = panel_card(theme)
        .border_color(wash(accent, 0.4))
        .bg(if rejected { theme.danger_wash.to_hsla() } else { wash(theme.ok, 0.07) })
        .child(h_stack(8.).flex_wrap().child(PillBadge::new(theme, review_verdict_label(verdict), tone)).child(hint(theme, reviewer_title.to_string())));
    if !verdict.summary.trim().is_empty() {
        card = card.child(div().text_size(px(12.)).text_color(theme.fg.to_hsla()).line_height(relative(1.45)).child(verdict.summary.clone()));
    }
    for target in &verdict.bounce_to {
        let title = run.steps_spec.iter().find(|s| s.id == target.step_id)
            .map(|s| format!("{} ({})", s.title, s.id)).unwrap_or_else(|| target.step_id.clone());
        let reason = if target.reason.trim().is_empty() { "Needs revision" } else { target.reason.as_str() };
        card = card.child(
            h_stack(5.).items_start().text_size(px(11.5)).text_color(theme.fg_dim.to_hsla())
                .child(div().flex_none().text_color(theme.danger.to_hsla()).child("↳"))
                .child(div().min_w_0().child(format!("{title}: {reason}"))),
        );
    }
    card.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_gpui_ui::EmptyState;

    #[test]
    fn responsive_layout_keeps_dag_canvas_wide_at_1296_and_1024() {
        let wide = compute_responsive_layout(1296.0, true, DEFAULT_INSPECTOR_WIDTH, false);
        assert!(!wide.inspector_overlay && wide.show_inspector);
        // Only the host sidebar, the resizer and the docked inspector take width from the canvas.
        let canvas_1296 = 1296.0 - 258.0 - 6.0 - wide.inspector_width;
        assert!(canvas_1296 >= 520.0, "canvas at 1296px was {canvas_1296}");

        let narrow = compute_responsive_layout(1024.0, true, DEFAULT_INSPECTOR_WIDTH, false);
        assert!(narrow.inspector_overlay && !narrow.show_inspector);
        let canvas_1024 = 1024.0 - 258.0;
        assert!(canvas_1024 >= 540.0, "canvas at 1024px was {canvas_1024}");

        let narrow_open = compute_responsive_layout(1024.0, true, DEFAULT_INSPECTOR_WIDTH, true);
        assert!(narrow_open.inspector_overlay && narrow_open.show_inspector);
    }

    #[test]
    fn steps_label_pluralizes_only_the_singular() {
        assert_eq!(steps_label(0), "0 steps");
        assert_eq!(steps_label(1), "1 step");
        assert_eq!(steps_label(4), "4 steps");
    }

    #[test]
    fn template_card_and_selectors_build_in_both_themes() {
        for theme in [GraphiteTheme::dark(), GraphiteTheme::light()] {
            let card = template_card(theme, "tpl-1", "Feature Delivery", "Plan -> Build -> Review", 3, true, true);
            let chip = select_chip(theme, "sel-agent", "Agent", "pi");
            let line = kv_line(theme, "Model", "pi · claude-sonnet-4-5");
            let badge = icon_badge(theme, IconName::Play, 28., theme.accent);
            let ringed = status_dot_ring(theme.ok, 7., true);
            let plain = status_dot_ring(theme.ok, 7., false);
            let empty = EmptyState::new(theme, "No runs", "Pick a template.").icon(icon_px(IconName::Play, 18.));
            let _ = (card, chip, line, badge, ringed, plain, empty);
        }
    }
}
