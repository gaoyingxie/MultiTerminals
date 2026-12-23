//! New Group and Delete Group confirmation dialogs built on [`mt_gpui_ui::ModalShell`].

use gpui::prelude::*;
use gpui::{div, px, relative, AnyElement, ClickEvent, Context, FontWeight, SharedString};
use mt_gpui_theme::gpui_compat::Input;
use mt_gpui_ui::{
    h_stack, v_stack, ActionChip, Button, Callout, Card, EllipsisLine, FormField, InsetRow,
    ModalShell, Tone,
};
use mt_plugin_bots::types::BotStatus;
use mt_plugin_groups::groups::BotGroup;

use crate::avatar::{resolve_bot_avatar, ResolvedGroupAvatar};
use crate::model::reply_mode_description;

use super::{
    accent_for_bot, avatar_el, checkbox_box, muted_text, reply_mode_segmented, svg, GroupsView,
    ICON_CIRCLE_ALERT, ICON_TRASH,
};

impl GroupsView {
    pub(super) fn render_new_group_modal(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let bots: Vec<(String, String, String, bool, ResolvedGroupAvatar)> = self
            .state
            .bots
            .iter()
            .map(|b| (b.id.clone(), b.name.clone(), b.role.clone(), b.status == BotStatus::Paused, resolve_bot_avatar(Some(b), &b.id, &b.name)))
            .collect();
        let draft = self.state.new_group.clone();
        let selected_count = draft.selected_member_ids.len();

        let members_control: AnyElement = if bots.is_empty() {
            InsetRow::new(theme)
                .padding(10.0)
                .child(muted_text(theme.type_scale.small, theme.fg_faint, "Create at least one bot before creating a group."))
                .into_any_element()
        } else {
            let mut list = v_stack(2.)
                .id("new-group-members").p(px(4.)).max_h(px(190.)).overflow_y_scroll()
                .rounded(px(theme.metrics.radius)).bg(theme.canvas.to_hsla())
                .border_1().border_color(theme.rule.to_hsla());
            for (bot_id, name, role, paused, avatar) in &bots {
                let checked = draft.selected_member_ids.iter().any(|id| id == bot_id);
                let bid = bot_id.clone();
                let accent = accent_for_bot(&theme, self.state.bot(bot_id));
                list = list.child(
                    h_stack(8.)
                        .id(SharedString::from(format!("new-group-member-{bot_id}")))
                        .px(px(8.)).py(px(6.)).rounded(px(3.)).cursor_pointer()
                        .when(checked, |d| d.bg(theme.accent_wash_weak.to_hsla()))
                        .when(!checked, |d| d.hover(|s| s.bg(theme.row_hover.to_hsla())))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.state.new_group.toggle_member(&bid);
                            cx.notify();
                        }))
                        .child(checkbox_box(&theme, checked))
                        .child(avatar_el(&theme, avatar, accent, 20.0))
                        .child(div().flex_1().min_w_0().child(EllipsisLine::new(name.clone(), theme.type_scale.base_md, theme.fg.to_hsla()).weight(FontWeight::MEDIUM)))
                        .when(!role.is_empty(), |d| d.child(div().flex_none().max_w(px(120.)).child(EllipsisLine::new(role.clone(), 10.5, theme.fg_faint.to_hsla()))))
                        .when(*paused, |d| d.child(muted_text(10.5, theme.warn, "paused").flex_none())),
                );
            }
            list.into_any_element()
        };

        let mode_control = reply_mode_segmented(theme, "new-mode", draft.reply_mode, cx, |this, mode, _, cx| {
            this.state.new_group.reply_mode = mode;
            cx.notify();
        });

        let mut body = v_stack(14.)
            .child(FormField::new(theme, "Group name").required(true).child(Input::new(&self.new_name_input)))
            .child(
                v_stack(5.).min_w_0()
                    .child(
                        h_stack(8.).justify_between()
                            .child(muted_text(theme.type_scale.small, theme.fg_faint, "Members").font_weight(FontWeight::SEMIBOLD))
                            .child(muted_text(10.5, theme.fg_faint, format!("{selected_count} of {} selected", bots.len()))),
                    )
                    .child(members_control),
            )
            .child(FormField::new(theme, "Reply mode").hint(reply_mode_description(draft.reply_mode)).child(mode_control));

        let chosen: Vec<(String, String)> = bots
            .iter()
            .filter(|(id, _, _, _, _)| draft.selected_member_ids.iter().any(|s| s == id))
            .map(|(id, name, _, _, _)| (id.clone(), name.clone()))
            .collect();
        if !chosen.is_empty() {
            let mut def_row = h_stack(4.).flex_wrap();
            for (id, name) in chosen {
                let is_default = draft.default_bot_id.as_deref() == Some(id.as_str());
                let bid = id.clone();
                def_row = def_row.child(
                    ActionChip::new(theme, SharedString::from(format!("new-default-{id}")), name)
                        .active(is_default)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.state.new_group.default_bot_id = Some(bid.clone());
                            cx.notify();
                        })),
                );
            }
            body = body.child(FormField::new(theme, "Default bot").child(def_row));
        }

        body = body.child(
            div()
                .id("new-peer-toggle").cursor_pointer()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.state.new_group.allow_peer_mentions = !this.state.new_group.allow_peer_mentions;
                    cx.notify();
                }))
                .child(
                    Card::new(theme).padding(10.0).child(
                        h_stack(8.)
                            .child(checkbox_box(&theme, draft.allow_peer_mentions))
                            .child(
                                v_stack(2.).flex_1().min_w_0()
                                    .child(muted_text(theme.type_scale.base_sm, theme.fg, "Allow peer @mentions").font_weight(FontWeight::MEDIUM))
                                    .child(muted_text(10.5, theme.fg_faint, "Off by default. Lets one bot trigger another via @mention with a hard cap of max 2 hops per round.").line_height(relative(1.35))),
                            ),
                    ),
                ),
        );

        if let Some(error) = &draft.error {
            body = body.child(Callout::new(theme, Tone::Danger, error.clone()));
        }

        let can_create = !bots.is_empty() && !draft.submitting;
        ModalShell::new(theme, "new-group-modal", "New Bot Group")
            .subtitle("Chat with multiple bots in one shared timeline")
            .width(460.0)
            .max_height(640.0)
            .on_close(cx.listener(|this, _: &ClickEvent, _, cx| { this.close_new_group(); cx.notify(); }))
            .body(div().id("new-group-modal-body").max_h(px(460.)).overflow_y_scroll().child(body))
            .footer_action(muted_text(11.5, theme.fg_faint, "Reply mode and members can be changed anytime.").flex_1().min_w_0())
            .footer_action(
                Button::new(theme, "new-group-cancel", "Cancel").secondary().sm().disabled(draft.submitting)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| { this.close_new_group(); cx.notify(); })),
            )
            .footer_action(
                Button::new(theme, "new-group-create", if draft.submitting { "Creating…" } else { "Create Group" })
                    .primary().sm().disabled(!can_create)
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.submit_new_group(w, cx))),
            )
            .into_any_element()
    }

    pub(super) fn render_delete_modal(&mut self, group: &BotGroup, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let gid = group.id.clone();
        let deleting = self.state.deleting_group;

        ModalShell::new(theme, "delete-group-modal", "Delete group")
            .width(400.0)
            .on_close(cx.listener(|this, _: &ClickEvent, _, cx| { this.state.cancel_delete(); cx.notify(); }))
            .body(
                Callout::new(
                    theme,
                    Tone::Danger,
                    format!("Delete group \"{}\" and its conversation history? Member bots will not be deleted.", group.name),
                )
                .icon(svg(ICON_CIRCLE_ALERT, 15., theme.danger.to_hsla())),
            )
            .footer_action(
                Button::new(theme, "delete-cancel", "Cancel").secondary().sm().disabled(deleting)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| { this.state.cancel_delete(); cx.notify(); })),
            )
            .footer_action(
                Button::new(theme, "delete-confirm", if deleting { "Deleting…" } else { "Delete Group" })
                    .danger().sm().disabled(deleting)
                    .icon(svg(ICON_TRASH, 12., theme.danger.to_hsla()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| this.confirm_delete(&gid, w, cx))),
            )
            .into_any_element()
    }
}
