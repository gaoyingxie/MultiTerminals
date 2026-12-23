//! Profile (Overview), Runtime dropdown select, and Memory/Knowledge page renderers
//! for [`BotsView`], built on `mt_gpui_ui`.

use gpui::prelude::*;
use gpui::{
    anchored, deferred, div, point, px, Anchor, AnyElement, ClickEvent, Context, Div, IntoElement,
    MouseDownEvent, SharedString, Stateful, Window,
};
use gpui_kit::assets::IconName;
use mt_gpui_theme::gpui_compat::tooltip_builder;
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY};
use mt_gpui_ui::{
    h_stack, v_stack, Callout, Card, EllipsisLine, EmptyState, FormField, Hairline, PageBody,
    PageHeader, PillBadge, SectionHead, StatTile, Tone,
};
use mt_plugin_bots::memory_history::{diff_changes, MemoryDiffKind, MemorySnapshot};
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
    apply_profile_agent_choice, apply_profile_model_choice, bot_initials, extract_soul_description,
    format_bytes, format_relative_time, mascot_avatar, pickable_mascot_ids, profile_model_is_selected,
    profile_model_label, profile_model_options, workspace_rows,
};
use crate::view::{render_markdown, text_block, BotsView, ProfileSelectKind};

use super::AVATAR_EMOJIS;

fn agent_label(agent: BotAgent) -> &'static str {
    match agent { BotAgent::Pi => "Pi", BotAgent::Claude => "Claude", BotAgent::Codex => "Codex" }
}

fn next_avatar_mascot(avatar: &str) -> Option<String> { let ids = pickable_mascot_ids(); (!ids.is_empty()).then(|| { let i = ids.iter().position(|m| avatar == mascot_avatar(m)).unwrap_or(0); mascot_avatar(ids[(i + 1) % ids.len()]) }) }
fn next_avatar_emoji(avatar: &str) -> &'static str { AVATAR_EMOJIS.iter().position(|e| avatar == *e).map(|i| AVATAR_EMOJIS[(i + 1) % AVATAR_EMOJIS.len()]).unwrap_or(AVATAR_EMOJIS[0]) }

fn note_rel_path(note: &BotMemoryNote) -> String {
    if note.path.starts_with("memory/") { note.path.clone() } else { format!("memory/{}", note.path) }
}

const MAX_HISTORY_DIFF_LINES: usize = 40;

