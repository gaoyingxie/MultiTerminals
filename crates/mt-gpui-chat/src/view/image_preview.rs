//! Full-screen image preview for chat attachments and message images.

use std::sync::Arc;

use gpui::prelude::*;
use gpui::{div, img, px, relative, AnyElement, Context, Image, ImageSource, MouseButton};
use mt_gpui_theme::gpui_compat::{icon, modal_scrim, KitIconName};
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::IconButton;

use super::ChatView;
use crate::model::types::ChatImage;

impl ChatView {
    /// Open the full-screen image preview for a timeline image.
    pub fn open_image_preview(&mut self, image: ChatImage, cx: &mut Context<Self>) {
        self.image_preview = Some(image);
        cx.notify();
    }

    /// Close the image preview; returns whether it was open.
    pub fn close_image_preview(&mut self, cx: &mut Context<Self>) -> bool {
        if self.image_preview.take().is_some() {
            cx.notify();
            true
        } else {
            false
        }
    }
}

pub(super) fn render_for_view(
    view: &mut ChatView,
    theme: GraphiteTheme,
    cx: &mut Context<ChatView>,
) -> Option<AnyElement> {
    let image = view.image_preview.clone()?;
    let arc = view.gpui_image(&image)?;
    Some(render_overlay(arc, theme, cx))
}

fn render_overlay(arc: Arc<Image>, theme: GraphiteTheme, cx: &mut Context<ChatView>) -> AnyElement {
    let weak = cx.entity().downgrade();
    let close = IconButton::new(theme, "chat-image-preview-close", icon(KitIconName::X, 15.0))
        .secondary()
        .size(32.0)
        .tooltip("Close")
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            if let Some(view) = weak.upgrade() {
                view.update(cx, |this, cx| { this.close_image_preview(cx); });
            }
        });

    modal_scrim(&theme)
        .id("chat-image-preview")
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.close_image_preview(cx);
            }),
        )
        .child(
            div()
                .id("chat-image-preview-image")
                .flex().items_center().justify_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    img(ImageSource::Image(arc))
                        .max_w(relative(0.88))
                        .max_h(relative(0.88))
                        .rounded(px(10.))
                        .bg(theme.surface.to_hsla()),
                ),
        )
        .child(div().absolute().top(px(18.)).right(px(20.)).child(close))
        .into_any_element()
}
