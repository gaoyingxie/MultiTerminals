//! Modal dialog and floating popover chrome built on `mt_gpui_theme::gpui_compat`.

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, App, ClickEvent, ElementId, FontWeight, IntoElement, MouseButton,
    RenderOnce, SharedString, Window,
};
use mt_gpui_theme::gpui_compat::{
    floating_overlay, icon, modal_scrim, FloatingOverlaySpec, KitIconName,
};
use mt_gpui_theme::GraphiteTheme;

use crate::button::{ClickHandler, IconButton};
use crate::card::{h_stack, v_stack, Hairline};

/// Unified Graphite modal dialog: centered scrim, header (title + optional
/// subtitle + optional close button), body slot, and right-aligned footer bar.
#[derive(IntoElement)]
pub struct ModalShell {
    theme: GraphiteTheme,
    id: ElementId,
    title: SharedString,
    subtitle: Option<SharedString>,
    width: f32,
    max_height: Option<f32>,
    body: Option<AnyElement>,
    footer_actions: Vec<AnyElement>,
    on_close: Option<ClickHandler>,
    close_on_backdrop: bool,
}

impl ModalShell {
    pub fn new(
        theme: GraphiteTheme,
        id: impl Into<ElementId>,
        title: impl Into<SharedString>,
    ) -> Self {
        Self {
            theme,
            id: id.into(),
            title: title.into(),
            subtitle: None,
            width: 460.0,
            max_height: None,
            body: None,
            footer_actions: Vec::new(),
            on_close: None,
            close_on_backdrop: true,
        }
    }

    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn width(mut self, width_px: f32) -> Self {
        self.width = width_px.max(280.0);
        self
    }

    pub fn max_height(mut self, max_height_px: f32) -> Self {
        self.max_height = Some(max_height_px.max(180.0));
        self
    }

    pub fn body(mut self, body: impl IntoElement) -> Self {
        self.body = Some(body.into_any_element());
        self
    }

    pub fn footer_action(mut self, action: impl IntoElement) -> Self {
        self.footer_actions.push(action.into_any_element());
        self
    }

    pub fn footer_actions(mut self, actions: impl IntoIterator<Item = AnyElement>) -> Self {
        self.footer_actions.extend(actions);
        self
    }

    pub fn on_close(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_close = Some(Rc::new(handler));
        self
    }

    pub fn close_on_backdrop(mut self, close: bool) -> Self {
        self.close_on_backdrop = close;
        self
    }
}

impl RenderOnce for ModalShell {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut title_block = v_stack(2.).flex_1().min_w_0().child(
            div()
                .text_size(px(self.theme.type_scale.dialog_title))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(self.theme.fg.to_hsla())
                .child(self.title),
        );
        if let Some(sub) = self.subtitle {
            title_block = title_block.child(
                div()
                    .text_size(px(self.theme.type_scale.small))
                    .text_color(self.theme.fg_faint.to_hsla())
                    .child(sub),
            );
        }

        let mut header = h_stack(10.)
            .flex_none()
            .justify_between()
            .px(px(16.))
            .py(px(12.))
            .child(title_block);
        if let Some(on_close) = self.on_close.clone() {
            let close_id = SharedString::from(format!("{:?}-close", self.id));
            header = header.child(
                IconButton::new(self.theme, close_id, icon(KitIconName::X, 13.0))
                    .tooltip("Close")
                    .on_click(move |ev, window, cx| on_close(ev, window, cx)),
            );
        }

        let mut card = div()
            .id(self.id)
            .w(px(self.width))
            .max_w(px(self.width))
            .flex()
            .flex_col()
            .rounded(px(self.theme.metrics.radius_lg))
            .bg(self.theme.surface.to_hsla())
            .border_1()
            .border_color(self.theme.rule_strong.to_hsla())
            .shadow(self.theme.shadow.to_box_shadows())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(Hairline::new(self.theme));

        if let Some(max_h) = self.max_height {
            card = card.max_h(px(max_h));
        }

        if let Some(body) = self.body {
            card = card.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .px(px(16.))
                    .py(px(16.))
                    .child(body),
            );
        }

        if !self.footer_actions.is_empty() {
            card = card.child(Hairline::new(self.theme)).child(
                h_stack(8.)
                    .flex_none()
                    .justify_end()
                    .px(px(16.))
                    .py(px(12.))
                    .children(self.footer_actions),
            );
        }

        let mut scrim = modal_scrim(&self.theme).p(px(16.)).child(card);
        if self.close_on_backdrop {
            if let Some(on_close) = self.on_close {
                scrim = scrim.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    on_close(&ClickEvent::default(), window, cx);
                });
            }
        }
        scrim
    }
}

