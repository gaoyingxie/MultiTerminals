//! Chat composer card, draft tabs, attachments, completion popup and clipboard paste.

use gpui::prelude::*;
use gpui::{
    div, img, px, relative, AnyElement, App, ClickEvent, Context, ElementId, ImageFormat,
    ImageSource, MouseButton, SharedString, WeakEntity, Window,
};
use gpui_component::input::Textarea;
use gpui_component::tooltip::Tooltip;
use gpui_component::{Icon, IconName, Sizable};
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::{h_stack, v_stack, Button, Callout, Tone};

use super::attachment::{ImageAttachment, TextAttachment};
use super::chrome::{composer_picker_chip, label, quote_card, reply_quote_column, row_icon_button, IconColors};
use crate::model::quote::parse_quotes;
use super::{ChatView, ChatViewEvent, ComposerPickerKind};

impl ChatView {
    pub(super) fn render_composer(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, zoom) = (self.theme, self.zoom);
        let (fg, fg_dim, fg_faint) = (theme.fg.to_hsla(), theme.fg_dim.to_hsla(), theme.fg_faint.to_hsla());
        let hover_bg = theme.row_hover.to_hsla();
        let can_send = self.state.can_send();
        let weak = cx.entity().downgrade();
        let textarea = Textarea::new(&self.composer_input)
            .appearance(false)
            .bordered(false)
            .on_paste(move |item, window, cx| handle_clipboard_paste(&weak, item, window, cx));

        let card_max_w = self.chat_width.map(|w| w.min(880.0)).unwrap_or(880.0);
        let mut card = v_stack(4.0 * zoom)
            .w_full().max_w(px(card_max_w))
            .px(px(10.0 * zoom)).pt(px(8.0 * zoom)).pb(px(6.0 * zoom))
            .rounded(px(14.)).bg(theme.surface.to_hsla())
            .border_1().border_color(theme.rule.to_hsla())
            .shadow_sm().relative();

        if self.draft_tabs.len() > 1 {
            card = card.child(self.render_draft_tabs(&theme, cx));
        }
        if !self.state.pending_quotes().is_empty() {
            card = card.child(self.render_pending_quotes(&theme, zoom, cx));
        }
        let images: Vec<ImageAttachment> = self.state.images().to_vec();
        if !images.is_empty() {
            card = card.child(self.render_image_attachments_row(&images, &theme, zoom, cx));
        }
        let text_attachments: Vec<TextAttachment> = self.state.text_attachments().to_vec();
        if !text_attachments.is_empty() {
            card = card.child(self.render_text_attachments_row(&text_attachments, &theme, cx));
        }
        if let Some(reply) = self.state.reply_target().cloned() {
            let weak = cx.entity().downgrade();
            card = card.child(
                div()
                    .flex().flex_row().items_start().gap(px(6.))
                    .px(px(9.)).py(px(5.)).rounded(px(5.))
                    .border_l_2().border_color(theme.accent.to_hsla())
                    .bg(theme.row_active.to_hsla())
                    .child(reply_quote_column(&theme, &reply, fg, 2.))
                    .child(
                        Button::new(theme, "chat-reply-cancel", "×").ghost().xs().on_click(move |_, _, cx| {
                            if let Some(v) = weak.upgrade() {
                                v.update(cx, |this, cx| { this.state.clear_reply_target(); cx.notify(); });
                            }
                        }),
                    ),
            );
        }
        if let Some(selection) = self.state.selection_quote().map(str::to_string) {
            let preview: String = selection.chars().take(120).collect();
            let weak_q = cx.entity().downgrade();
            let weak_c = cx.entity().downgrade();
            card = card.child(
                h_stack(6.)
                    .p(px(6.)).rounded(px(theme.metrics.radius))
                    .border_1().border_color(theme.rule.to_hsla()).bg(theme.canvas.to_hsla())
                    .child(label(theme.type_scale.micro, fg_dim, preview).flex_1().min_w_0())
                    .child(
                        Button::new(theme, "chat-quote-selection", "Quote selection").sm().on_click(move |_, window, cx| {
                            if let Some(v) = weak_q.upgrade() {
                                v.update(cx, |this, cx| {
                                    if this.state.commit_selection_quote_recorded().is_some() {
                                        this.clear_selection(cx);
                                        this.composer_input.update(cx, |input, cx| input.focus(window, cx));
                                        cx.notify();
                                    } else {
                                        cx.notify();
                                    }
                                });
                            }
                        }),
                    )
                    .child(
                        Button::new(theme, "chat-quote-selection-cancel", "×").ghost().xs().on_click(move |_, _, cx| {
                            if let Some(v) = weak_c.upgrade() {
                                v.update(cx, |this, cx| this.clear_selection(cx));
                            }
                        }),
                    ),
            );
        }
        if let Some(completion) = self.state.completion().cloned() {
            card = card.child(self.render_completion_popup(&completion, &theme, zoom, cx));
        }
        if let Some(notice) = self.state.notice().map(str::to_string) {
            card = card.child(label(theme.type_scale.small, theme.danger.to_hsla(), notice));
        }
        if let Some(hint) = self.state.hint_bar().cloned() {
            let mut actions = h_stack(4.);
            if let (Some(btn_label), Some(action_id)) = (hint.action_label, hint.action_id) {
                let weak_a = cx.entity().downgrade();
                actions = actions.child(
                    Button::new(theme, "chat-hint-action", btn_label).primary().xs().on_click(move |_, _, cx| {
                        if let Some(v) = weak_a.upgrade() {
                            let id = action_id.clone();
                            v.update(cx, |_, cx| cx.emit(ChatViewEvent::HintAction { id }));
                        }
                    }),
                );
            }
            let weak_d = cx.entity().downgrade();
            actions = actions.child(
                Button::new(theme, "chat-hint-dismiss", "×").ghost().xs().on_click(move |_, _, cx| {
                    if let Some(v) = weak_d.upgrade() {
                        v.update(cx, |this, cx| {
                            this.state.set_hint_bar(None);
                            cx.emit(ChatViewEvent::HintDismiss);
                            cx.notify();
                        });
                    }
                }),
            );
            card = card.child(Callout::new(theme, Tone::Accent, hint.text).action(actions));
        }

