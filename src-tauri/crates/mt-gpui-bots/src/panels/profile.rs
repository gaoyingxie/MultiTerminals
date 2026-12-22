//! Profile (Overview), Runtime dropdown select, and Memory/Knowledge page renderers
//! for [`BotsView`], built on `mt_gpui_ui`.

use gpui::prelude::*;
use gpui::{
    anchored, deferred, div, point, px, Anchor, AnyElement, ClickEvent, Context, Div, IntoElement,
    MouseDownEvent, SharedString, Stateful, Window,
};
use gpui_kit::assets::IconName;
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::{
    h_stack, v_stack, Callout, Card, EllipsisLine, EmptyState, FormField, Hairline, PageBody,
    PageHeader, PillBadge, SectionHead, StatTile, Tone,
};
use mt_plugin_bots::types::{BotAgent, BotMemoryNote};

use crate::actions::BotsAction;
use crate::chrome::{
    btn, clamp_text, icon_line_tip, icon_px, meta_item, text_area, text_input,
};
use crate::events::BotsViewEvent;
use crate::forms::{
    effort_label, effort_options_for_agent, permission_label, resolve_avatar_input,
    validate_effort_for_agent, validate_permission, PERMISSION_OPTIONS,
};
use crate::model::{
    bot_initials, extract_soul_description, format_bytes, format_relative_time, mascot_avatar,
    pickable_mascot_ids, workspace_rows,
};
use crate::view::{render_markdown, text_block, BotsView, ProfileSelectKind};

use super::AVATAR_EMOJIS;

fn agent_label(agent: BotAgent) -> &'static str {
    match agent { BotAgent::Pi => "Pi", BotAgent::Claude => "Claude", BotAgent::Codex => "Codex" }
}

fn note_rel_path(note: &BotMemoryNote) -> String {
    if note.path.starts_with("memory/") { note.path.clone() } else { format!("memory/{}", note.path) }
}

fn knowledge_row(
    theme: GraphiteTheme,
    id: SharedString,
    icon: IconName,
    title: String,
    meta: String,
    selected: bool,
) -> Stateful<Div> {
    let hover_bg = theme.row_hover.to_hsla();
    h_stack(8.)
        .id(id).w_full().px(px(10.)).py(px(7.)).rounded(px(5.)).border_1()
        .border_color(if selected { theme.accent_ring } else { theme.rule }.to_hsla())
        .bg(if selected { theme.accent_wash_weak.to_hsla() } else { theme.canvas.to_hsla().opacity(0.55) })
        .cursor_pointer()
        .when(!selected, |el| el.hover(move |s| s.bg(hover_bg)))
        .child(icon_px(icon, 13.).text_color(if selected { theme.accent } else { theme.fg_faint }.to_hsla()))
        .child(
            v_stack(1.).flex_1().min_w_0()
                .child(EllipsisLine::new(title, theme.type_scale.small, theme.fg.to_hsla()))
                .child(EllipsisLine::new(meta, theme.type_scale.micro, theme.fg_faint.to_hsla())),
        )
}

impl BotsView {
    pub(crate) fn save_profile_form(&mut self, cx: &mut Context<Self>) {
        let name = self.inputs.profile_name.read(cx).value().to_string();
        let role = self.inputs.profile_role.read(cx).value().to_string();
        let model = self.inputs.profile_model.read(cx).value().to_string();
        let purpose_text = self.inputs.purpose_text.read(cx).value().to_string();
        let draft = self.state.profile.as_ref().map(|b| b.draft.clone());
        let provider = draft.as_ref().map(|d| d.provider.clone()).unwrap_or_default();
        let effort = draft.as_ref().map(|d| d.effort.clone()).unwrap_or_default();
        let profile_agent = draft.as_ref().map(|d| d.agent)
            .or_else(|| self.state.selected_bot().map(|b| b.agent)).unwrap_or(BotAgent::Pi);
        let permission = draft.as_ref().map(|d| d.permission.clone()).unwrap_or_else(|| "acceptEdits".into());

        if let Err(err) = validate_permission(&permission) { self.fail(err, cx); return; }
        if let Err(err) = validate_effort_for_agent(profile_agent, &effort) { self.fail(err, cx); return; }
        let selected_purpose = self.selected_purpose;
        let purpose_id = self.state.selected_bot().and_then(|bot| {
            self.state.profile.as_ref().and_then(|b| {
                workspace_rows(bot, &b.purposes, &b.purpose_drafts).get(selected_purpose).map(|r| r.project_id.clone())
            })
        });
        if let Some(bundle) = self.state.profile.as_mut() {
            bundle.draft.name = name;
            bundle.draft.role = role;
            bundle.draft.model = model;
            bundle.draft.provider = provider;
            bundle.draft.effort = effort;
            bundle.draft.permission = permission;
            if let Some(pid) = purpose_id { bundle.purpose_drafts.set(&pid, purpose_text); }
        }
        match self.state.profile_save_actions() {
            Ok(actions) => {
                self.synced_profile_key = None;
                for a in actions { self.dispatch(a, cx); }
            }
            Err(err) => self.fail(err, cx),
        }
    }

