//! The Ctrl+F search bar: a compact floating strip above the transcript.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, ElementId, SharedString};
use gpui_component::input::Input;
use gpui_component::{Icon, IconName, Sizable};
use mt_gpui_ui::{h_stack, Hairline};

use super::chrome::{chip_button, ICON_SM};
use super::ChatView;

const BAR_HEIGHT: f32 = 30.0;
const FIELD_WIDTH: f32 = 220.0;
const COUNT_WIDTH: f32 = 46.0;

impl ChatView {
    /// Flip the find bar's match-case toggle and re-mark the transcript.
    pub fn toggle_find_case(&mut self, cx: &mut Context<Self>) {
        let next = !self.state.find().is_case_sensitive();
        self.state.set_find_case_sensitive(next);
        self.timeline_scroll.remeasure_all();
        if let Some(row) = self.state.find().current_row() { self.reveal_find_row(row); }
        cx.notify();
    }

    pub(crate) fn render_find_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let find = self.state.find();
        let count = find.count_label();
        let case_sensitive = find.is_case_sensitive();
        let no_hits = !find.query().trim().is_empty() && find.matches().is_empty();
        let count_color = if no_hits { theme.danger } else { theme.fg_faint }.to_hsla();

        let field = div().flex_none().w(px(FIELD_WIDTH)).min_w_0().child(
            Input::new(&self.find_input)
                .small().appearance(false).bordered(false).cleanable(true)
                .text_size(px(theme.type_scale.small))
                .text_color(theme.fg.to_hsla()),
        );
        let counter = div()
            .flex_none().w(px(COUNT_WIDTH)).text_center()
            .text_size(px(theme.type_scale.micro)).text_color(count_color)
            .child(SharedString::from(count));

        let bar = h_stack(5.)
            .id(ElementId::Name("chat-find-bar".into()))
            .flex_none().h(px(BAR_HEIGHT)).pl(px(8.)).pr(px(5.)).rounded(px(8.))
            .bg(theme.surface.to_hsla())
            .border_1().border_color(theme.rule_strong.to_hsla())
            .shadow_sm()
            .child(Icon::new(IconName::Search).with_size(px(ICON_SM)).text_color(theme.fg_faint.to_hsla()))
            .child(field)
            .child(counter)
            .child(div().flex_none().h(px(14.)).child(Hairline::new(theme).vertical()))
            .child(chip_button(
                "chat-find-prev", Some(IconName::ChevronUp), None, "Previous match (Shift+Enter)",
                false, &theme, cx, |this, _: &ClickEvent, _, cx| this.step_find(-1, cx),
            ))
            .child(chip_button(
                "chat-find-next", Some(IconName::ChevronDown), None, "Next match (Enter)",
                false, &theme, cx, |this, _: &ClickEvent, _, cx| this.step_find(1, cx),
            ))
            .child(chip_button(
                "chat-find-case", Some(IconName::CaseSensitive), None, "Match case",
                case_sensitive, &theme, cx, |this, _: &ClickEvent, _, cx| this.toggle_find_case(cx),
            ))
            .child(chip_button(
                "chat-find-close", Some(IconName::Close), None, "Close search (Esc)",
                false, &theme, cx, |this, _: &ClickEvent, window, cx| this.close_find(window, cx),
            ));

        div().flex_none().w_full().flex().flex_row().justify_end().pb(px(4.)).child(bar).into_any_element()
    }
}
