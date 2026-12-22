//! Collapsible run headers and the inline subagent card of the message stream.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, ElementId, Entity, Hsla, SharedString, Window};
use gpui_component::text::TextViewState;
use gpui_component::{Icon, IconName, Sizable};
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::{h_stack, v_stack, Card, EllipsisLine, PillBadge, StatusDot};

use super::chrome::{chip_button, heading_label, label, run_status_color, subagent_tone};
use super::selection_model::escape_plain_markdown;
use super::{ChatView, TimelineItem};
use crate::model::timeline::{
    subagent_group_label, subagent_group_meta, subagent_group_summary, tool_run_label,
    ChatToolState,
};
use crate::model::types::SubagentRun;

#[allow(clippy::too_many_arguments)]
fn run_header(
    element_id: ElementId,
    run_id: String,
    open: bool,
    title: String,
    color: Hsla,
    meta: Option<String>,
    theme: &GraphiteTheme,
    zoom: f32,
    cx: &mut Context<ChatView>,
) -> gpui::Stateful<gpui::Div> {
    let (hover_bg, faint) = (theme.row_hover.to_hsla(), theme.fg_faint.to_hsla());
    let mut header = h_stack(6.0 * zoom)
        .id(element_id)
        .w_full().min_w_0().px(px(6.0 * zoom)).py(px(4.0 * zoom)).rounded(px(5.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.state.toggle_tool_run(&run_id);
            this.sync_timeline_list();
            cx.notify();
        }))
        .child(
            Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                .with_size(px(12.))
                .text_color(faint),
        )
        .child(div().flex_1().min_w_0().child(EllipsisLine::new(title, theme.type_scale.small, color)));
    if let Some(meta) = meta.filter(|m| !m.is_empty()) {
        header = header.child(label(theme.type_scale.micro, faint, meta).flex_none());
    }
    header
}

fn run_tools<'a>(timeline: &'a [TimelineItem], item_indices: &[usize]) -> Vec<&'a ChatToolState> {
    item_indices
        .iter()
        .filter_map(|ix| timeline.get(*ix).and_then(|item| item.tool.as_ref()))
        .collect()
}

impl ChatView {
    pub(crate) fn render_subagent_run(
        &mut self,
        ix: usize,
        id: &str,
        item_indices: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let open = self.state.is_tool_run_open(id);
        let (title, meta, working, failed) = {
            let tools = run_tools(self.state.timeline(), item_indices);
            let s = subagent_group_summary(&tools);
            (subagent_group_label(&s), subagent_group_meta(&s), s.working > 0, s.failed > 0)
        };
        let header = run_header(
            ElementId::Name(format!("chat-subagent-run-{ix}").into()),
            id.to_string(),
            open,
            title,
            run_status_color(&theme, failed, working),
            Some(meta),
            &theme,
            self.zoom,
            cx,
        );
        self.render_run_column(header, open, item_indices, window, cx)
    }

    pub(crate) fn render_tool_run(
        &mut self,
        ix: usize,
        id: &str,
        item_indices: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let open = self.state.is_tool_run_open(id);
        let (title, running, failed) = {
            let tools = run_tools(self.state.timeline(), item_indices);
            (
                tool_run_label(&tools, open),
                tools.iter().any(|t| t.running),
                tools.iter().any(|t| t.is_error),
            )
        };
        let header = run_header(
            ElementId::Name(format!("chat-tool-run-{ix}").into()),
            id.to_string(),
            open,
            title,
            run_status_color(&theme, failed, running),
            None,
            &theme,
            self.zoom,
            cx,
        );
        self.render_run_column(header, open, item_indices, window, cx)
    }

    fn render_run_column(
        &mut self,
        header: gpui::Stateful<gpui::Div>,
        open: bool,
        item_indices: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut column = v_stack(2.).w_full().min_w_0().child(header);
        if open {
            for &item_index in item_indices {
                column = column.child(self.render_timeline_item(item_index, window, cx));
            }
        }
        column.into_any_element()
    }

    /// Inline subagent card: status dot, label, status pill, tokens, prompt preview, Open chip.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_subagent_card(
        &mut self,
        ix: usize,
        item: &TimelineItem,
        run: &SubagentRun,
        subagent_index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (AnyElement, Entity<TextViewState>) {
        let (theme, zoom) = (self.theme, self.zoom);
        let tone = subagent_tone(run.status);
        let prompt_preview = if run.prompt.chars().count() > 180 {
            format!("{}…", run.prompt.chars().take(180).collect::<String>())
        } else {
            run.prompt.clone()
        };
        let (preview_entity, preview_element) = self.render_text_view_part(
            ix, 0, &escape_plain_markdown(&prompt_preview), false, item, None, &[], window, cx,
        );

        let mut head = h_stack(6.0 * zoom)
            .min_w_0()
            .child(StatusDot::tone(&theme, tone))
            .child(
                heading_label(theme.type_scale.small, theme.fg.to_hsla(), format!("{} subagent", run.label))
                    .flex_none(),
            )
            .child(PillBadge::new(theme, run.status.label(), tone));
        if let Some(tokens) = run.tokens {
            head = head.child(
                label(theme.type_scale.micro, theme.fg_faint.to_hsla(), format!("{tokens} tokens"))
                    .flex_none(),
            );
        }
        head = head.child(div().flex_1().min_w_0()).child(chip_button(
            format!("subagent-open-{ix}"),
            Some(IconName::ExternalLink),
            Some(SharedString::from("Open")),
            "Open the subagent sheet",
            false,
            &theme,
            cx,
            move |this, _: &ClickEvent, _, cx| {
                if let Some(index) = subagent_index {
                    this.open_subagent_message(index, cx);
                }
            },
        ));

        let card = Card::new(theme)
            .padding(8.0 * zoom)
            .gap(4.0 * zoom)
            .child(head)
            .child(preview_element);
        (card.into_any_element(), preview_entity)
    }
}
