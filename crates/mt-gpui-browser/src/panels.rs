//! Pure GPUI console drawer, start card, and WebView2 fallback/recovery cards.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, FontWeight, SharedString};
use mt_gpui_theme::gpui_compat::{colored_icon, KitIconName as IconName};
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY};
use mt_gpui_ui::{h_stack, v_stack, Button, ButtonKind, ButtonSize, IconButton};

use crate::model::{BrowserFallback, ConsoleEntry, ConsoleLevel, QUICK_LOCAL_URLS};
use crate::view::BrowserView;

const CONSOLE_DRAWER_HEIGHT: f32 = 176.0;
const CONSOLE_VISIBLE_LIMIT: usize = 80;

pub(crate) fn render_console_drawer(
    view: &BrowserView,
    graph: &'static GraphiteTheme,
    cx: &mut Context<BrowserView>,
) -> AnyElement {
    let entries = view.state().console_entries();
    let total = entries.len();
    let errors = view.state().total_errors();
    let weak_clear = cx.weak_entity();
    let weak_close = cx.weak_entity();

    let rows: Vec<AnyElement> = entries
        .iter().rev().take(CONSOLE_VISIBLE_LIMIT)
        .map(|entry| render_console_row(graph, entry))
        .collect();

    let body: AnyElement = if rows.is_empty() {
        div()
            .flex_1().min_h_0().flex().items_center().justify_center()
            .text_size(px(11.5)).text_color(graph.fg_faint.to_hsla())
            .child("No console messages captured yet.")
            .into_any_element()
    } else {
        div()
            .id("browser-console-scroll")
            .flex_1().min_h_0().overflow_y_scroll().px(px(8.)).py(px(4.))
            .flex().flex_col().gap(px(2.))
            .children(rows)
            .into_any_element()
    };

    v_stack(0.)
        .flex_none().h(px(CONSOLE_DRAWER_HEIGHT)).bg(graph.surface.to_hsla())
        .border_b_1().border_color(graph.rule_strong.to_hsla())
        .child(
            h_stack(8.)
                .flex_none().h(px(28.)).px(px(10.)).justify_between()
                .border_b_1().border_color(graph.rule.to_hsla())
                .child(
                    h_stack(8.)
                        .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(graph.fg.to_hsla()).child("Console"))
                        .child(div().text_size(px(11.)).text_color(graph.fg_faint.to_hsla()).child(format!("{total} entries · {errors} errors"))),
                )
                .child(
                    h_stack(4.)
                        .child(
                            Button::new(*graph, "browser-console-clear", "Clear")
                                .kind(ButtonKind::Ghost).size(ButtonSize::Xs).disabled(total == 0)
                                .on_click(move |_: &ClickEvent, _w, cx| {
                                    if let Some(e) = weak_clear.upgrade() { e.update(cx, |this, cx| this.clear_console(cx)); }
                                }),
                        )
                        .child(
                            IconButton::new(*graph, "browser-console-close", colored_icon(IconName::X, 13., graph.fg_dim.to_hsla()))
                                .size(22.).tooltip("Hide console")
                                .on_click(move |_: &ClickEvent, _w, cx| {
                                    if let Some(e) = weak_close.upgrade() { e.update(cx, |this, cx| this.toggle_console(cx)); }
                                }),
                        ),
                ),
        )
        .child(body)
        .into_any_element()
}

fn render_console_row(graph: &'static GraphiteTheme, entry: &ConsoleEntry) -> AnyElement {
    let (badge_color, text_color) = match entry.level {
        ConsoleLevel::Error => (graph.danger.to_hsla(), graph.danger.to_hsla()),
        ConsoleLevel::Warn => (graph.warn.to_hsla(), graph.fg.to_hsla()),
        ConsoleLevel::Info => (graph.accent.to_hsla(), graph.fg.to_hsla()),
        ConsoleLevel::Log => (graph.fg_faint.to_hsla(), graph.fg_dim.to_hsla()),
    };
    let location = match (&entry.source, entry.line) {
        (Some(src), Some(line)) => Some(format!("{src}:{line}")),
        (Some(src), None) => Some(src.clone()),
        _ => None,
    };
    // Stored `text` is already capped at ingestion; preview only the leading
    // characters needed by the truncated single-line drawer row each frame.
    let preview = crate::cdp_protocol::truncate_chars(&entry.text, 512);

    h_stack(8.)
        .w_full().min_w_0().py(px(2.)).px(px(4.)).rounded(px(3.))
        .font_family(MONO_FONT_FAMILY).text_size(px(11.))
        .child(div().flex_none().w(px(30.)).font_weight(FontWeight::SEMIBOLD).text_color(badge_color).child(entry.level.label()))
        .child(div().flex_1().min_w_0().text_color(text_color).truncate().child(preview))
        .when_some(location, |el, loc| {
            el.child(div().flex_none().max_w(px(240.)).text_color(graph.fg_faint.to_hsla()).truncate().child(loc))
        })
        .into_any_element()
}

