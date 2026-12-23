//! Group workspace centre column: header, multi-bot timeline, reply cards & `@mention` composer.

use gpui::prelude::*;
use gpui::{div, px, relative, AnyElement, ClickEvent, Context, FontWeight, SharedString};
use mt_gpui_chat::view::state::format_timestamp;
use mt_gpui_theme::gpui_compat::{tooltip_builder, Textarea};
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::{
    h_stack, v_stack, ActionChip, Button, ButtonKind, Callout, EllipsisLine, EmptyState, Hairline,
    IconButton, PillBadge, Tone,
};
use mt_plugin_groups::groups::{BotGroup, BotGroupReplyMode, BotGroupTurnState};

use crate::avatar::{group_faces, resolve_bot_avatar};
use crate::model::{format_reply_mode_label, format_turn_state_label, BotGroupReplyCard, RoundKind};

use super::{
    accent_for_bot, avatar_el, composer_hint, group_avatar_stack, identity_tag, muted_text,
    notify_preview_parts, reply_mode_segmented, svg, GroupsView, ICON_FILE_TEXT, ICON_MESSAGE,
    ICON_TRASH, TIMELINE_MAX_WIDTH,
};

fn timeline_surface(content: AnyElement) -> AnyElement {
    div()
        .id("groups-timeline").flex_1().min_h_0().flex().flex_col().overflow_y_scroll()
        .px(px(20.)).py(px(16.)).child(content).into_any_element()
}

