//! Full-window image preview lightbox for chat attachments and message images.

use std::io::Cursor;

use gpui::prelude::*;
use gpui::{div, img, px, AnyElement, Context, Image, ImageSource, MouseButton, ObjectFit, Pixels, Size};
use image::ImageDecoder;
use mt_gpui_theme::gpui_compat::{floating_overlay, icon, modal_scrim, FloatingOverlaySpec, KitIconName};
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::IconButton;

use super::ChatView;
use crate::model::types::ChatImage;

const VIEWPORT_MARGIN: f32 = 24.0;
const IMAGE_TOP_INSET: f32 = 64.0; // 20px close offset + 32px button + 12px gap

impl ChatView {
    /// Open the full-screen image preview for a timeline image.
    pub fn open_image_preview(&mut self, image: ChatImage, cx: &mut Context<Self>) {
        self.image_preview = Some(image);
        cx.notify();
    }

    /// Close the image preview; returns whether it was open.
    pub fn close_image_preview(&mut self, cx: &mut Context<Self>) -> bool {
        let was_open = self.image_preview.take().is_some();
        if was_open { cx.notify(); }
        was_open
    }
}

pub(super) fn render_for_view(
    view: &mut ChatView, viewport: Size<Pixels>, theme: GraphiteTheme, cx: &mut Context<ChatView>,
) -> Option<AnyElement> {
    let image = view.image_preview.clone()?;
    let arc = view.gpui_image(&image)?;
    let weak = cx.entity().downgrade();
    let close = IconButton::new(theme, "chat-image-preview-close", icon(KitIconName::X, 15.0))
        .secondary().size(32.0).tooltip("Close")
        .on_click(move |_, _, cx| {
            cx.stop_propagation(); let _ = weak.update(cx, |this, cx| this.close_image_preview(cx));
        });

    let (vw, vh) = (viewport.width.as_f32(), viewport.height.as_f32());
    let (nat_w, nat_h) = intrinsic_image_size(&arc).unwrap_or((0.0, 0.0));
    let (fit_w, fit_h) = fit_image_size(nat_w, nat_h, vw, vh);

    // Deferred window-anchored scrim covers the whole window above sidebars, escaping clipping.
    let scrim = modal_scrim(&theme)
        .id("chat-image-preview")
        .w(px(vw.max(0.0))).h(px(vh.max(0.0)))
        .pt(px(IMAGE_TOP_INSET)).px(px(VIEWPORT_MARGIN)).pb(px(VIEWPORT_MARGIN))
        .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| {
            cx.stop_propagation(); this.close_image_preview(cx);
        }))
        .child(
            div().id("chat-image-preview-image")
                .w(px(fit_w)).h(px(fit_h)).flex_none().min_w_0().min_h_0().max_w_full().max_h_full()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(img(ImageSource::Image(arc)).size_full().object_fit(ObjectFit::Contain)
                    .rounded(px(10.)).bg(theme.surface.to_hsla())),
        )
        .child(div().absolute().top(px(20.)).right(px(VIEWPORT_MARGIN)).child(close));
    Some(floating_overlay(FloatingOverlaySpec::at(0.0, 0.0).window_margin(0.0).priority(10), scrim))
}

/// Largest aspect-preserving size within the lightbox safe box; never upscales small images.
fn fit_image_size(nat_w: f32, nat_h: f32, view_w: f32, view_h: f32) -> (f32, f32) {
    let clean = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
    let aw = (clean(view_w) - 2.0 * VIEWPORT_MARGIN).max(0.0);
    let ah = (clean(view_h) - IMAGE_TOP_INSET - VIEWPORT_MARGIN).max(0.0);
    if ![nat_w, nat_h, aw, ah].iter().all(|v| v.is_finite() && *v > 0.0) { return (0.0, 0.0); }
    let scale = (aw / nat_w).min(ah / nat_h).min(1.0);
    ((nat_w * scale).min(aw), (nat_h * scale).min(ah))
}

fn intrinsic_image_size(image: &Image) -> Option<(f32, f32)> {
    let mut dec = image::ImageReader::new(Cursor::new(&image.bytes)).with_guessed_format().ok()?.into_decoder().ok()?;
    let (w, h) = dec.dimensions();
    let swap = dec.orientation().ok().is_some_and(|o| (5..=8).contains(&o.to_exif()));
    let (w, h) = if swap { (h, w) } else { (w, h) };
    (w > 0 && h > 0).then(|| (w as f32, h as f32))
}

#[cfg(test)]
#[path = "image_preview_tests.rs"]
mod image_preview_tests;