pub(crate) fn render_start_card(
    graph: &'static GraphiteTheme,
    cx: &mut Context<BrowserView>,
) -> AnyElement {
    let chips: Vec<AnyElement> = QUICK_LOCAL_URLS
        .iter().enumerate()
        .map(|(idx, &url)| {
            let weak = cx.weak_entity();
            Button::new(*graph, SharedString::from(format!("browser-quick-{idx}")), url)
                .kind(ButtonKind::Secondary).size(ButtonSize::Sm)
                .on_click(move |_: &ClickEvent, window, cx| {
                    if let Some(e) = weak.upgrade() { e.update(cx, |this, cx| this.navigate_input(window, cx, url)); }
                })
                .into_any_element()
        })
        .collect();

    v_stack(12.)
        .flex_1().min_h_0().items_center().justify_center().p(px(24.)).bg(graph.canvas.to_hsla())
        .child(colored_icon(IconName::Globe, 28., graph.fg_faint.to_hsla()))
        .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(graph.fg.to_hsla()).child("Local Browser"))
        .child(
            div().max_w(px(460.)).text_size(px(12.)).text_color(graph.fg_dim.to_hsla())
                .child("Enter an http:// or https:// URL above, or open a local dev server:"),
        )
        .child(h_stack(8.).children(chips))
        .into_any_element()
}

pub(crate) fn render_fallback_card(
    graph: &'static GraphiteTheme,
    fallback: &BrowserFallback,
    current_url: Option<String>,
    cx: &mut Context<BrowserView>,
) -> AnyElement {
    let (heading, detail, retry_label) = match fallback {
        BrowserFallback::RuntimeUnavailable(msg) => ("WebView2 Runtime unavailable", msg.clone(), "Retry"),
        BrowserFallback::ProcessCrashed(reason) => ("Browser renderer crashed", reason.clone(), "Reload"),
    };
    let (w_retry, w_copy, w_open, w_close) = (cx.weak_entity(), cx.weak_entity(), cx.weak_entity(), cx.weak_entity());
    let has_url = current_url.is_some();

    v_stack(12.)
        .flex_1().min_h_0().items_center().justify_center().p(px(24.)).bg(graph.canvas.to_hsla())
        .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(graph.fg.to_hsla()).child(heading))
        .when_some(current_url, |el, url| {
            el.child(
                div()
                    .max_w(px(560.)).px(px(10.)).py(px(4.)).rounded(px(graph.metrics.radius))
                    .bg(graph.surface.to_hsla()).border_1().border_color(graph.rule.to_hsla())
                    .font_family(MONO_FONT_FAMILY).text_size(px(11.5)).text_color(graph.fg_dim.to_hsla())
                    .truncate().child(url),
            )
        })
        .child(div().max_w(px(560.)).text_size(px(12.)).text_color(graph.fg_faint.to_hsla()).child(detail))
        .child(
            h_stack(8.)
                .child(
                    Button::new(*graph, "browser-fallback-retry", retry_label)
                        .kind(ButtonKind::Primary).size(ButtonSize::Sm)
                        .on_click(move |_: &ClickEvent, window, cx| {
                            if let Some(e) = w_retry.upgrade() { e.update(cx, |this, cx| this.reload(window, cx)); }
                        }),
                )
                .when(has_url, |el| {
                    el.child(
                        Button::new(*graph, "browser-fallback-copy", "Copy URL")
                            .kind(ButtonKind::Secondary).size(ButtonSize::Sm)
                            .on_click(move |_: &ClickEvent, _w, cx| {
                                if let Some(e) = w_copy.upgrade() { e.update(cx, |this, cx| this.copy_current_url(cx)); }
                            }),
                    )
                    .child(
                        Button::new(*graph, "browser-fallback-open", "Open in Browser")
                            .kind(ButtonKind::Secondary).size(ButtonSize::Sm)
                            .on_click(move |_: &ClickEvent, _w, cx| {
                                if let Some(e) = w_open.upgrade() { e.update(cx, |this, _| this.open_in_system_browser()); }
                            }),
                    )
                })
                .child(
                    Button::new(*graph, "browser-fallback-close", "Close")
                        .kind(ButtonKind::Ghost).size(ButtonSize::Sm)
                        .on_click(move |_: &ClickEvent, window, cx| {
                            if let Some(e) = w_close.upgrade() { e.update(cx, |this, cx| this.close_window(window, cx)); }
                        }),
                ),
        )
        .into_any_element()
}