/// Floating popover shell with an optional fixed header, scrollable body and
/// optional footer. Call `.into_floating(spec)` to anchor it as a deferred overlay.
#[derive(IntoElement)]
pub struct PopoverShell {
    theme: GraphiteTheme,
    body_id: ElementId,
    title: Option<SharedString>,
    header_right: Option<AnyElement>,
    width: f32,
    max_body_height: f32,
    body: Option<AnyElement>,
    footer: Option<AnyElement>,
}

impl PopoverShell {
    pub fn new(theme: GraphiteTheme, body_id: impl Into<ElementId>) -> Self {
        Self {
            theme,
            body_id: body_id.into(),
            title: None,
            header_right: None,
            width: 300.0,
            max_body_height: 320.0,
            body: None,
            footer: None,
        }
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn header_right(mut self, right: impl IntoElement) -> Self {
        self.header_right = Some(right.into_any_element());
        self
    }

    pub fn width(mut self, width_px: f32) -> Self {
        self.width = width_px.max(180.0);
        self
    }

    pub fn max_body_height(mut self, height_px: f32) -> Self {
        self.max_body_height = height_px.max(96.0);
        self
    }

    pub fn body(mut self, body: impl IntoElement) -> Self {
        self.body = Some(body.into_any_element());
        self
    }

    pub fn footer(mut self, footer: impl IntoElement) -> Self {
        self.footer = Some(footer.into_any_element());
        self
    }

    /// Wrap this popover in a deferred anchored GPUI overlay.
    pub fn into_floating(self, spec: FloatingOverlaySpec) -> AnyElement {
        floating_overlay(spec, self)
    }
}

impl RenderOnce for PopoverShell {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut root = div()
            .w(px(self.width))
            .flex()
            .flex_col()
            .rounded(px(self.theme.metrics.radius_lg))
            .bg(self.theme.surface.to_hsla())
            .border_1()
            .border_color(self.theme.rule_strong.to_hsla())
            .shadow(self.theme.shadow_sm.to_box_shadows())
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        if self.title.is_some() || self.header_right.is_some() {
            let mut head = h_stack(8.)
                .flex_none()
                .justify_between()
                .px(px(12.))
                .py(px(8.));
            if let Some(title) = self.title {
                head = head.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(self.theme.type_scale.small))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(self.theme.fg.to_hsla())
                        .child(title),
                );
            }
            if let Some(right) = self.header_right {
                head = head.child(div().flex_none().child(right));
            }
            root = root.child(head).child(Hairline::new(self.theme));
        }

        if let Some(body) = self.body {
            root = root.child(
                div()
                    .id(self.body_id)
                    .max_h(px(self.max_body_height))
                    .overflow_y_scroll()
                    .p(px(8.))
                    .child(body),
            );
        }

        if let Some(footer) = self.footer {
            root = root
                .child(Hairline::new(self.theme))
                .child(div().flex_none().px(px(12.)).py(px(8.)).child(footer));
        }

        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::button::Button;

    #[test]
    fn modal_and_popover_shells_clamp_sizes_and_build() {
        for theme in [GraphiteTheme::dark(), GraphiteTheme::light()] {
            let modal = ModalShell::new(theme, "demo-modal", "Create Group")
                .subtitle("Pick a name and members")
                .width(120.0)
                .max_height(80.0)
                .body(div())
                .footer_action(Button::new(theme, "cancel", "Cancel").ghost())
                .footer_action(Button::new(theme, "ok", "Create").primary());
            assert_eq!(modal.width, 280.0);
            assert_eq!(modal.max_height, Some(180.0));
            assert_eq!(modal.footer_actions.len(), 2);

            let popover = PopoverShell::new(theme, "demo-popover")
                .title("Filter")
                .width(90.0)
                .max_body_height(20.0)
                .body(div());
            assert_eq!(popover.width, 180.0);
            assert_eq!(popover.max_body_height, 96.0);
            let _floating = popover.into_floating(FloatingOverlaySpec::at(10.0, 20.0));
        }
    }
}
