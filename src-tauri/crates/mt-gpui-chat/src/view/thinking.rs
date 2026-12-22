//! The collapsible reasoning ("Thinking") card.
//!
//! Full-width left-aligned header row (chevron, title, length/streaming meta,
//! Hide/Show hint) with the expanded body hanging off a thin left rule.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, ElementId, Entity, FontWeight, Window};
use gpui_component::text::TextViewState;
use gpui_component::{Icon, IconName, Sizable};
use mt_gpui_ui::{h_stack, v_stack, EllipsisLine};

use super::chrome::label;
use super::selection_model::escape_plain_markdown;
use super::{ChatView, TimelineItem};

const KILO: usize = 1000;

impl ChatView {
    /// Render the reasoning row: header plus, when open, the thought body.
    pub(crate) fn render_thinking_card(
        &mut self,
        ix: usize,
        item: &TimelineItem,
        primary_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (AnyElement, Option<Entity<TextViewState>>) {
        let (theme, zoom) = (self.theme, self.zoom);
        let open = self.state.reasoning_open(primary_index);
        let meta = if item.is_streaming() {
            "streaming…".to_string()
        } else {
            length_label(item.text.trim().chars().count())
        };
        let (hover_bg, faint) = (theme.row_hover.to_hsla(), theme.fg_faint.to_hsla());

        let header = h_stack(6.0 * zoom)
            .id(ElementId::Name(format!("chat-thinking-toggle-{ix}").into()))
            .w_full().min_w_0().px(px(6.0 * zoom)).py(px(4.0 * zoom)).rounded(px(5.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.state.toggle_reasoning(primary_index);
                cx.notify();
            }))
            .child(
                Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                    .with_size(px(12.))
                    .text_color(faint),
            )
            .child(
                label(theme.type_scale.small, theme.fg_dim.to_hsla(), "Thinking")
                    .flex_none()
                    .font_weight(FontWeight::MEDIUM),
            )
            .child(div().flex_1().min_w_0().child(EllipsisLine::new(meta, theme.type_scale.micro, faint)))
            .child(label(theme.type_scale.micro, faint, if open { "Hide" } else { "Show" }).flex_none());

        let mut card = v_stack(2.0 * zoom).w_full().min_w_0().child(header);
        let mut entity = None;
        if open {
            let source = escape_plain_markdown(&item.text);
            let (text_entity, element) =
                self.render_text_view_part(ix, 0, &source, false, item, None, &[], window, cx);
            entity = Some(text_entity);
            card = card.child(
                div()
                    .ml(px(6.0 * zoom)).pl(px(10.0 * zoom)).py(px(2.0 * zoom))
                    .border_l_1().border_color(theme.rule.to_hsla())
                    .child(element),
            );
        }
        (card.into_any_element(), entity)
    }
}

fn length_label(chars: usize) -> String {
    if chars < KILO { format!("{chars} chars") } else { format!("{:.1}k chars", chars as f32 / KILO as f32) }
}

#[cfg(test)]
mod tests {
    use super::length_label;

    #[test]
    fn length_label_switches_to_kilos() {
        assert_eq!(length_label(0), "0 chars");
        assert_eq!(length_label(820), "820 chars");
        assert_eq!(length_label(1000), "1.0k chars");
        assert_eq!(length_label(1240), "1.2k chars");
    }
}
