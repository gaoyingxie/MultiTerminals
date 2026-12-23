//! Pure GPUI title bar, navigation toolbar, and URL error banner rendering.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, FontWeight, Window};
use mt_gpui_theme::gpui_compat::{
    colored_icon, title_bar_chrome, tooltip_builder, Input, KitIconName as IconName, Sizable,
};
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::{h_stack, Button, ButtonKind, ButtonSize, IconButton};

use crate::view::BrowserView;

pub(crate) fn design_button_tooltip(can_design: bool, design_mode: bool) -> &'static str {
    if !can_design {
        "Navigate to a page first"
    } else if design_mode {
        "Exit Design Mode (Esc)"
    } else {
        "Design Mode — pick an element to send to Chat"
    }
}

pub(crate) fn console_button_tooltip(error_count: usize) -> String {
    if error_count == 1 {
        "Console (1 error)".to_string()
    } else {
        format!("Console ({error_count} errors)")
    }
}

pub(crate) fn render_title_bar(view: &BrowserView, graph: &'static GraphiteTheme) -> AnyElement {
    let title = view.state().title().to_string();
    let loading = view.state().is_loading();
    title_bar_chrome(graph, 32.)
        .child(
            h_stack(6.)
                .flex_1()
                .min_w_0()
                .child(colored_icon(IconName::Globe, 13., graph.fg_dim.to_hsla()))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(graph.fg.to_hsla())
                        .truncate()
                        .child(title),
                )
                .when(loading, |el| {
                    el.child(div().text_size(px(11.)).text_color(graph.fg_faint.to_hsla()).child("Loading…"))
                }),
        )
        .into_any_element()
}

pub(crate) fn render_toolbar(
    view: &BrowserView,
    graph: &'static GraphiteTheme,
    cx: &mut Context<BrowserView>,
) -> AnyElement {
    let state = view.state();
    let has_url = state.current_url().is_some();
    let console_open = state.console_open();
    let design_mode = state.design_mode();
    let can_design = view.can_use_design_mode();
    let unread_errors = state.unread_errors();
    let badge_count = if unread_errors > 0 { unread_errors } else { state.total_errors() };

    let nav_btn = |id: &'static str,
                   icon: IconName,
                   tip: &'static str,
                   disabled: bool,
                   handler: fn(&mut BrowserView, &mut Window, &mut Context<BrowserView>)| {
        let weak = cx.weak_entity();
        IconButton::new(*graph, id, colored_icon(icon, 14., graph.fg_dim.to_hsla()))
            .size(26.)
            .tooltip(tip)
            .disabled(disabled)
            .on_click(move |_: &ClickEvent, window, cx| {
                if let Some(entity) = weak.upgrade() {
                    entity.update(cx, |this, cx| handler(this, window, cx));
                }
            })
    };

    let console_button = {
        let weak = cx.weak_entity();
        let has_errors = badge_count > 0;
        let icon_color = if has_errors {
            graph.danger.to_hsla()
        } else if console_open {
            graph.fg.to_hsla()
        } else {
            graph.fg_dim.to_hsla()
        };
        let bg = if console_open {
            graph.row_active.to_hsla()
        } else if unread_errors > 0 {
            graph.danger_wash.to_hsla()
        } else {
            gpui::transparent_black()
        };
        let border = if has_errors {
            graph.danger.to_hsla().opacity(0.35)
        } else if console_open {
            graph.rule_strong.to_hsla()
        } else {
            gpui::transparent_black()
        };

        div()
            .id("browser-console-toggle")
            .flex_none().flex().flex_row().items_center().gap(px(5.)).h(px(26.)).px(px(7.))
            .rounded(px(graph.metrics.radius)).bg(bg).border_1().border_color(border)
            .cursor_pointer()
            .hover(move |s| s.bg(graph.row_hover.to_hsla()))
            .tooltip(tooltip_builder(console_button_tooltip(badge_count)))
            .on_click(move |_: &ClickEvent, _window, cx| {
                if let Some(entity) = weak.upgrade() {
                    entity.update(cx, |this, cx| this.toggle_console(cx));
                }
            })
            .child(colored_icon(IconName::SquareTerminal, 13.5, icon_color))
            .when(has_errors, |el| {
                el.child(
                    div()
                        .px(px(4.)).rounded(px(99.)).bg(graph.danger.to_hsla())
                        .text_color(gpui::white()).text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD)
                        .child(badge_count.to_string()),
                )
            })
    };

    let design_button = {
        let weak = cx.weak_entity();
        let fg = if design_mode {
            graph.accent.to_hsla()
        } else if can_design {
            graph.fg_dim.to_hsla()
        } else {
            graph.fg_faint.to_hsla().opacity(0.5)
        };
        let bg = if design_mode {
            graph.accent.with_alpha(0.16).to_hsla()
        } else {
            gpui::transparent_black()
        };
        let border = if design_mode {
            graph.accent.with_alpha(0.55).to_hsla()
        } else {
            gpui::transparent_black()
        };

        div()
            .id("browser-design-mode-toggle")
            .flex_none().flex().flex_row().items_center().gap(px(5.)).h(px(26.)).px(px(8.))
            .rounded(px(graph.metrics.radius)).bg(bg).border_1().border_color(border)
            .text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(fg)
            .tooltip(tooltip_builder(design_button_tooltip(can_design, design_mode)))
            .when(can_design, |el| {
                el.cursor_pointer()
                    .hover(move |s| {
                        s.bg(if design_mode {
                            graph.accent.with_alpha(0.22).to_hsla()
                        } else {
                            graph.row_hover.to_hsla()
                        })
                    })
                    .on_click(move |_: &ClickEvent, _window, cx| {
                        if let Some(entity) = weak.upgrade() {
                            entity.update(cx, |this, cx| this.toggle_design_mode(cx));
                        }
                    })
            })
            .child(colored_icon(IconName::Sparkles, 13., fg))
            .child("Design")
    };

    let address_field = div()
        .flex_1().min_w_0().h(px(28.)).px(px(8.)).flex().items_center()
        .rounded(px(graph.metrics.radius)).bg(graph.canvas.to_hsla())
        .border_1().border_color(graph.rule_strong.to_hsla())
        .child(
            div().flex_1().min_w_0().child(
                Input::new(view.address_input())
                    .small().appearance(false).bordered(false)
                    .text_size(px(12.5)).text_color(graph.fg.to_hsla()),
            ),
        );

    h_stack(6.)
        .flex_none().h(px(38.)).px(px(8.)).bg(graph.surface.to_hsla())
        .border_b_1().border_color(graph.rule.to_hsla())
        .child(nav_btn("browser-back", IconName::ArrowLeft, "Back", !state.can_go_back(), BrowserView::go_back))
        .child(nav_btn("browser-forward", IconName::ArrowRight, "Forward", !state.can_go_forward(), BrowserView::go_forward))
        .child(nav_btn("browser-reload", IconName::RotateCw, "Reload", !has_url, BrowserView::reload))
        .child(address_field)
        .child(design_button)
        .child(console_button)
        .child(nav_btn("browser-open-external", IconName::ExternalLink, "Open in system browser", !has_url, |this, _, _| this.open_in_system_browser()))
        .into_any_element()
}

