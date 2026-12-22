//! Empty-session rendering: the startup card plus plain and persona empty states.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, IntoElement, SharedString};
use gpui_component::{Icon, IconName, Sizable};
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY};
use mt_gpui_ui::{h_stack, v_stack, Card};

use super::chrome::{heading_label, label, render_persona_avatar};
use super::ChatView;
use crate::model::startup::{StartupCard, PI_STARTUP_NOTE, STARTUP_HINT_CONNECTED, STARTUP_KEYS};
use crate::view::state::ChatViewEvent;

pub(super) fn render_empty_chat_state(
    view: &mut ChatView,
    theme: &GraphiteTheme,
    cx: &mut Context<ChatView>,
) -> AnyElement {
    let startup_card = view.state.startup_card().cloned();
    let mut empty = v_stack(8.).flex_1().min_h_0().items_center().justify_center();

    if view.loading_history {
        empty = empty.child(label(theme.type_scale.body, theme.fg_faint.to_hsla(), "Loading history…"));
    } else if let Some(persona) = view.persona.clone() {
        empty = empty
            .child(render_persona_avatar(theme, &persona, 56.0))
            .child(heading_label(theme.type_scale.base_lg, theme.fg.to_hsla(), format!("Chat with {}", persona.name)));
        if !persona.role.trim().is_empty() {
            empty = empty.child(label(theme.type_scale.body, theme.fg_dim.to_hsla(), persona.role));
        }
        if let Some(sub) = persona.subtitle.filter(|s| !s.trim().is_empty()) {
            empty = empty.child(
                label(theme.type_scale.small, theme.fg_faint.to_hsla(), sub).max_w(px(420.)).text_center(),
            );
        }
        if let Some(card) = startup_card.as_ref() {
            empty = empty.child(view.render_startup_details(card, false, theme, cx));
        }
    } else if let Some(card) = startup_card.as_ref() {
        empty = empty.child(view.render_startup_card(card, theme, cx));
    } else {
        empty = empty.child(label(theme.type_scale.body, theme.fg_faint.to_hsla(), "Start a conversation"));
    }
    empty.into_any_element()
}

impl ChatView {
    /// Replace the empty-session startup card facts (agent version, resources, update notices).
    pub fn set_startup_card(&mut self, card: Option<StartupCard>, cx: &mut Context<Self>) {
        if self.state.startup_card() != card.as_ref() {
            self.state.set_startup_card(card);
            cx.notify();
        }
    }

    fn render_startup_card(
        &mut self,
        card: &StartupCard,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let zoom = self.zoom;
        let icon_color = if card.agent_name.contains("Claude") { theme.brand_claude } else { theme.fg_dim };
        let badge = div()
            .flex().items_center().justify_center()
            .size(px(32.0 * zoom)).rounded(px(8.))
            .bg(theme.surface.to_hsla())
            .border_1().border_color(theme.rule.to_hsla())
            .child(Icon::new(IconName::Bot).with_size(px(16.0 * zoom)).text_color(icon_color.to_hsla()));

        v_stack(8.0 * zoom)
            .w_full().max_w(px(560.0 * zoom)).items_center()
            .child(badge)
            .child(heading_label(theme.type_scale.base_lg, theme.fg.to_hsla(), card.title()))
            .child(label(theme.type_scale.small, theme.fg_faint.to_hsla(), STARTUP_HINT_CONNECTED))
            .child(self.render_startup_details(card, true, theme, cx))
            .into_any_element()
    }

    fn render_startup_details(
        &mut self,
        card: &StartupCard,
        include_note: bool,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let zoom = self.zoom;
        let (fg, fg_dim, fg_faint) = (theme.fg.to_hsla(), theme.fg_dim.to_hsla(), theme.fg_faint.to_hsla());
        let hover_bg = theme.row_hover.to_hsla();
        let mut details = v_stack(8.0 * zoom)
            .w_full().max_w(px(560.0 * zoom)).text_align(gpui::TextAlign::Left)
            .child(label(theme.type_scale.small, fg_faint, STARTUP_KEYS).whitespace_normal());

        if let Some(summary) = card.groups_summary() {
            let open = self.state.startup_resources_open();
            let toggle = h_stack(4.0 * zoom)
                .id("chat-startup-resources-toggle")
                .rounded(px(4.)).px(px(4.0 * zoom)).py(px(2.0 * zoom)).cursor_pointer()
                .text_size(px(theme.type_scale.small)).text_color(fg_dim)
                .hover(move |s| s.bg(hover_bg))
                .child(
                    Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                        .with_size(px(10.0 * zoom))
                        .text_color(fg_faint),
                )
                .child(SharedString::from(summary))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.state.toggle_startup_resources();
                    cx.notify();
                }));
            details = details.child(toggle);
            if open {
                let mut groups = v_stack(4.0 * zoom).pl(px(18.0 * zoom));
                for group in &card.groups {
                    groups = groups.child(
                        div()
                            .flex().flex_row().items_start().gap(px(8.0 * zoom))
                            .child(label(theme.type_scale.micro, fg_faint, group.title.clone()).flex_none().w(px(78.0 * zoom)))
                            .child(label(theme.type_scale.small, fg_dim, group.names.join(", ")).flex_1().min_w_0().whitespace_normal()),
                    );
                }
                details = details.child(groups);
            }
        }
        if let Some(model) = card.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            details = details.child(label(theme.type_scale.small, fg_dim, format!("Model: {model}")));
        }
        let cwd = card.cwd.trim();
        if !cwd.is_empty() {
            details = details.child(label(theme.type_scale.micro, fg_faint, cwd.to_string()).whitespace_normal());
        }
        if include_note && card.is_pi {
            details = details.child(label(theme.type_scale.small, fg_faint, PI_STARTUP_NOTE));
        }
        for (index, update) in card.updates.iter().enumerate() {
            let mut box_el = Card::new(*theme)
                .padding(8.0 * zoom)
                .gap(3.0 * zoom)
                .child(heading_label(theme.type_scale.small, fg, update.title.clone()))
                .child(
                    h_stack(4.0 * zoom)
                        .flex_wrap()
                        .text_size(px(theme.type_scale.small)).text_color(fg_dim)
                        .child(SharedString::from(update.before.clone()))
                        .child(
                            div()
                                .font_family(SharedString::from(MONO_FONT_FAMILY))
                                .text_color(theme.accent.to_hsla())
                                .child(SharedString::from(update.command.clone())),
                        ),
                );
            if !update.items.is_empty() {
                let mut list = v_stack(0.);
                for item in &update.items {
                    list = list.child(label(theme.type_scale.micro, fg_dim, item.clone()));
                }
                box_el = box_el.child(list);
            }
            if !update.link.is_empty() {
                let url = update.link.clone();
                box_el = box_el.child(
                    label(theme.type_scale.micro, theme.accent.to_hsla(), update.link.clone())
                        .id(SharedString::from(format!("chat-startup-update-link-{index}")))
                        .cursor_pointer()
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.emit(ChatViewEvent::OpenLink { url: url.clone() });
                        })),
                );
            }
            details = details.child(box_el);
        }
        details.into_any_element()
    }
}