impl GroupsView {
    pub(super) fn render_header(&mut self, group: &BotGroup, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let gid = group.id.clone();
        let activity = self.state.group_activity(&gid);
        let active_turns = self.state.has_active_turns(&gid);
        let stopping = self.state.chat_state(&gid).is_some_and(|s| s.stopping);
        let (settings_open, files_open) = (self.state.settings_open, self.state.files_state(&gid).is_some_and(|f| f.open));
        let default_name = group.default_bot_id.as_deref()
            .map(|id| self.state.bot_display_name(id))
            .or_else(|| group.members.first().map(|m| self.state.bot_display_name(&m.bot_id)));

        let gid_mode = gid.clone();
        let modes = reply_mode_segmented(theme, format!("mode-{gid}"), group.reply_mode, cx, move |this, mode, w, cx| {
            if let Some(patch) = this.state.quick_switch_request(&gid_mode, mode) {
                this.update_group_settings(&gid_mode, patch, w, cx);
            }
        });

        let mut actions = h_stack(6.).flex_wrap().child(
            h_stack(5.).child(muted_text(theme.type_scale.micro, theme.fg_faint, "Reply")).child(modes),
        );

        if group.reply_mode == BotGroupReplyMode::Bot && !group.members.is_empty() {
            let members: Vec<String> = group.members.iter().map(|m| m.bot_id.clone()).collect();
            let cur = group.default_bot_id.as_ref().and_then(|id| members.iter().position(|m| m == id)).unwrap_or(0);
            let next = members[(cur + 1) % members.len()].clone();
            let gid_default = gid.clone();
            actions = actions.child(
                Button::new(theme, SharedString::from(format!("default-cycle-{gid}")), format!("Default: {}", default_name.unwrap_or_else(|| "—".into())))
                    .ghost().sm()
                    .icon(svg("icons/chevron-down.svg", 11., theme.fg_dim.to_hsla()))
                    .tooltip("Click to cycle the default responder bot")
                    .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                        let patch = this.state.default_bot_request(Some(next.clone()));
                        this.update_group_settings(&gid_default, patch, w, cx);
                    })),
            );
        }

        let (gid_peer, gid_files, gid_delete, gid_settings) = (gid.clone(), gid.clone(), gid.clone(), gid.clone());
        actions = actions
            .child(
                ActionChip::new(theme, SharedString::from(format!("peer-toggle-{gid}")), if group.allow_peer_mentions { "Peer · On" } else { "Peer · Off" })
                    .active(group.allow_peer_mentions)
                    .icon(svg("icons/at-sign.svg", 11., theme.fg_dim.to_hsla()))
                    .tooltip(if group.allow_peer_mentions {
                        "Peer bot @mentions enabled (max 2 hops per round). Click to disable."
                    } else {
                        "Peer bot @mentions disabled. Click to enable (max 2 hops per round)."
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                        if let Some(patch) = this.state.peer_toggle_request(&gid_peer) {
                            this.update_group_settings(&gid_peer, patch, w, cx);
                        }
                    })),
            )
            .child(
                ActionChip::new(theme, SharedString::from(format!("settings-toggle-{gid}")), "Settings")
                    .active(settings_open)
                    .icon(svg("icons/settings.svg", 12., theme.fg_dim.to_hsla()))
                    .tooltip("Members, routing and reply mode settings")
                    .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                        if this.state.toggle_settings_panel(&gid_settings) { this.state.rename = None; }
                        this.sync_panel_inputs(w, cx);
                        cx.notify();
                    })),
            )
            .child(
                ActionChip::new(theme, SharedString::from(format!("files-toggle-{gid}")), "Files & Charter")
                    .active(files_open)
                    .icon(svg(ICON_FILE_TEXT, 12., theme.fg_dim.to_hsla()))
                    .tooltip("Open GROUP.md charter & shared artifacts")
                    .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                        this.state.toggle_files_drawer(&gid_files);
                        this.sync_panel_inputs(w, cx);
                        this.ensure_files_loaded(&gid_files, w, cx);
                        cx.notify();
                    })),
            );

        if active_turns || stopping {
            let gid_stop = gid.clone();
            actions = actions.child(
                Button::new(theme, SharedString::from(format!("stop-{gid}")), if stopping { "Stopping…" } else { "Stop" })
                    .danger().sm().disabled(stopping)
                    .icon(svg("icons/circle-stop.svg", 12., theme.danger.to_hsla()))
                    .tooltip("Stop all queued and running turns in this group")
                    .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| this.stop_group_turns(&gid_stop, w, cx))),
            );
        }

        actions = actions.child(
            IconButton::new(theme, SharedString::from(format!("delete-{gid}")), svg(ICON_TRASH, 12., theme.danger.to_hsla()))
                .danger().size(24.0).tooltip("Delete this group")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| { this.state.request_delete(&gid_delete); cx.notify(); })),
        );

        let faces = group_faces(group, &self.state.bots);
        let group_avatar = group_avatar_stack(&theme, &faces, &self.state.bots, 36.0, &group.name);
        let member_count = group.members.len();
        let mut name_row = h_stack(8.).flex_wrap()
            .child(EllipsisLine::new(group.name.clone(), theme.type_scale.dialog, theme.fg.to_hsla()).semibold())
            .child(PillBadge::new(theme, format!("{member_count} bot{}", if member_count == 1 { "" } else { "s" }), Tone::Neutral));
        if activity != "Idle" { name_row = name_row.child(PillBadge::new(theme, activity, Tone::Accent)); }

        let top_row = h_stack(10.).justify_between().flex_wrap().min_h(px(50.)).px(px(16.)).py(px(8.))
            .child(h_stack(9.).min_w_0().child(group_avatar).child(v_stack(2.).min_w_0().child(name_row)))
            .child(actions);

        v_stack(0.)
            .flex_none().bg(theme.surface.to_hsla()).border_b_1().border_color(theme.rule.to_hsla())
            .child(top_row)
            .child(self.render_header_member_chips(group, &gid, cx))
            .into_any_element()
    }

    fn render_header_member_chips(&self, group: &BotGroup, gid: &str, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let member_count = group.members.len();
        let is_bot_mode = group.reply_mode == BotGroupReplyMode::Bot;
        let effective_default = group.default_bot_id.clone().or_else(|| group.members.first().map(|m| m.bot_id.clone()));
        let metas = self.state.member_metas(gid);

        let mut chips = h_stack(6.).flex_wrap();
        for member in &group.members {
            let bot_id = member.bot_id.clone();
            let meta = metas.iter().find(|m| m.bot_id == bot_id);
            let name = meta.map(|m| m.name.clone()).unwrap_or_else(|| self.state.bot_display_name(&bot_id));
            let paused = meta.is_some_and(|m| m.paused());
            let role = meta.map(|m| m.role.trim().to_string()).unwrap_or_default();
            let avatar = resolve_bot_avatar(self.state.bot(&bot_id), &bot_id, &name);
            let accent = accent_for_bot(&theme, self.state.bot(&bot_id));
            let is_default = is_bot_mode && effective_default.as_deref() == Some(bot_id.as_str());

            let mut chip = h_stack(5.)
                .h(px(24.)).px(px(7.)).rounded(px(3.)).bg(theme.canvas.to_hsla())
                .border_1().border_color(if is_default { theme.accent_ring } else { theme.rule }.to_hsla())
                .child(avatar_el(&theme, &avatar, accent, 16.0))
                .child(div().max_w(px(140.)).child(
                    EllipsisLine::new(name.clone(), theme.type_scale.small, if paused { theme.fg_faint } else { theme.fg }.to_hsla())
                        .weight(FontWeight::MEDIUM),
                ));
            if !role.is_empty() { chip = chip.child(div().max_w(px(120.)).child(EllipsisLine::new(role, 10.5, theme.fg_faint.to_hsla()))); }
            if paused { chip = chip.child(muted_text(10., theme.warn, "paused").font_weight(FontWeight::SEMIBOLD)); }
            if is_default { chip = chip.child(muted_text(10., theme.accent, "default").font_weight(FontWeight::SEMIBOLD)); }
            if member_count > 1 {
                let (gid_rm, bid_rm) = (gid.to_string(), bot_id.clone());
                chip = chip.child(
                    div()
                        .id(SharedString::from(format!("rm-{gid}-{bot_id}")))
                        .flex_none().flex().items_center().justify_center().size(px(16.)).rounded(px(2.)).cursor_pointer()
                        .text_size(px(12.)).line_height(relative(1.0)).text_color(theme.fg_faint.to_hsla())
                        .hover(|s| s.text_color(theme.danger.to_hsla()).bg(theme.row_hover.to_hsla()))
                        .tooltip(tooltip_builder(format!("Remove {name} from group")))
                        .child("×")
                        .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| this.remove_member(&gid_rm, &bid_rm, w, cx))),
                );
            }
            chips = chips.child(chip);
        }
        if member_count == 0 {
            chips = chips.child(muted_text(theme.type_scale.micro, theme.fg_faint, "No members yet — open Settings to add bots."));
        }
        h_stack(0.).px(px(16.)).pb(px(8.)).min_h(px(24.)).child(chips).into_any_element()
    }

    fn render_reply_card(&mut self, card: &BotGroupReplyCard, theme: GraphiteTheme) -> AnyElement {
        let display_name = card.bot_name.clone()
            .or_else(|| (!card.bot_id.is_empty()).then(|| self.state.bot_display_name(&card.bot_id)))
            .unwrap_or_else(|| "Bot".to_string());
        let bot = (!card.bot_id.is_empty()).then(|| self.state.bot(&card.bot_id)).flatten();
        let avatar = resolve_bot_avatar(bot, &card.bot_id, &display_name);
        let accent = accent_for_bot(&theme, bot);

        let mut who = h_stack(6.).min_w_0()
            .child(EllipsisLine::new(display_name, theme.type_scale.base_md, theme.fg.to_hsla()).semibold());
        if let Some(role) = bot.map(|b| b.role.trim()).filter(|r| !r.is_empty()) { who = who.child(identity_tag(&theme, role.to_string())); }
        if card.hop_count > 0 { who = who.child(PillBadge::new(theme, format!("hop {}", card.hop_count), Tone::Neutral)); }

        let mut meta = h_stack(6.).flex_none();
        if card.state != BotGroupTurnState::Completed {
            let tone = match card.state {
                BotGroupTurnState::Running => Tone::Accent,
                BotGroupTurnState::Stopped => Tone::Warn,
                BotGroupTurnState::Failed => Tone::Danger,
                _ => Tone::Neutral,
            };
            meta = meta.child(PillBadge::new(theme, format_turn_state_label(card.state), tone));
        }
        let ts = card.message.as_ref().map(|m| m.created_at).unwrap_or(card.created_at) as i64;
        meta = meta.child(muted_text(theme.type_scale.micro, theme.fg_faint, format_timestamp(ts)).flex_none());

        let body = if let Some(msg) = &card.message {
            self.render_markdown(&format!("reply-{}", card.key), &msg.text, &theme)
        } else {
            let (hint, color) = match card.state {
                BotGroupTurnState::Queued => ("Waiting for turn…", theme.fg_faint),
                BotGroupTurnState::Running => ("Thinking…", theme.fg_faint),
                BotGroupTurnState::Stopped => ("Turn stopped.", theme.warn),
                BotGroupTurnState::Failed => ("Turn failed before returning a reply.", theme.danger),
                BotGroupTurnState::Completed => ("", theme.fg_faint),
            };
            muted_text(theme.type_scale.base_sm, color, hint).line_height(relative(1.45)).into_any_element()
        };

        let mut content_col = v_stack(4.).flex_1().min_w_0()
            .child(h_stack(8.).justify_between().min_w_0().child(who).child(meta))
            .child(div().flex().flex_col().min_w_0().child(body));
        let tint = match card.state {
            BotGroupTurnState::Failed => Some((theme.danger_wash.to_hsla(), Some(theme.danger.to_hsla().opacity(0.38)), false)),
            BotGroupTurnState::Stopped => Some((theme.warn.to_hsla().opacity(0.08), Some(theme.warn.to_hsla().opacity(0.35)), false)),
            BotGroupTurnState::Queued | BotGroupTurnState::Running if card.message.is_none() => Some((theme.surface.to_hsla(), None, true)),
            _ => None,
        };
        if let Some((bg, border, dim)) = tint {
            content_col = content_col.px(px(11.)).py(px(8.)).rounded(px(theme.metrics.radius_lg)).bg(bg);
            if let Some(b) = border { content_col = content_col.border_1().border_color(b); }
            if dim { content_col = content_col.opacity(0.9); }
        }

        div()
            .flex().flex_row().items_start().gap(px(10.)).w_full().min_w_0().py(px(2.))
            .child(div().pt(px(2.)).flex_none().child(avatar_el(&theme, &avatar, accent, 26.0)))
            .child(content_col)
            .into_any_element()
    }

    pub(super) fn render_timeline(&mut self, group: &BotGroup, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let gid = group.id.clone();
        let Some(chat) = self.state.chat_state(&gid).cloned() else {
            return div().flex_1().flex().items_center().justify_center()
                .child(muted_text(theme.type_scale.body, theme.fg_faint, "Loading conversation…")).into_any_element();
        };

        let mut col = v_stack(14.).flex_none().w_full().max_w(px(TIMELINE_MAX_WIDTH)).mx_auto().min_w_0();
        if chat.has_more {
            let gid_older = gid.clone();
            col = col.child(div().flex().justify_center().child(
                Button::new(theme, SharedString::from(format!("load-older-{gid}")), if chat.loading_older { "Loading earlier…" } else { "Load earlier" })
                    .ghost().sm().disabled(chat.loading_older)
                    .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| this.load_older_page(&gid_older, w, cx))),
            ));
        }
        if let Some(error) = &chat.error { col = col.child(Callout::new(theme, Tone::Danger, error.clone())); }
        if chat.loading && !chat.loaded_once {
            col = col.child(div().flex().justify_center().py(px(24.)).child(muted_text(theme.type_scale.small, theme.fg_faint, "Loading conversation…")));
            return timeline_surface(col.into_any_element());
        }
        if chat.messages.is_empty() && chat.turns.is_empty() {
            col = col.child(
                EmptyState::new(
                    theme,
                    format!("Start chatting in {}", group.name),
                    format!("Reply mode: {}. Type @ to mention specific bots.", format_reply_mode_label(group.reply_mode)),
                )
                .icon(svg(ICON_MESSAGE, 20., theme.fg_faint.to_hsla())),
            );
            return timeline_surface(col.into_any_element());
        }

        let mut rendered_round = false;
        for round in self.state.rounds_for_group(&gid) {
            if round.kind == RoundKind::System {
                if let Some(msg) = &round.system_message {
                    col = col.child(div().flex().justify_center().w_full().py(px(2.)).child(
                        div().max_w(px(720.)).px(px(10.)).py(px(3.)).rounded(px(3.))
                            .border_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla())
                            .text_center().text_size(px(11.)).text_color(theme.fg_faint.to_hsla())
                            .child(SharedString::from(msg.text.clone())),
                    ));
                }
                continue;
            }
            let mut round_col = v_stack(8.).w_full().min_w_0();
            if let Some(owner) = &round.owner_message {
                let stamp = format_timestamp(owner.created_at as i64);
                round_col = round_col.child(
                    v_stack(4.).w_full().items_end()
                        .child(h_stack(6.).child(identity_tag(&theme, "You")).child(muted_text(theme.type_scale.micro, theme.fg_faint, stamp)))
                        .child(
                            div().max_w(relative(0.74)).min_w_0().px(px(13.)).py(px(8.)).rounded(px(14.))
                                .bg(theme.row_active.to_hsla()).border_1().border_color(theme.rule.to_hsla())
                                .text_size(px(theme.type_scale.base_md)).line_height(relative(1.5))
                                .text_color(theme.fg.to_hsla()).child(SharedString::from(owner.text.clone())),
                        ),
                );
            }
            if !round.replies.is_empty() {
                let mut replies = v_stack(8.).w_full().min_w_0();
                for card in &round.replies { replies = replies.child(self.render_reply_card(card, theme)); }
                round_col = round_col.child(replies);
            }
            if rendered_round { col = col.child(Hairline::new(theme)); }
            rendered_round = true;
            col = col.child(round_col);
        }
        timeline_surface(col.into_any_element())
    }

    pub(super) fn render_composer(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(gid) = self.state.selected_group_id.clone() else { return div().into_any_element(); };
        let (can_send, preview, reason) = (
            self.state.composer_can_send(&gid),
            self.state.draft_preview(&gid),
            self.state.send_disabled_reason(&gid),
        );
        let sending = self.state.chat_state(&gid).is_some_and(|s| s.sending);

        let mut column = v_stack(6.)
            .flex_none().px(px(16.)).pt(px(10.)).pb(px(12.))
            .border_t_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla()).relative();

        if self.state.mention.is_open() {
            let candidates = self.state.mention.candidates.clone();
            let selected_idx = self.state.mention.selected_idx;
            let mut popup = v_stack(2.)
                .id("groups-mention-popup").absolute().left(px(16.)).right(px(16.)).bottom(relative(1.0))
                .max_h(px(200.)).overflow_y_scroll().occlude().p(px(4.))
                .rounded(px(theme.metrics.radius_lg)).bg(theme.surface.to_hsla())
                .border_1().border_color(theme.rule_strong.to_hsla()).shadow(theme.shadow.to_box_shadows())
                .on_mouse_down_out(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| { this.state.close_mention(); cx.notify(); }));
            for (idx, cand) in candidates.iter().enumerate() {
                let bot = self.state.bot(&cand.bot_id);
                let avatar = resolve_bot_avatar(bot, &cand.bot_id, &cand.name);
                let accent = accent_for_bot(&theme, bot);
                let selected = idx == selected_idx;
                popup = popup.child(
                    h_stack(7.)
                        .id(SharedString::from(format!("mention-opt-{}", cand.bot_id)))
                        .px(px(8.)).py(px(5.)).rounded(px(3.)).cursor_pointer()
                        .when(selected, |d| d.bg(theme.accent_wash.to_hsla()))
                        .when(!selected, |d| d.hover(|s| s.bg(theme.row_hover.to_hsla())))
                        .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                            this.state.mention.selected_idx = idx;
                            this.accept_mention(w, cx);
                        }))
                        .child(avatar_el(&theme, &avatar, accent, 16.0))
                        .child(muted_text(theme.type_scale.small, if selected { theme.accent } else { theme.fg }, format!("@{}", cand.name)).flex_none().font_weight(FontWeight::SEMIBOLD))
                        .when(cand.paused, |d| d.child(muted_text(10.5, theme.warn, "Paused").flex_none()))
                        .when(!cand.paused && !cand.role.is_empty(), |d| d.child(EllipsisLine::new(cand.role.clone(), 10.5, theme.fg_faint.to_hsla()))),
                );
            }
            column = column.child(popup);
        }

        let summary = preview.as_ref().map(|p| p.summary.clone()).unwrap_or_else(|| "Reply mode preview unavailable".into());
        let preview_color = if preview.as_ref().is_some_and(|p| !p.responders.is_empty()) { theme.accent } else { theme.fg_faint }.to_hsla();
        let notify_row = if let Some((label, names)) = notify_preview_parts(&summary) {
            h_stack(6.).min_w_0()
                .child(muted_text(theme.type_scale.small, theme.fg_dim, label).flex_none().font_weight(FontWeight::MEDIUM))
                .child(EllipsisLine::new(names.to_string(), theme.type_scale.small, preview_color).weight(FontWeight::MEDIUM))
        } else {
            h_stack(6.).min_w_0().child(EllipsisLine::new(summary, theme.type_scale.small, preview_color))
        };

        let send_btn = Button::new(theme, "groups-send-btn", if sending { "Sending…" } else { "Send" })
            .kind(if can_send { ButtonKind::Primary } else { ButtonKind::Ghost })
            .md().disabled(!can_send)
            .icon(svg("icons/send.svg", 12., theme.accent.to_hsla()))
            .tooltip("Send message (Enter)")
            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.send_active_group(w, cx)));

        let input_row = div().flex().flex_row().items_end().gap(px(8.))
            .child(div().flex_1().min_w_0().child(Textarea::new(&self.composer_input).min_h(px(44.)).bg(theme.canvas.to_hsla())))
            .child(send_btn);

        let (hint_text, is_warn) = composer_hint(reason);
        let mode_label = self.state.group(&gid).map(|g| format!("Reply mode: {}", format_reply_mode_label(g.reply_mode))).unwrap_or_default();
        let hint_row = h_stack(10.).justify_between()
            .child(EllipsisLine::new(hint_text, theme.type_scale.micro, if is_warn { theme.warn } else { theme.fg_faint }.to_hsla()))
            .child(muted_text(theme.type_scale.micro, theme.fg_faint, mode_label).flex_none());

        column.child(notify_row).child(input_row).child(hint_row).into_any_element()
    }
}