pub(crate) fn render_url_error_banner(
    graph: &'static GraphiteTheme,
    message: String,
    cx: &mut Context<BrowserView>,
) -> AnyElement {
    let weak = cx.weak_entity();
    h_stack(8.)
        .flex_none().px(px(10.)).py(px(5.))
        .bg(graph.danger.with_alpha(0.14).to_hsla())
        .border_b_1().border_color(graph.danger.with_alpha(0.35).to_hsla())
        .child(
            div().flex_1().min_w_0().text_size(px(11.5)).text_color(graph.danger.to_hsla()).truncate().child(message),
        )
        .child(
            Button::new(*graph, "browser-url-error-dismiss", "Dismiss")
                .kind(ButtonKind::Ghost).size(ButtonSize::Xs)
                .on_click(move |_: &ClickEvent, _window, cx| {
                    if let Some(entity) = weak.upgrade() {
                        entity.update(cx, |this, cx| this.dismiss_url_error(cx));
                    }
                }),
        )
        .into_any_element()
}


pub(crate) fn render_design_mode_banner(
    view: &BrowserView,
    graph: &'static GraphiteTheme,
    cx: &mut Context<BrowserView>,
) -> AnyElement {
    let active = view.state().design_mode();
    let feedback = view.state().design_feedback().cloned();
    let weak_exit = cx.weak_entity();
    let weak_dismiss = cx.weak_entity();

    let (text, is_error) = match &feedback {
        Some(fb) => (fb.message.clone(), !fb.ok),
        None => (
            "Design Mode active — hover an element and click to send its screenshot & context to Chat (Esc to exit)."
                .to_string(),
            false,
        ),
    };

    let accent = if is_error {
        graph.danger
    } else {
        graph.accent
    };

    h_stack(8.)
        .flex_none().px(px(10.)).py(px(5.))
        .bg(accent.with_alpha(0.12).to_hsla())
        .border_b_1().border_color(accent.with_alpha(0.32).to_hsla())
        .child(colored_icon(
            if is_error { IconName::TriangleAlert } else { IconName::Sparkles },
            13.,
            accent.to_hsla(),
        ))
        .child(
            div()
                .flex_1().min_w_0().text_size(px(11.5))
                .text_color(if is_error { graph.danger.to_hsla() } else { graph.fg.to_hsla() })
                .truncate()
                .child(text),
        )
        .when(active, |el| {
            el.child(
                Button::new(*graph, "browser-design-mode-exit", "Exit Design Mode")
                    .kind(ButtonKind::Ghost).size(ButtonSize::Xs)
                    .on_click(move |_: &ClickEvent, _window, cx| {
                        if let Some(entity) = weak_exit.upgrade() {
                            entity.update(cx, |this, cx| this.exit_design_mode(cx));
                        }
                    }),
            )
        })
        .when(feedback.is_some(), |el| {
            el.child(
                Button::new(*graph, "browser-design-feedback-dismiss", "Dismiss")
                    .kind(ButtonKind::Ghost).size(ButtonSize::Xs)
                    .on_click(move |_: &ClickEvent, _window, cx| {
                        if let Some(entity) = weak_dismiss.upgrade() {
                            entity.update(cx, |this, cx| this.dismiss_design_feedback(cx));
                        }
                    }),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_tooltips_cover_disabled_active_and_error_counts() {
        assert_eq!(design_button_tooltip(false, false), "Navigate to a page first");
        assert_eq!(design_button_tooltip(false, true), "Navigate to a page first");
        assert_eq!(design_button_tooltip(true, true), "Exit Design Mode (Esc)");
        assert!(design_button_tooltip(true, false).contains("Design Mode"));

        assert_eq!(console_button_tooltip(0), "Console (0 errors)");
        assert_eq!(console_button_tooltip(1), "Console (1 error)");
        assert_eq!(console_button_tooltip(4), "Console (4 errors)");
    }
}