        card = card.child(div().w_full().min_w_0().child(textarea));

        let mut foot_left = h_stack(4.).flex_wrap().child(
            div()
                .id("chat-attach")
                .flex().items_center().justify_center()
                .size(px(26.0 * zoom)).rounded(px(6.)).cursor_pointer()
                .text_color(fg_dim)
                .hover(move |s| s.bg(hover_bg).text_color(fg))
                .tooltip(|window, cx| Tooltip::new("Attach images or text files").build(window, cx))
                .child(Icon::empty().path("icons/paperclip.svg").with_size(px(14.0 * zoom)))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    let Some(picker) = this.attachment_picker.clone() else {
                        this.state.set_notice("This build has no file picker for attachments.");
                        cx.notify();
                        return;
                    };
                    let paths = picker(window, cx);
                    if !paths.is_empty() {
                        this.paste_file_paths(&paths, window, cx);
                    }
                })),
        );
        let controls = self.composer_controls.clone();
        for (id, value, kind) in [
            ("chat-model-picker", controls.model_label, ComposerPickerKind::Model),
            ("chat-thinking-picker", controls.thinking_label, ComposerPickerKind::Thinking),
            ("chat-effort-picker", controls.effort_label, ComposerPickerKind::Effort),
            ("chat-permission-picker", controls.permission_label, ComposerPickerKind::Permission),
        ] {
            if let Some(text) = value {
                foot_left = foot_left.child(composer_picker_chip(id, text, theme, kind, cx));
            }
        }
        foot_left = foot_left.child(row_icon_button(
            "chat-draft-add-foot", Icon::new(IconName::Plus), "New draft",
            IconColors(fg_faint, fg, hover_bg), cx,
            |_, _, _, cx| cx.emit(ChatViewEvent::AddDraft),
        ));

        let send_bg = if can_send { theme.accent } else { theme.row_hover }.to_hsla();
        let send_fg = if can_send { theme.canvas } else { theme.fg_faint }.to_hsla();
        let mut send_btn = div()
            .id("chat-send")
            .flex().items_center().justify_center()
            .size(px(26.0 * zoom)).rounded_full()
            .bg(send_bg).text_color(send_fg)
            .tooltip(|window, cx| Tooltip::new("Send (Enter)").build(window, cx))
            .child(Icon::new(IconName::ArrowUp).with_size(px(14.0 * zoom)));
        if can_send {
            send_btn = send_btn
                .cursor_pointer()
                .hover(|s| s.opacity(0.9))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.submit(window, cx)));
        }
        let foot_right = h_stack(8.)
            .text_size(px(theme.type_scale.micro)).text_color(fg_faint)
            .when(self.state.is_read_only(), |r| r.child("Archived · read-only"))
            .when_some(self.state.context_meter().map(str::to_string), |r, s| r.child(SharedString::from(s)))
            .when_some(self.state.tps(), |r, tps| r.child(SharedString::from(format!("{tps:.0} tps"))))
            .child(send_btn);

        card = card.child(
            h_stack(6.).justify_between().min_h(px(26.0 * zoom)).child(foot_left).child(foot_right),
        );

        v_stack(0.)
            .flex_none().w_full().items_center()
            .px(px(20.0 * zoom)).pt(px(4.0 * zoom)).pb(px(14.0 * zoom))
            .bg(theme.canvas.to_hsla())
            .child(card)
    }

    fn render_pending_quotes(&self, theme: &GraphiteTheme, zoom: f32, cx: &mut Context<Self>) -> AnyElement {
        let (fg, fg_faint, hover_bg) = (theme.fg.to_hsla(), theme.fg_faint.to_hsla(), theme.row_hover.to_hsla());
        let mut stack = v_stack(4.0 * zoom)
            .id("chat-pending-quotes").max_h(px(148.0 * zoom)).overflow_y_scroll();
        for quote in self.state.pending_quotes().to_vec() {
            let id = quote.id;
            let remove = div()
                .id(ElementId::Name(format!("chat-quote-remove-{id}").into()))
                .flex_none().flex().items_center().justify_center()
                .size(px(18.0 * zoom)).rounded(px(4.0 * zoom)).cursor_pointer()
                .text_color(fg_faint)
                .hover(move |s| s.bg(hover_bg).text_color(fg))
                .child(Icon::new(IconName::Close).with_size(px(10.0 * zoom)))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    if this.state.remove_pending_quote(id) {
                        this.composer_input.update(cx, |input, cx| input.focus(window, cx));
                        cx.notify();
                    }
                }))
                .into_any_element();
            stack = stack.child(quote_card(theme, &quote.source, &quote.text, zoom, Some(remove)));
        }
        stack.into_any_element()
    }

    fn render_draft_tabs(&self, theme: &GraphiteTheme, cx: &mut Context<Self>) -> AnyElement {
        let (fg, fg_faint) = (theme.fg.to_hsla(), theme.fg_faint.to_hsla());
        let mut bar = h_stack(4.).flex_wrap();
        for (index, text) in self.draft_tabs.iter().enumerate() {
            let active = index == self.draft_index;
            let close = div()
                .id(ElementId::Name(format!("chat-draft-close-{index}").into()))
                .cursor_pointer().text_color(fg_faint).child("×")
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(ChatViewEvent::CloseDraft(index));
                }));
            bar = bar.child(
                h_stack(4.)
                    .id(ElementId::Name(format!("chat-draft-{index}").into()))
                    .cursor_pointer().px(px(6.)).py(px(2.)).rounded(px(5.))
                    .text_size(px(theme.type_scale.micro))
                    .text_color(if active { fg } else { fg_faint })
                    .when(active, |t| t.bg(theme.row_active.to_hsla()))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(ChatViewEvent::SelectDraft(index))))
                    .child(SharedString::from(draft_tab_label(index, text)))
                    .child(close),
            );
        }
        let weak = cx.entity().downgrade();
        bar.child(
            Button::new(*theme, "chat-draft-add-bar", "+").ghost().xs().on_click(move |_, _, cx| {
                if let Some(v) = weak.upgrade() {
                    v.update(cx, |_, cx| cx.emit(ChatViewEvent::AddDraft));
                }
            }),
        )
        .into_any_element()
    }

    fn render_text_attachments_row(
        &self,
        attachments: &[TextAttachment],
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut row = h_stack(6.).flex_wrap();
        for (index, att) in attachments.iter().enumerate() {
            let mut chip = h_stack(6.)
                .px(px(6.)).py(px(4.)).rounded(px(theme.metrics.radius))
                .border_1().border_color(theme.rule.to_hsla()).bg(theme.canvas.to_hsla());
            if let Some(path) = att.path.as_ref() {
                chip = chip.child(label(theme.type_scale.micro, theme.fg_faint.to_hsla(), path.clone()));
            }
            chip = chip
                .child(label(theme.type_scale.micro, theme.fg.to_hsla(), att.chip_label()))
                .child(
                    div()
                        .id(ElementId::Name(format!("chat-text-remove-{index}").into()))
                        .cursor_pointer().px(px(4.)).text_color(theme.fg_faint.to_hsla()).child("×")
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.remove_text_attachment(index, cx);
                        })),
                );
            row = row.child(chip);
        }
        row.into_any_element()
    }

    fn render_image_attachments_row(
        &mut self,
        attachments: &[ImageAttachment],
        theme: &GraphiteTheme,
        zoom: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut row = h_stack(8.0 * zoom).flex_wrap();
        for (index, att) in attachments.iter().enumerate() {
            let tile = 62.0 * zoom;
            let group = SharedString::from(format!("chat-attachment-{index}"));
            let name = if att.name.is_empty() { att.mime_type().to_string() } else { att.name.clone() };
            let preview_image = att.image.clone();
            let mut chip = div()
                .id(ElementId::Name(format!("chat-image-tile-{index}").into()))
                .group(group.clone()).relative().flex_none()
                .size(px(tile)).rounded(px(8.))
                .border_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla())
                .overflow_hidden().cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.open_image_preview(preview_image.clone(), cx);
                }));
            if let Some(arc) = self.gpui_image(&att.image) {
                chip = chip.child(img(ImageSource::Image(arc)).size_full().object_fit(gpui::ObjectFit::Cover));
            } else {
                chip = chip.child(
                    div().size_full().flex().items_center().justify_center().child(
                        Icon::new(IconName::File).with_size(px(18. * zoom)).text_color(theme.fg_faint.to_hsla()),
                    ),
                );
            }
            chip = chip
                .child(
                    div()
                        .absolute().left(px(0.)).right(px(0.)).bottom(px(0.))
                        .px(px(4.)).pt(px(10.)).pb(px(3.)).bg(theme.scrim.to_hsla())
                        .text_size(px(9.5)).text_color(gpui::white())
                        .overflow_hidden().text_ellipsis().whitespace_nowrap()
                        .opacity(0.0).group_hover(group, |s| s.opacity(1.0))
                        .child(SharedString::from(name)),
                )
                .child(
                    div()
                        .id(ElementId::Name(format!("chat-image-remove-{index}").into()))
                        .absolute().top(px(2.)).right(px(2.))
                        .flex().items_center().justify_center()
                        .size(px(18.0 * zoom)).rounded_full()
                        .bg(theme.scrim.to_hsla()).text_color(gpui::white())
                        .cursor_pointer().hover(|s| s.opacity(0.86))
                        .child(Icon::new(IconName::Close).with_size(px(10.0 * zoom)))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.remove_image(index, cx);
                        })),
                );
            row = row.child(chip);
        }
        row.into_any_element()
    }

    fn render_completion_popup(
        &self,
        completion: &crate::model::session::CompletionState,
        theme: &GraphiteTheme,
        zoom: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let prefix = completion.prefix.as_char();
        let mut list = v_stack(2.)
            .p(px(6.)).rounded(px(theme.metrics.radius))
            .border_1().border_color(theme.rule.to_hsla()).bg(theme.canvas.to_hsla());
        for (index, item) in completion.items.iter().enumerate() {
            let detail = if item.detail.is_empty() { &item.hint } else { &item.detail };
            let mut row = h_stack(6.)
                .id(ElementId::Name(format!("chat-completion-{index}").into()))
                .cursor_pointer().px(px(6.)).py(px(3.)).rounded(px(4.))
                .when(index == completion.index, |r| r.bg(theme.row_active.to_hsla()))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.accept_completion_item(index, window, cx);
                }))
                .child(label(theme.type_scale.small, theme.fg.to_hsla(), format!("{prefix}{}", item.value)));
            if !detail.is_empty() {
                row = row.child(label(theme.type_scale.micro, theme.fg_faint.to_hsla(), detail.clone()));
            }
            list = list.child(row);
        }
        div()
            .id("chat-completion-popup")
            .absolute().left(px(8.0 * zoom)).right(px(8.0 * zoom)).bottom(relative(1.0))
            .max_h(px(280.0)).overflow_y_scroll().occlude()
            .child(list)
            .into_any_element()
    }
}

