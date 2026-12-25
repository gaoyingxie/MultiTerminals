//! Context usage ring in the composer footer: a 16px ring with a 3px band,
//! colored by the shared usage tier, and a compact telemetry popover on hover.

use gpui::prelude::*;
use gpui::{
    canvas, div, point, px, relative, AnyElement, Bounds, Div, FontWeight, Hsla, Pixels, Point,
    SharedString, Window,
};
use gpui_component::tooltip::Tooltip;
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY};

use super::chrome::label;
use super::state::{ContextMeter, ContextPopover, ContextTone};

const RING_DIAMETER: f32 = 16.0;
const RING_BAND: f32 = 3.0;

fn tone_color(theme: &GraphiteTheme, tone: ContextTone) -> Hsla {
    match tone {
        ContextTone::Normal => theme.accent,
        ContextTone::Warning => theme.warn,
        ContextTone::Danger => theme.danger,
    }
    .to_hsla()
}

fn mono_label(size: f32, color: Hsla, weight: FontWeight, text: impl Into<SharedString>) -> Div {
    label(size, color, text).font_family(SharedString::from(MONO_FONT_FAMILY)).font_weight(weight)
}

fn metric_cell(theme: GraphiteTheme, caption: &'static str, value: impl IntoElement) -> impl IntoElement {
    div()
        .flex_1().min_w_0().flex().flex_col().gap(px(2.0))
        .px(px(9.0)).py(px(7.0)).rounded(px(8.0)).bg(theme.row_hover.to_hsla())
        .child(label(10.5, theme.fg_faint.to_hsla(), caption).font_weight(FontWeight::MEDIUM))
        .child(value)
}

fn telemetry_card(theme: GraphiteTheme, model: ContextPopover) -> impl IntoElement {
    let muted = theme.fg_faint.to_hsla();
    let tone = tone_color(&theme, model.tone);
    let header = div()
        .flex().items_baseline().justify_between().mb(px(8.0))
        .child(label(11.0, muted, "Context Window").font_weight(FontWeight::SEMIBOLD))
        .child(mono_label(18.0, tone, FontWeight::BOLD, model.percent_label));
    let track = div().w_full().h(px(6.0)).rounded_full().bg(theme.rule.to_hsla())
        .when(model.bar_fraction > 0.0, |d| d.child(div().h_full().rounded_full().bg(tone).w(relative(model.bar_fraction))));
    let token_row = div()
        .flex().items_center().justify_between().mt(px(7.0)).mb(px(10.0))
        .child(mono_label(11.5, theme.fg.to_hsla(), FontWeight::SEMIBOLD, model.used_label))
        .child(mono_label(11.5, muted, FontWeight::NORMAL, model.max_label));
    let fg = theme.fg.to_hsla();
    let (speed_color, speed_weight) = if model.output_speed_label.is_some() { (fg, FontWeight::BOLD) } else { (muted, FontWeight::NORMAL) };
    let speed = mono_label(13.0, speed_color, speed_weight, model.output_speed_label.unwrap_or_else(|| "—".into()));
    let cache: AnyElement = match model.cache_hit_label {
        Some(text) => div()
            .flex().items_center().gap(px(5.0))
            .child(div().size(px(6.0)).rounded_full().bg(theme.ok.to_hsla()))
            .child(mono_label(13.0, fg, FontWeight::BOLD, text))
            .into_any_element(),
        None => mono_label(13.0, muted, FontWeight::NORMAL, "—").into_any_element(),
    };
    let bottom = div()
        .flex().gap(px(8.0))
        .child(metric_cell(theme, "Output Speed", speed))
        .child(metric_cell(theme, "Cache Hit", cache));
    div()
        .w(px(264.0)).rounded(px(12.0)).border_1().border_color(theme.rule.to_hsla())
        .bg(theme.surface.to_hsla()).shadow(theme.shadow.to_box_shadows())
        .px(px(13.0)).py(px(12.0)).text_color(fg)
        .child(header).child(track).child(token_row).child(bottom)
}

pub fn context_ring(theme: GraphiteTheme, meter: ContextMeter, tps: Option<f64>, zoom: f32) -> impl IntoElement {
    let percent = meter.percent.min(100);
    let fill = tone_color(&theme, ContextTone::for_percent(percent));
    div()
        .id("chat-context-ring")
        .flex_none()
        .size(px(RING_DIAMETER * zoom))
        .tooltip(move |window, cx| {
            Tooltip::element(move |_, _| telemetry_card(theme, meter.popover(tps)))
                .m_0().p_0().border_0().bg(gpui::transparent_black()).shadow_none()
                .build(window, cx)
        })
        .child(
            canvas(|_, _, _| {}, move |bounds, _, window, _| {
                paint_ring(window, bounds, percent as f32, theme.rule.to_hsla(), fill, zoom);
            })
            .size(px(RING_DIAMETER * zoom)),
        )
}

fn paint_ring(window: &mut Window, bounds: Bounds<Pixels>, percent: f32, track: Hsla, fill: Hsla, zoom: f32) {
    let width = px(RING_BAND * zoom);
    let r = (RING_DIAMETER - RING_BAND) * 0.5 * zoom;
    let half = RING_DIAMETER * 0.5 * zoom;
    let center = point(bounds.origin.x + px(half), bounds.origin.y + px(half));
    if let Some(path) = sweep_path(center, r, 360.0, width) {
        window.paint_path(path, track);
    }
    if percent > 0.0 {
        if let Some(path) = sweep_path(center, r, percent.clamp(0.0, 100.0) * 3.6, width) {
            window.paint_path(path, fill);
        }
    }
}

/// Point at `deg` clockwise from 12 o'clock on a circle of radius `r` around `center`.
fn on_circle(center: Point<Pixels>, r: f32, deg: f32) -> Point<Pixels> {
    let rad = deg.to_radians();
    point(center.x + px(r * rad.sin()), center.y - px(r * rad.cos()))
}

/// Open arc from 12 o'clock sweeping `sweep_deg` clockwise (0 < sweep_deg <= 360).
fn sweep_path(center: Point<Pixels>, r: f32, sweep_deg: f32, width: Pixels) -> Option<gpui::Path> {
    let mut b = gpui::PathBuilder::stroke(width);
    let start = on_circle(center, r, 0.0);
    b.move_to(start);
    if sweep_deg >= 359.9 {
        let half = on_circle(center, r, 180.0);
        b.arc_to(point(px(r), px(r)), px(0.0), false, true, half);
        b.arc_to(point(px(r), px(r)), px(0.0), false, true, start);
    } else {
        let end = on_circle(center, r, sweep_deg);
        b.arc_to(point(px(r), px(r)), px(0.0), sweep_deg > 180.0, true, end);
    }
    b.build().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_angles_start_at_top_and_sweep_clockwise() {
        let c = point(px(20.0), px(20.0));
        assert_eq!(on_circle(c, 10.0, 0.0), point(px(20.0), px(10.0)));
        assert_eq!(on_circle(c, 10.0, 90.0), point(px(30.0), px(20.0)));
        assert_eq!(on_circle(c, 10.0, 180.0), point(px(20.0), px(30.0)));
        assert!((on_circle(c, 10.0, 270.0).x - px(10.0)).abs() < px(0.001));
        for pct in [0.5_f32, 25.0, 50.0, 75.0, 100.0] {
            assert!(sweep_path(c, 6.5, pct * 3.6, px(3.0)).is_some(), "pct={pct}");
        }
    }
}