    pub(crate) fn render_profile_select_button(
        &mut self,
        theme: GraphiteTheme,
        kind: ProfileSelectKind,
        label: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = match kind { ProfileSelectKind::Agent => "agent", ProfileSelectKind::Effort => "effort", ProfileSelectKind::Permission => "permission" };
        h_stack(6.)
            .id(format!("profile-select-{key}"))
            .h(px(30.)).w_full().px(px(8.)).justify_between().rounded(px(4.))
            .border_1().border_color(theme.rule.to_hsla()).bg(theme.canvas.to_hsla())
            .cursor_pointer().hover(move |s| s.border_color(theme.rule_strong.to_hsla()))
            .child(div().flex_1().min_w_0().child(EllipsisLine::new(label.to_string(), theme.type_scale.small, theme.fg.to_hsla())))
            .child(icon_px(IconName::ChevronDown, 12.).text_color(theme.fg_faint.to_hsla()))
            .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                let pos = w.mouse_position();
                let (x, y) = (pos.x.as_f32().round() as i32, pos.y.as_f32().round() as i32);
                this.profile_select = match this.profile_select {
                    Some((open, _, _)) if open == kind => None,
                    _ => Some((kind, x, y)),
                };
                cx.notify();
            }))
            .into_any_element()
    }

    pub(crate) fn render_profile_select_popup(
        &mut self,
        theme: GraphiteTheme,
        kind: ProfileSelectKind,
        x: i32,
        y: i32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(bundle) = self.state.profile.as_ref() else { return div().into_any_element(); };
        let selected_val = match kind {
            ProfileSelectKind::Agent => bundle.draft.agent.as_str().to_string(),
            ProfileSelectKind::Effort => bundle.draft.effort.clone(),
            ProfileSelectKind::Permission => bundle.draft.permission.clone(),
        };
        let mut options: Vec<(String, String)> = match kind {
            ProfileSelectKind::Agent => vec![("pi".into(), "Pi".into()), ("claude".into(), "Claude".into()), ("codex".into(), "Codex".into())],
            ProfileSelectKind::Effort => effort_options_for_agent(bundle.draft.agent).into_iter().map(|(v, l)| (v.into(), l.into())).collect(),
            ProfileSelectKind::Permission => PERMISSION_OPTIONS.iter().map(|(v, l)| ((*v).into(), (*l).into())).collect(),
        };
        if !options.iter().any(|(v, _)| *v == selected_val) { options.push((selected_val.clone(), selected_val.clone())); }
        let prefix = match kind { ProfileSelectKind::Agent => "agent", ProfileSelectKind::Effort => "effort", ProfileSelectKind::Permission => "permission" };
        let hover_bg = theme.row_hover.to_hsla();

        let mut panel = v_stack(2.)
            .id("bots-profile-select-popup").w(px(210.)).max_h(px(260.)).overflow_y_scroll().p(px(4.))
            .rounded(px(6.)).bg(theme.surface.to_hsla()).border_1().border_color(theme.rule_strong.to_hsla())
            .shadow(theme.shadow_sm.to_box_shadows()).occlude()
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| { this.profile_select = None; cx.notify(); }));
        for (value, label) in options {
            let selected = value == selected_val;
            let val = value.clone();
            panel = panel.child(
                h_stack(6.)
                    .id(format!("profile-option-{prefix}-{value}"))
                    .h(px(26.)).px(px(8.)).rounded(px(4.)).justify_between().cursor_pointer()
                    .when(selected, |d| d.bg(theme.row_active.to_hsla()))
                    .hover(move |s| s.bg(hover_bg))
                    .child(div().text_size(px(theme.type_scale.small)).text_color(theme.fg.to_hsla()).child(label))
                    .when(selected, |d| d.child(icon_px(IconName::Check, 12.).text_color(theme.accent.to_hsla())))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(b) = this.state.profile.as_mut() {
                            match kind {
                                ProfileSelectKind::Agent => b.draft.agent = match val.as_str() { "claude" => BotAgent::Claude, "codex" => BotAgent::Codex, _ => BotAgent::Pi },
                                ProfileSelectKind::Effort => b.draft.effort = val.clone(),
                                ProfileSelectKind::Permission => b.draft.permission = val.clone(),
                            }
                        }
                        this.profile_select = None;
                        cx.notify();
                    })),
            );
        }
        deferred(anchored().anchor(Anchor::TopLeft).position(point(px(x as f32), px(y as f32 + 4.0))).snap_to_window_with_margin(px(8.)).child(panel))
            .with_priority(2).into_any_element()
    }

    pub(crate) fn render_profile_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(bot) = self.state.selected_bot().cloned() else {
            return text_block("No bot selected.", theme.type_scale.small, theme.fg_faint.to_hsla());
        };
        self.sync_profile_inputs(window, cx);
        let Some(bundle) = self.state.profile.as_ref() else {
            return div().flex_1().p(px(20.)).text_size(px(theme.type_scale.small)).text_color(theme.fg_faint.to_hsla()).child("Loading profile…").into_any_element();
        };

        let rows = workspace_rows(&bot, &bundle.purposes, &bundle.purpose_drafts);
        let soul_preview = bundle.files.soul.clone();
        let memory_notes = bundle.files.memory_notes.len();
        let (draft_agent, effort_val, perm_val) = (bundle.draft.agent, bundle.draft.effort.clone(), bundle.draft.permission.clone());
        let agent = agent_label(draft_agent);
        let role_line = if bot.role.trim().is_empty() { "No role set".into() } else { bot.role.clone() };
        let model_label = bot.model.as_deref().filter(|m| !m.trim().is_empty()).unwrap_or("default").to_string();
        let provider_label = bot.provider.as_deref().filter(|p| !p.trim().is_empty()).unwrap_or("default").to_string();
        let mascots = pickable_mascot_ids();
        let next_mascot = (!mascots.is_empty()).then(|| {
            let idx = mascots.iter().position(|m| bot.avatar == mascot_avatar(m)).unwrap_or(0);
            mascot_avatar(mascots[(idx + 1) % mascots.len()])
        });
        let next_emoji = AVATAR_EMOJIS.iter().position(|e| bot.avatar == *e).map(|i| AVATAR_EMOJIS[(i + 1) % AVATAR_EMOJIS.len()]).unwrap_or(AVATAR_EMOJIS[0]);
        let avatar = self.avatar(&bot.name, &bot.avatar, bot.accent_color, 48.);
        let tidy_enabled = self.state.tidy_up_automation().is_some_and(|a| a.enabled);
        let tidy_configured = self.state.tidy_up_automation().is_some();

        let (v_edit, v_save, v_home) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let header = PageHeader::new(theme, "Profile")
            .subtitle(format!("{role_line} · {agent} · {model_label}"))
            .action(btn(theme, "profile-edit-open", "Edit bot…").ghost().sm().on_click(move |_, w, cx| {
                v_edit.update(cx, |this, cx| { if this.state.open_edit_modal() { this.sync_edit_inputs(w, cx); cx.notify(); } });
            }))
            .action(btn(theme, "profile-save", "Save profile").primary().sm().on_click(move |_, _, cx| {
                v_save.update(cx, |this, cx| this.save_profile_form(cx));
            }));

        let home_open = bot.home_path.clone();
        let soul_blurb = extract_soul_description(Some(&soul_preview), 200);
        let mut overview_card = Card::new(theme)
            .gap(12.)
            .child(
                h_stack(12.)
                    .child(avatar)
                    .child(
                        v_stack(3.).flex_1().min_w_0()
                            .child(
                                h_stack(8.).min_w_0()
                                    .child(div().flex_1().min_w_0().child(EllipsisLine::new(bot.name.clone(), theme.type_scale.dialog_title, theme.fg.to_hsla()).semibold()))
                                    .child(PillBadge::new(theme, agent, Tone::Accent)),
                            )
                            .child(EllipsisLine::new(role_line, theme.type_scale.small, theme.fg_dim.to_hsla())),
                    ),
            );
        if let Some(blurb) = soul_blurb {
            overview_card = overview_card.child(clamp_text(blurb, theme.type_scale.small, theme.fg_dim.to_hsla(), 3));
        }
        overview_card = overview_card
            .child(
                h_stack(8.).flex_wrap()
                    .child(StatTile::new(theme, "Agent", agent))
                    .child(StatTile::new(theme, "Model", model_label))
                    .child(StatTile::new(theme, "Provider", provider_label))
                    .child(StatTile::new(theme, "Notes", memory_notes.to_string())),
            )
            .child(Hairline::new(theme))
            .child(
                h_stack(8.).min_w_0()
                    .child(div().flex_1().min_w_0().child(icon_line_tip(theme, "profile-home-path", IconName::Folder, bot.home_path.clone())))
                    .child(btn(theme, "profile-open-home", "Open folder").ghost().sm().on_click(move |_, _, cx| {
                        let p = home_open.clone();
                        v_home.update(cx, |this, _| { this.emit(BotsViewEvent::OpenPath(p)); this.flush_view_events(); });
                    })),
            );

        // Identity & runtime card
        let agent_btn = self.render_profile_select_button(theme, ProfileSelectKind::Agent, agent, cx);
        let effort_btn = self.render_profile_select_button(theme, ProfileSelectKind::Effort, effort_label(&effort_val), cx);
        let perm_btn = self.render_profile_select_button(theme, ProfileSelectKind::Permission, permission_label(&perm_val), cx);
        let runtime_card = Card::new(theme)
            .gap(12.)
            .child(SectionHead::new(theme, "Identity & Runtime").icon(icon_px(IconName::Settings, 14.)))
            .child(
                h_stack(10.).flex_wrap().items_start()
                    .child(div().flex_1().min_w(px(180.)).child(FormField::new(theme, "NAME").child(text_input(theme, &self.inputs.profile_name))))
                    .child(div().flex_1().min_w(px(180.)).child(FormField::new(theme, "ROLE").child(text_input(theme, &self.inputs.profile_role)))),
            )
            .child(
                h_stack(10.).flex_wrap().items_start()
                    .child(div().w(px(160.)).flex_none().child(FormField::new(theme, "AGENT").child(agent_btn)))
                    .child(div().flex_1().min_w(px(200.)).child(FormField::new(theme, "MODEL").child(text_input(theme, &self.inputs.profile_model)))),
            )
            .child(
                h_stack(10.).flex_wrap().items_start()
                    .child(div().w(px(160.)).flex_none().child(FormField::new(theme, "EFFORT").child(effort_btn)))
                    .child(div().w(px(160.)).flex_none().child(FormField::new(theme, "PERMISSION").child(perm_btn))),
            );

        // Avatar quick picker card
        let mut av_actions = h_stack(6.).flex_wrap();
        if let Some(next) = next_mascot {
            let (bid, v_m) = (bot.id.clone(), cx.entity().clone());
            av_actions = av_actions.child(btn(theme, "profile-avatar-mascot", "Next mascot").ghost().sm().on_click(move |_, _, cx| {
                let (bid, next) = (bid.clone(), next.clone());
                v_m.update(cx, |this, cx| match this.state.set_bot_avatar_action(&bid, &next) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
            }));
        }
        let (bid_e, bid_i, bid_a, name_i) = (bot.id.clone(), bot.id.clone(), bot.id.clone(), bot.name.clone());
        let (v_e, v_i, v_a) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        av_actions = av_actions
            .child(btn(theme, "profile-avatar-emoji", format!("Emoji {next_emoji}")).ghost().sm().on_click(move |_, _, cx| {
                let bid = bid_e.clone();
                v_e.update(cx, |this, cx| match this.state.set_bot_avatar_action(&bid, next_emoji) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
            }))
            .child(btn(theme, "profile-avatar-initials", "Initials").ghost().sm().on_click(move |_, _, cx| {
                let (bid, val) = (bid_i.clone(), format!("text:{}", bot_initials(&name_i)));
                v_i.update(cx, |this, cx| match this.state.set_bot_avatar_action(&bid, &val) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
            }));
        let avatar_card = Card::new(theme)
            .gap(10.)
            .child(SectionHead::new(theme, "Avatar").icon(icon_px(IconName::Bot, 14.)))
            .child(av_actions)
            .child(FormField::new(theme, "CUSTOM AVATAR").child(text_input(theme, &self.inputs.create_avatar_custom)))
            .child(
                h_stack(6.).justify_end().child(btn(theme, "profile-avatar-apply", "Apply avatar input").primary().sm().on_click(move |_, _, cx| {
                    let bid = bid_a.clone();
                    v_a.update(cx, |this, cx| {
                        let raw = this.inputs.create_avatar_custom.read(cx).value().to_string();
                        match resolve_avatar_input(&raw).and_then(|v| this.state.set_bot_avatar_action(&bid, &v)) {
                            Ok(a) => this.dispatch(a, cx),
                            Err(e) => this.fail(e, cx),
                        }
                    });
                })),
            );

        // Workspace & SOUL card
        let mut ws_card = Card::new(theme)
            .gap(12.)
            .child(SectionHead::new(theme, "Workspace & SOUL").icon(icon_px(IconName::FolderOpen, 14.)))
            .child(SectionHead::new(theme, "Linked projects").count(rows.len()));
        if rows.is_empty() {
            ws_card = ws_card.child(EmptyState::new(theme, "No linked projects", "Workspace purposes can be added by the bot or in the host project settings.").icon(icon_px(IconName::FolderOpen, 22.)));
        }
        let hover_bg = theme.row_hover.to_hsla();
        for (idx, row) in rows.iter().enumerate() {
            let selected = idx == self.selected_purpose;
            let source = if row.source.is_empty() { "unset" } else { &row.source };
            ws_card = ws_card.child(
                h_stack(8.)
                    .id(SharedString::from(format!("purpose-row-{}", row.project_id)))
                    .justify_between().px(px(10.)).py(px(8.)).rounded(px(5.)).border_1()
                    .border_color(if selected { theme.accent_ring } else { theme.rule }.to_hsla())
                    .when(selected, |el| el.bg(theme.accent_wash_weak.to_hsla()))
                    .when(!selected, |el| el.hover(move |s| s.bg(hover_bg)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                        this.selected_purpose = idx;
                        this.synced_profile_key = None;
                        this.sync_profile_inputs(w, cx);
                        cx.notify();
                    }))
                    .child(
                        v_stack(1.).min_w_0()
                            .child(EllipsisLine::new(row.name.clone(), theme.type_scale.small, theme.fg.to_hsla()))
                            .child(EllipsisLine::new(format!("{} · {} · {source}", row.project_id, if row.linked { "linked" } else { "unlinked" }), theme.type_scale.micro, theme.fg_faint.to_hsla())),
                    )
                    .child(div().flex_none().max_w(px(220.)).child(EllipsisLine::new(if row.text.trim().is_empty() { "(empty)".into() } else { row.text.clone() }, theme.type_scale.micro, theme.fg_faint.to_hsla()))),
            );
        }
        if !rows.is_empty() {
            ws_card = ws_card.child(Hairline::new(theme)).child(
                FormField::new(theme, "WORKSPACE PURPOSE")
                    .hint("Saved to WORKSPACES.md for the selected project.")
                    .child(text_area(theme, &self.inputs.purpose_text)),
            );
        }

        // Nightly Memory Tidy-up + Archive & Insights + Danger Zone
        let (v_tt, v_tr, v_exp, v_imp, v_ins, v_rst, v_del) = (
            cx.entity().clone(), cx.entity().clone(), cx.entity().clone(),
            cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone(),
        );
        let (bid_ins, bid_rst, bid_del) = (bot.id.clone(), bot.id.clone(), bot.id.clone());
        let tidy_card = Card::new(theme)
            .gap(10.)
            .child(SectionHead::new(theme, "Memory tidy-up").icon(icon_px(IconName::Sparkles, 14.)))
            .child(clamp_text("Periodically distill recent memory/*.md notes into MEMORY.md.", theme.type_scale.small, theme.fg_dim.to_hsla(), 2))
            .child(
                h_stack(6.).flex_wrap()
                    .child(btn(theme, "tidy-up-toggle", if tidy_enabled { "Disable" } else if tidy_configured { "Enable" } else { "Enable tidy-up" }).primary().sm().on_click(move |_, _, cx| {
                        v_tt.update(cx, |this, cx| match this.state.tidy_up_toggle_action() { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                    }))
                    .child(btn(theme, "tidy-up-run", "Run now").ghost().sm().on_click(move |_, _, cx| {
                        v_tr.update(cx, |this, cx| match this.state.tidy_up_run_now_action() { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                    })),
            );
        let ops_card = Card::new(theme)
            .gap(10.)
            .child(SectionHead::new(theme, "Archive & Insights").icon(icon_px(IconName::Import, 14.)))
            .child(
                h_stack(6.).flex_wrap()
                    .child(btn(theme, "profile-export-archive", "Export archive…").secondary().sm().on_click(move |_, _, cx| v_exp.update(cx, |this, cx| { this.state.export_open = true; cx.notify(); })))
                    .child(btn(theme, "profile-import-bot", "Import bot…").ghost().sm().on_click(move |_, _, cx| v_imp.update(cx, |this, cx| { this.state.import.open = true; cx.notify(); })))
                    .child(btn(theme, "profile-open-insights", "Bot Insights…").ghost().sm().on_click(move |_, _, cx| {
                        let id = bid_ins.clone();
                        v_ins.update(cx, |this, cx| {
                            this.state.open_insights_modal(Some(id));
                            let days = this.state.observability_days;
                            this.dispatch(BotsAction::LoadObservability { days: Some(days) }, cx);
                        });
                    })),
            );
        let danger_card = Card::new(theme)
            .gap(10.)
            .child(SectionHead::new(theme, "Danger zone").icon(icon_px(IconName::TriangleAlert, 14.)))
            .child(clamp_text("Resetting archives the Main thread and starts a fresh one. Deleting removes the bot from this workspace.", theme.type_scale.small, theme.fg_dim.to_hsla(), 2))
            .child(
                h_stack(6.).flex_wrap()
                    .child(btn(theme, "profile-reset-main", "Reset Main context").ghost().sm().on_click(move |_, _, cx| {
                        let id = bid_rst.clone();
                        v_rst.update(cx, |this, cx| this.reset_main_session(&id, cx));
                    }))
                    .child(btn(theme, "profile-delete-bot", "Delete bot…").danger().sm().on_click(move |_, _, cx| {
                        let id = bid_del.clone();
                        v_del.update(cx, |this, cx| { this.state.open_delete_modal(&id); cx.notify(); });
                    })),
            );

        let memory_section = self.render_memory_page(window, cx);
        let body = PageBody::new("bots-profile-scroll").children(vec![
            overview_card.into_any_element(),
            runtime_card.into_any_element(),
            avatar_card.into_any_element(),
            ws_card.into_any_element(),
            tidy_card.into_any_element(),
            ops_card.into_any_element(),
            danger_card.into_any_element(),
            memory_section,
        ]);

        let mut root = v_stack(0.).relative().flex_1().min_h_0().min_w_0().child(header).child(body);
        if let Some((kind, x, y)) = self.profile_select {
            root = root.child(self.render_profile_select_popup(theme, kind, x, y, cx));
        }
        root.into_any_element()
    }

    pub(crate) fn render_memory_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(bot) = self.state.selected_bot().cloned() else {
            return text_block("No bot selected.", theme.type_scale.small, theme.fg_faint.to_hsla());
        };
        if self.state.profile.is_none() {
            return text_block("Loading profile…", theme.type_scale.small, theme.fg_faint.to_hsla());
        }
        let key = format!("{}:{:?}:{:?}", bot.id, self.state.home_selected, self.state.home_status);
        if self.synced_knowledge_key.as_deref() != Some(key.as_str()) {
            self.set_textarea_value(self.inputs.knowledge_editor.clone(), self.state.home_draft.clone(), window, cx);
            self.synced_knowledge_key = Some(key);
        }

        let files = self.state.knowledge_files();
        let notes = self.state.profile.as_ref().map(|b| b.files.memory_notes.clone()).unwrap_or_default();
        let memory = self.state.profile.as_ref().map(|b| b.files.memory.clone()).unwrap_or_default();
        let selected = self.state.home_selected.clone();
        let (dirty, status, now) = (self.state.home_dirty, self.state.home_status.clone(), mt_plugin_bots::now_ms());
        let query = self.knowledge_query.trim().to_lowercase();
        let (note_files, core_files): (Vec<_>, Vec<_>) = files.into_iter().partition(|(r, _)| r.starts_with("memory/"));
        let visible_notes: Vec<_> = note_files.iter()
            .filter(|(r, l)| query.is_empty() || r.to_lowercase().contains(&query) || l.to_lowercase().contains(&query))
            .cloned().collect();

        let (home_open, v_home, v_ref, v_newnote) = (bot.home_path.clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let mut files_card = Card::new(theme)
            .gap(12.)
            .child(SectionHead::new(theme, "Knowledge & Memory").icon(icon_px(IconName::BookOpen, 14.)))
            .child(
                h_stack(8.).min_w_0()
                    .child(div().flex_1().min_w_0().child(icon_line_tip(theme, "knowledge-home-path", IconName::Folder, bot.home_path.clone())))
                    .child(btn(theme, "knowledge-open-home", "Open folder").ghost().sm().on_click(move |_, _, cx| {
                        let p = home_open.clone();
                        v_home.update(cx, |this, _| { this.emit(BotsViewEvent::OpenPath(p)); this.flush_view_events(); });
                    }))
                    .child(btn(theme, "knowledge-refresh", "Refresh").ghost().sm().on_click(move |_, _, cx| {
                        v_ref.update(cx, |this, cx| if let Some(a) = this.state.refresh_home_action() { this.dispatch(a, cx); });
                    })),
            )
            .child(Hairline::new(theme))
            .child(SectionHead::new(theme, "Long-term memory").count(core_files.len()));
        for (rel, label) in core_files {
            let rel_click = rel.clone();
            files_card = files_card.child(
                knowledge_row(theme, SharedString::from(format!("knowledge-file-{rel}")), IconName::FileText, label, "Bot home · Markdown".into(), selected.as_deref() == Some(rel.as_str()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(a) = this.state.open_knowledge_file_action(&rel_click) { this.synced_knowledge_key = None; this.dispatch(a, cx); }
                    })),
            );
        }
        files_card = files_card
            .child(Hairline::new(theme))
            .child(SectionHead::new(theme, "Daily notes").count(note_files.len()))
            .child(text_input(theme, &self.inputs.knowledge_search))
            .child(
                FormField::new(theme, "NEW MEMORY NOTE").hint("Created under memory/ as Markdown.").child(
                    h_stack(6.)
                        .child(div().flex_1().min_w_0().child(text_input(theme, &self.inputs.new_note_name)))
                        .child(btn(theme, "knowledge-new-note", "Create note").secondary().sm().on_click(move |_, w, cx| {
                            v_newnote.update(cx, |this, cx| {
                                let name = this.inputs.new_note_name.read(cx).value().to_string();
                                match this.state.new_memory_note_action(&name, "") {
                                    Ok((action, _)) => {
                                        let draft = this.state.home_draft.clone();
                                        this.set_input_value(this.inputs.new_note_name.clone(), String::new(), w, cx);
                                        this.set_textarea_value(this.inputs.knowledge_editor.clone(), draft, w, cx);
                                        this.synced_knowledge_key = None;
                                        this.dispatch(action, cx);
                                    }
                                    Err(err) => this.fail(err, cx),
                                }
                            });
                        })),
                ),
            );
        if note_files.is_empty() {
            files_card = files_card.child(EmptyState::new(theme, "No daily notes yet", "Create a note to capture what the bot should remember for a given day.").icon(icon_px(IconName::FilePlus, 22.)));
        } else if visible_notes.is_empty() {
            files_card = files_card.child(EmptyState::new(theme, "No notes match this search", "Clear the search box to see every note in memory/.").icon(icon_px(IconName::Search, 22.)));
        }
        for (rel, label) in visible_notes {
            let meta = notes.iter().find(|n| note_rel_path(n) == rel)
                .map(|n| format!("{} · {}", format_bytes(n.size), format_relative_time(Some(n.updated_at), now)))
                .unwrap_or_else(|| "memory/".into());
            let rel_click = rel.clone();
            files_card = files_card.child(
                knowledge_row(theme, SharedString::from(format!("knowledge-note-{rel}")), IconName::FileText, label, meta, selected.as_deref() == Some(rel.as_str()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(a) = this.state.open_knowledge_file_action(&rel_click) { this.synced_knowledge_key = None; this.dispatch(a, cx); }
                    })),
            );
        }

        // Editor card
        let editor = match selected {
            Some(rel) => {
                let is_note = rel.starts_with("memory/");
                let (v_save, v_del, rel_del) = (cx.entity().clone(), cx.entity().clone(), rel.clone());
                let mut card = Card::new(theme).gap(10.).child(SectionHead::new(theme, format!("Editing {rel}")).icon(icon_px(IconName::FileText, 14.)));
                if dirty { card = card.child(Callout::new(theme, Tone::Warn, "Unsaved changes").icon(icon_px(IconName::TriangleAlert, 13.))); }
                if let Some(s) = status { card = card.child(meta_item(theme, IconName::Info, s)); }
                let mut acts = h_stack(6.).flex_wrap().justify_end().child(
                    btn(theme, "knowledge-save", "Save file").primary().sm().on_click(move |_, _, cx| {
                        v_save.update(cx, |this, cx| {
                            let text = this.inputs.knowledge_editor.read(cx).value().to_string();
                            this.state.home_draft = text;
                            this.state.home_dirty = true;
                            match this.state.save_knowledge_action() {
                                Ok(a) => { this.synced_knowledge_key = None; this.dispatch(a, cx); }
                                Err(e) => this.fail(e, cx),
                            }
                        });
                    }),
                );
                if is_note {
                    acts = acts.child(btn(theme, "knowledge-delete", "Delete note").danger().sm().on_click(move |_, _, cx| {
                        let r = rel_del.clone();
                        v_del.update(cx, |this, cx| match this.state.delete_knowledge_action(&r) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                    }));
                }
                card.child(text_area(theme, &self.inputs.knowledge_editor)).child(acts).into_any_element()
            }
            None => EmptyState::new(theme, "Select a knowledge file", "Pick SOUL.md, MEMORY.md, or any daily note above to view and edit it.").icon(icon_px(IconName::FileText, 22.)).into_any_element(),
        };

        // MEMORY.md preview + quick append
        let v_app = cx.entity().clone();
        let memory_card = Card::new(theme)
            .gap(12.)
            .child(SectionHead::new(theme, "MEMORY.md preview").icon(icon_px(IconName::BookOpen, 14.)))
            .child(if memory.trim().is_empty() {
                text_block("MEMORY.md is empty.", theme.type_scale.small, theme.fg_faint.to_hsla())
            } else {
                render_markdown(&memory, &theme, "memory-md")
            })
            .child(Hairline::new(theme))
            .child(FormField::new(theme, "APPEND NOTE").child(text_area(theme, &self.inputs.memory_append)))
            .child(
                h_stack(6.).justify_end().child(btn(theme, "memory-append", "Append to MEMORY.md").primary().sm().on_click(move |_, w, cx| {
                    v_app.update(cx, |this, cx| {
                        let text = this.inputs.memory_append.read(cx).value().to_string();
                        match this.state.memory_append_action(&text) {
                            Ok(a) => { this.set_textarea_value(this.inputs.memory_append.clone(), String::new(), w, cx); this.dispatch(a, cx); }
                            Err(e) => this.fail(e, cx),
                        }
                    });
                })),
            );

        v_stack(18.).child(files_card).child(editor).child(memory_card).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::execute_action;
    use crate::headless::fixture_service;
    use crate::state::BotsUiState;

    fn note(path: &str) -> BotMemoryNote {
        BotMemoryNote { name: path.rsplit('/').next().unwrap_or(path).into(), path: path.into(), updated_at: 0, size: 0 }
    }

    #[test]
    fn agent_label_covers_every_agent_variant() {
        assert_eq!(agent_label(BotAgent::Pi), "Pi");
        assert_eq!(agent_label(BotAgent::Claude), "Claude");
        assert_eq!(agent_label(BotAgent::Codex), "Codex");
    }

    #[test]
    fn note_rel_path_normalizes_bare_and_prefixed_paths() {
        assert_eq!(note_rel_path(&note("2026-01-01.md")), "memory/2026-01-01.md");
        assert_eq!(note_rel_path(&note("memory/2026-01-01.md")), "memory/2026-01-01.md");
    }

    #[test]
    fn note_rel_path_agrees_with_knowledge_files() {
        let backend = fixture_service();
        let mut state = BotsUiState::new(backend.snapshot());
        let bot_id = state.selected_bot_id.clone().expect("fixture selects a bot");
        state.loading += 1;
        let outcome = execute_action(&backend, &BotsAction::LoadProfile { bot_id });
        state.apply_outcome(outcome, 1_700_000_000_000);
        let notes = state.profile.as_ref().map(|b| b.files.memory_notes.clone()).unwrap_or_default();
        let files = state.knowledge_files();
        assert!(files.iter().any(|(rel, _)| rel == "SOUL.md"));
        assert!(files.iter().any(|(rel, _)| rel == "MEMORY.md"));
        for note in &notes {
            let rel = note_rel_path(note);
            assert!(files.iter().any(|(path, _)| *path == rel), "knowledge_files() is missing {rel}");
        }
    }
}