fn draft_tab_label(index: usize, text: &str) -> String {
    let (body, quotes) = parse_quotes(text);
    let shown = if body.trim().is_empty() {
        quotes.first().map(|q| q.text.as_str()).unwrap_or("")
    } else {
        body.as_str()
    };
    let first = shown.trim().split('\n').next().unwrap_or("").trim();
    if first.is_empty() { format!("Draft {}", index + 1) } else { first.chars().take(18).collect() }
}

fn clipboard_image_meta(format: ImageFormat) -> (&'static str, &'static str) {
    match format {
        ImageFormat::Png => ("clipboard.png", "image/png"),
        ImageFormat::Jpeg => ("clipboard.jpg", "image/jpeg"),
        ImageFormat::Gif => ("clipboard.gif", "image/gif"),
        ImageFormat::Webp => ("clipboard.webp", "image/webp"),
        _ => ("clipboard", "image/unsupported"),
    }
}

fn bmp_clipboard_to_png(bytes: &[u8]) -> Result<Vec<u8>, String> {
    use image::ImageEncoder as _;
    let decoded = image::load_from_memory_with_format(bytes, image::ImageFormat::Bmp)
        .map_err(|e| e.to_string())?
        .to_rgba8();
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(decoded.as_raw(), decoded.width(), decoded.height(), image::ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    Ok(png)
}

pub(super) fn handle_clipboard_paste(
    weak: &WeakEntity<ChatView>,
    item: &gpui::ClipboardItem,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let (mut images, mut paths) = (Vec::new(), Vec::new());
    let (mut handled, mut conversion_failed) = (false, false);
    for entry in &item.entries {
        match entry {
            gpui::ClipboardEntry::Image(image) => {
                handled = true;
                if image.format == ImageFormat::Bmp {
                    match bmp_clipboard_to_png(&image.bytes) {
                        Ok(png) => images.push(("clipboard.png".to_string(), Some("image/png"), png)),
                        Err(_) => conversion_failed = true,
                    }
                } else {
                    let (name, mime) = clipboard_image_meta(image.format);
                    images.push((name.to_string(), Some(mime), image.bytes.clone()));
                }
            }
            gpui::ClipboardEntry::ExternalPaths(ext) => {
                handled = true;
                paths.extend(ext.paths().iter().map(|p| p.to_string_lossy().to_string()));
            }
            _ => {}
        }
    }
    if !handled { return false; }
    let Some(view) = weak.upgrade() else { return true };
    let mut pending_text = None;
    view.update(cx, |this, cx| {
        for (name, hint, bytes) in &images {
            match this.state.attach_image_bytes(name.clone(), *hint, bytes) {
                Ok(()) => this.state.clear_notice(),
                Err(error) => this.state.set_notice(error.message()),
            }
        }
        if conversion_failed {
            this.state.set_notice("Could not convert the clipboard image to PNG.");
        }
        if !paths.is_empty() {
            pending_text = this.handle_pasted_paths(&paths, cx);
        }
        cx.notify();
    });
    if let Some(text) = pending_text {
        let input = view.read_with(cx, |this: &ChatView, _| this.composer_input.clone());
        input.update(cx, |input, cx| input.set_value(text, window, cx));
    }
    true
}

#[cfg(test)]
mod clipboard_bmp_tests {
    use super::bmp_clipboard_to_png;
    use image::ImageEncoder as _;

    #[test]
    fn converts_dib_style_bmp_to_png() {
        let mut bmp = Vec::new();
        let encoder = image::codecs::bmp::BmpEncoder::new(&mut bmp);
        encoder
            .write_image(&[255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255], 2, 2, image::ExtendedColorType::Rgba8)
            .unwrap();
        let png = bmp_clipboard_to_png(&bmp).expect("bmp converts to png");
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        let decoded = image::load_from_memory(&png).expect("png decodes");
        assert_eq!((decoded.width(), decoded.height()), (2, 2));
        assert_eq!(decoded.to_rgba8().get_pixel(0, 0).0, [255, 0, 0, 255]);
    }
}