fn history_diff_preview(before: &str, after: &str) -> (Vec<(bool, String)>, usize) {
    let changes = diff_changes(before, after);
    let total = changes.len();
    let rows = changes.into_iter().take(MAX_HISTORY_DIFF_LINES).map(|line| {
        let added = line.kind == MemoryDiffKind::Added;
        (added, format!("{} {}", if added { '+' } else { '-' }, line.text))
    }).collect();
    (rows, total)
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
        let purpose_text = self.inputs.purpose_text.read(cx).value().to_string();
        let Some(draft) = self.state.profile.as_ref().map(|b| b.draft.clone()) else { self.fail("Profile is still loading.".into(), cx); return; };
        if let Err(err) = validate_permission(&draft.permission) { self.fail(err, cx); return; }
        if let Err(err) = validate_effort_for_agent(draft.agent, &draft.effort) { self.fail(err, cx); return; }
        let selected_purpose = self.selected_purpose;
        let purpose_id = self.state.selected_bot().and_then(|bot| {
            self.state.profile.as_ref().and_then(|b| workspace_rows(bot, &b.purposes, &b.purpose_drafts).get(selected_purpose).map(|r| r.project_id.clone()))
        });
        if let Some(bundle) = self.state.profile.as_mut() {
            bundle.draft.name = name;
            bundle.draft.role = role;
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
        let key = match kind { ProfileSelectKind::Agent => "agent", ProfileSelectKind::Model => "model", ProfileSelectKind::Effort => "effort", ProfileSelectKind::Permission => "permission" };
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
                if kind == ProfileSelectKind::Model { if let Some(agent) = this.state.profile.as_ref().map(|b| b.draft.agent) { this.ensure_model_catalog(agent); } }
                this.state.close_profile_avatar_popover();
                cx.notify();
            }))
            .into_any_element()
    }

    pub(crate) fn render_profile_select_popup(
        &mut self, theme: GraphiteTheme, kind: ProfileSelectKind, x: i32, y: i32, cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(draft) = self.state.profile.as_ref().map(|b| b.draft.clone()) else { return div().into_any_element(); };
        let selected_val = match kind { ProfileSelectKind::Agent => draft.agent.as_str().to_string(), ProfileSelectKind::Model => draft.model.clone(), ProfileSelectKind::Effort => draft.effort.clone(), ProfileSelectKind::Permission => draft.permission.clone() };
        let models = self.state.model_catalogs.get(&draft.agent).cloned().unwrap_or_default();
        let mut options: Vec<(String, String, Option<String>, Option<crate::model::ProfileModelOption>)> = match kind {
            ProfileSelectKind::Agent => vec![("pi".into(), "Pi".into(), None, None), ("claude".into(), "Claude".into(), None, None), ("codex".into(), "Codex".into(), None, None)],
            ProfileSelectKind::Model => profile_model_options(draft.agent, &models, &draft.model, &draft.provider).into_iter().enumerate().map(|(i, o)| (i.to_string(), o.label.clone(), o.detail.clone(), Some(o))).collect(),
            ProfileSelectKind::Effort => effort_options_for_agent(draft.agent).into_iter().map(|(v, l)| (v.into(), l.into(), None, None)).collect(),
            ProfileSelectKind::Permission => PERMISSION_OPTIONS.iter().map(|(v, l)| ((*v).into(), (*l).into(), None, None)).collect(),
        };
        if kind != ProfileSelectKind::Model && !options.iter().any(|(v, _, _, _)| *v == selected_val) { options.push((selected_val.clone(), selected_val.clone(), None, None)); }
        let prefix = match kind { ProfileSelectKind::Agent => "agent", ProfileSelectKind::Model => "model", ProfileSelectKind::Effort => "effort", ProfileSelectKind::Permission => "permission" };
        let hover_bg = theme.row_hover.to_hsla();
        let mut panel = v_stack(2.)
            .id("bots-profile-select-popup").w(px(if kind == ProfileSelectKind::Model { 280. } else { 210. })).max_h(px(260.)).overflow_y_scroll().p(px(4.))
            .rounded(px(6.)).bg(theme.surface.to_hsla()).border_1().border_color(theme.rule_strong.to_hsla())
            .shadow(theme.shadow_sm.to_box_shadows()).occlude()
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| { this.profile_select = None; cx.notify(); }));
        for (value, label, detail, model_opt) in options {
            let selected = model_opt.as_ref().map_or_else(|| value == selected_val, |o| profile_model_is_selected(o, draft.agent, &draft.model, &draft.provider));
            panel = panel.child(
                h_stack(6.)
                    .id(format!("profile-option-{prefix}-{value}"))
                    .min_h(px(26.)).px(px(8.)).py(px(3.)).rounded(px(4.)).justify_between().cursor_pointer()
                    .when(selected, |d| d.bg(theme.row_active.to_hsla()))
                    .hover(move |s| s.bg(hover_bg))
                    .child(
                        v_stack(1.).flex_1().min_w_0()
                            .child(EllipsisLine::new(label, theme.type_scale.small, theme.fg.to_hsla()))
                            .when_some(detail, |d, sub| d.child(EllipsisLine::new(sub, theme.type_scale.micro, theme.fg_faint.to_hsla()))),
                    )
                    .when(selected, |d| d.child(icon_px(IconName::Check, 12.).text_color(theme.accent.to_hsla())))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(opt) = &model_opt {
                            if let Some(b) = this.state.profile.as_mut() { apply_profile_model_choice(&mut b.draft, opt); }
                        } else if kind == ProfileSelectKind::Agent {
                            let next = match value.as_str() { "claude" => BotAgent::Claude, "codex" => BotAgent::Codex, _ => BotAgent::Pi };
                            let models = this.state.model_catalogs.get(&next).cloned().unwrap_or_default();
                            if let Some(b) = this.state.profile.as_mut() { apply_profile_agent_choice(&mut b.draft, next, &models); }
                        } else if let Some(b) = this.state.profile.as_mut() {
                            match kind { ProfileSelectKind::Effort => b.draft.effort = value.clone(), ProfileSelectKind::Permission => b.draft.permission = value.clone(), _ => {} }
                        }
                        this.profile_select = None;
                        cx.notify();
                    })),
            );
        }
        deferred(anchored().anchor(Anchor::TopLeft).position(point(px(x as f32), px(y as f32 + 4.0))).snap_to_window_with_margin(px(8.)).child(panel))
            .with_priority(2).into_any_element()
    }

    pub(crate) fn apply_profile_avatar(&mut self, bot_id: &str, value: &str, cx: &mut Context<Self>) {
        match self.state.set_bot_avatar_action(bot_id, value) { Ok(a) => { self.state.close_profile_avatar_popover(); self.dispatch(a, cx); } Err(e) => self.fail(e, cx) }
    }

    pub(crate) fn render_profile_avatar_popover(&mut self, theme: GraphiteTheme, x: i32, y: i32, cx: &mut Context<Self>) -> AnyElement {
        let Some(bot) = self.state.selected_bot().cloned() else { return div().into_any_element(); };
        let (next_emoji, initials) = (next_avatar_emoji(&bot.avatar), format!("text:{}", bot_initials(&bot.name)));
        let (bid_m, bid_e, bid_i, bid_a) = (bot.id.clone(), bot.id.clone(), bot.id.clone(), bot.id.clone());
        let (v_m, v_e, v_i, v_a) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let mut actions = h_stack(6.).flex_wrap();
        if let Some(next) = next_avatar_mascot(&bot.avatar) {
            actions = actions.child(btn(theme, "profile-avatar-mascot", "Next mascot").ghost().sm().on_click(move |_, _, cx| { let (bid, next) = (bid_m.clone(), next.clone()); v_m.update(cx, |this, cx| this.apply_profile_avatar(&bid, &next, cx)); }));
        }
        actions = actions
            .child(btn(theme, "profile-avatar-emoji", format!("Emoji {next_emoji}")).ghost().sm().on_click(move |_, _, cx| { let bid = bid_e.clone(); v_e.update(cx, |this, cx| this.apply_profile_avatar(&bid, next_emoji, cx)); }))
            .child(btn(theme, "profile-avatar-initials", "Initials").ghost().sm().on_click(move |_, _, cx| { let (bid, val) = (bid_i.clone(), initials.clone()); v_i.update(cx, |this, cx| this.apply_profile_avatar(&bid, &val, cx)); }));
        let panel = v_stack(8.)
            .id("profile-avatar-popover").w(px(300.)).p(px(8.)).rounded(px(4.))
            .bg(theme.surface.to_hsla()).border_1().border_color(theme.rule_strong.to_hsla()).shadow(theme.shadow_sm.to_box_shadows()).occlude()
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| { this.state.close_profile_avatar_popover(); cx.notify(); }))
            .child(actions)
            .child(h_stack(6.).items_center()
                .child(div().flex_1().min_w_0().child(text_input(theme, &self.inputs.create_avatar_custom)))
                .child(btn(theme, "profile-avatar-apply", "Apply").secondary().sm().on_click(move |_, _, cx| {
                    let bid = bid_a.clone();
                    v_a.update(cx, |this, cx| {
                        let raw = this.inputs.create_avatar_custom.read(cx).value().to_string();
                        match resolve_avatar_input(&raw) { Ok(v) => this.apply_profile_avatar(&bid, &v, cx), Err(e) => this.fail(e, cx) }
                    });
                })));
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
        let (draft_agent, model_val, provider_val, effort_val, perm_val) = (bundle.draft.agent, bundle.draft.model.clone(), bundle.draft.provider.clone(), bundle.draft.effort.clone(), bundle.draft.permission.clone());
        let models = self.state.model_catalogs.get(&draft_agent).cloned().unwrap_or_default(); self.ensure_model_catalog(draft_agent);
        let model_choice_label = profile_model_label(draft_agent, &models, &model_val, &provider_val);
        let agent = agent_label(draft_agent);
        let role_line = if bot.role.trim().is_empty() { "No role set".into() } else { bot.role.clone() };
        let model_label = bot.model.as_deref().filter(|m| !m.trim().is_empty()).unwrap_or("default").to_string();
        let provider_label = bot.provider.as_deref().filter(|p| !p.trim().is_empty()).unwrap_or("default").to_string();
        let avatar = self.avatar(&bot.name, &bot.avatar, bot.accent_color, 48.);
        let avatar_open = self.state.profile_avatar_open;
        let avatar_btn = div().id("profile-avatar-button").flex_none().rounded_full().cursor_pointer()
            .border_1().border_color(if avatar_open { theme.accent_ring.to_hsla() } else { gpui::transparent_black() })
            .hover(move |s| s.border_color(theme.rule_strong.to_hsla())).tooltip(tooltip_builder("Change avatar"))
            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                let pos = w.mouse_position(); this.profile_avatar_anchor = (pos.x.as_f32().round() as i32, pos.y.as_f32().round() as i32);
                this.state.toggle_profile_avatar_popover(); this.profile_select = None; cx.notify();
            }))
            .child(avatar);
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
                    .child(avatar_btn)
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
        let model_btn = self.render_profile_select_button(theme, ProfileSelectKind::Model, &model_choice_label, cx);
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
                    .child(div().flex_1().min_w(px(200.)).child(FormField::new(theme, "MODEL").child(model_btn))),
            )
            .child(
                h_stack(10.).flex_wrap().items_start()
                    .child(div().w(px(160.)).flex_none().child(FormField::new(theme, "EFFORT").child(effort_btn)))
                    .child(div().w(px(160.)).flex_none().child(FormField::new(theme, "PERMISSION").child(perm_btn))),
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

        // Nightly Memory Tidy-up + Archive & Insights
        let (v_tt, v_tr, v_exp, v_imp, v_ins) = (
            cx.entity().clone(), cx.entity().clone(), cx.entity().clone(),
            cx.entity().clone(), cx.entity().clone(),
        );
        let bid_ins = bot.id.clone();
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

        let memory_section = self.render_memory_page(window, cx);
        let body = PageBody::new("bots-profile-scroll").children(vec![
            overview_card.into_any_element(),
            runtime_card.into_any_element(),
            ws_card.into_any_element(),
            tidy_card.into_any_element(),
            ops_card.into_any_element(),
            memory_section,
        ]);

        let mut root = v_stack(0.).relative().flex_1().min_h_0().min_w_0().child(header).child(body);
        if let Some((kind, x, y)) = self.profile_select { root = root.child(self.render_profile_select_popup(theme, kind, x, y, cx)); }
        if self.state.profile_avatar_open { let (x, y) = self.profile_avatar_anchor; root = root.child(self.render_profile_avatar_popover(theme, x, y, cx)); }
        root.into_any_element()
    }


    fn render_memory_snapshot_row(
        &mut self, theme: GraphiteTheme, bot_id: &str, snap: MemorySnapshot, now: u64, cx: &mut Context<Self>,
    ) -> AnyElement {
        let expanded = self.expanded_memory_snapshots.contains(&snap.id);
        let (v_toggle, sid_toggle) = (cx.entity().clone(), snap.id.clone());
        let chevron = if expanded { IconName::ChevronDown } else { IconName::ChevronRight };
        let header = h_stack(8.)
            .justify_between().items_center()
            .child(
                h_stack(6.).id(SharedString::from(format!("memory-snapshot-toggle-{}", snap.id))).flex_1().min_w_0().cursor_pointer()
                    .on_click(move |_, _, cx| {
                        v_toggle.update(cx, |this, cx| {
                            if !this.expanded_memory_snapshots.remove(&sid_toggle) {
                                this.expanded_memory_snapshots.insert(sid_toggle.clone());
                            }
                            cx.notify();
                        });
                    })
                    .child(icon_px(chevron, 12.).text_color(theme.fg_faint.to_hsla()))
                    .child(EllipsisLine::new(
                        format!("{} · {}", format_relative_time(Some(snap.created_at), now), snap.summary),
                        theme.type_scale.small, theme.fg.to_hsla(),
                    )),
            );
        let header = if snap.undone {
            header.child(
                div().flex_none().font_family(MONO_FONT_FAMILY).text_size(px(theme.type_scale.micro))
                    .text_color(theme.fg_faint.to_hsla()).child("Undone"),
            )
        } else {
            let (v_undo, sid_undo, bot_id_undo) = (cx.entity().clone(), snap.id.clone(), bot_id.to_string());
            header.child(
                btn(theme, SharedString::from(format!("memory-undo-{}", snap.id)), "Undo").ghost().sm()
                    .on_click(move |_, _, cx| {
                        let (sid, bid) = (sid_undo.clone(), bot_id_undo.clone());
                        v_undo.update(cx, |this, cx| {
                            match this.state.undo_memory_snapshot_action_with_bot(&bid, &sid) {
                                Ok(a) => this.dispatch(a, cx),
                                Err(e) => this.fail(e, cx),
                            }
                        });
                    }),
            )
        };
        let mut entry = v_stack(4.).w_full().child(header);
        if expanded {
            let (rows, total) = history_diff_preview(&snap.before_content, &snap.after_content);
            let mut diff_box = v_stack(2.).w_full().p(px(8.)).rounded(px(4.))
                .border_1().border_color(theme.rule.to_hsla())
                .bg(theme.canvas.to_hsla().opacity(0.55))
                .font_family(MONO_FONT_FAMILY).text_size(px(theme.type_scale.micro));
            if rows.is_empty() {
                diff_box = diff_box.child(div().text_color(theme.fg_faint.to_hsla()).child("No line-level changes."));
            }
            for (added, text) in rows {
                let color = if added { theme.ok } else { theme.danger };
                diff_box = diff_box.child(div().text_color(color.to_hsla()).child(text));
            }
            if total > MAX_HISTORY_DIFF_LINES {
                diff_box = diff_box.child(
                    div().text_color(theme.fg_faint.to_hsla())
                        .child(format!("… {} more changed line(s)", total - MAX_HISTORY_DIFF_LINES)),
                );
            }
            entry = entry.child(diff_box);
        }
        entry.into_any_element()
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

        let history = self.state.snapshot.memory_history.get(&bot.id).cloned().unwrap_or_default();
        let now = mt_plugin_bots::now_ms();
        let mut history_card = Card::new(theme)
            .gap(8.)
            .child(SectionHead::new(theme, "Tidy-up history").icon(icon_px(IconName::Clock, 14.)));
        if history.is_empty() {
            history_card = history_card.child(text_block(
                "No tidy-up snapshots yet. Runs that change MEMORY.md are kept here for preview and undo.",
                theme.type_scale.small, theme.fg_faint.to_hsla(),
            ));
        } else {
            history_card = history_card.child(Hairline::new(theme));
            for snap in history {
                history_card = history_card.child(self.render_memory_snapshot_row(theme, &bot.id, snap, now, cx));
            }
        }

        v_stack(18.).child(files_card).child(editor).child(memory_card).child(history_card).into_any_element()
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
    fn history_diff_preview_formats_and_caps_rows() {
        let (rows, total) = history_diff_preview("old\n", "new\n");
        assert_eq!(total, 2);
        assert_eq!(rows, vec![(false, "- old".to_string()), (true, "+ new".to_string())]);
        let after = (0..60).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let (rows, total) = history_diff_preview("", &after);
        assert_eq!(total, 60);
        assert_eq!(rows.len(), MAX_HISTORY_DIFF_LINES);
        assert!(rows[0].1.starts_with("+ "));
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

    #[test]
    fn avatar_popover_helpers_cycle_mascot_and_emoji() {
        let next = next_avatar_mascot("mascot:A1").expect("next mascot");
        assert_ne!(next, "mascot:A1");
        assert!(next.starts_with("mascot:"));
        assert_eq!(next_avatar_emoji("🤖"), "🦊");
        assert_eq!(next_avatar_emoji("not-an-emoji"), AVATAR_EMOJIS[0]);
        let backend = fixture_service();
        let state = BotsUiState::new(backend.snapshot());
        let bot_id = state.selected_bot_id.clone().expect("selected bot");
        let action = state.set_bot_avatar_action(&bot_id, &next).expect("avatar action");
        assert!(matches!(action, BotsAction::UpdateBot(_)));
    }
}
