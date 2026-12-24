//! Modular Bots workspace renderers (`sidebar`, `items`, `automations`,
//! `profile`, `mcp_skills`, `triggers_obs`, `modal_create`, `modals_ops`),
//! plus top-level banners, workspace stages, insights modal, and modal dispatcher.

mod automations;
mod items;
mod mcp_skills;
mod modal_create;
mod modals_ops;
mod profile;
mod sidebar;
mod triggers_obs;

use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, FontWeight, IntoElement, SharedString, Window};
use gpui_kit::assets::IconName;
use mt_gpui_ui::{
    h_stack, v_stack, Callout, CountBadge, EmptyState, ModalShell, PageBody, PageHeader, Tone,
};
use mt_plugin_bots::types::{BotAccentColor, BotAutomationProgressPhase};

use crate::actions::BotsAction;
use crate::chrome::{btn, icon_btn, icon_px};
use crate::events::BotsViewEvent;
use crate::model::format_relative_time;
use crate::state::{BotWorkspaceTab, ProfileSection};
use crate::view::BotsView;

pub(super) const AVATAR_EMOJIS: [&str; 8] = ["🤖", "🦊", "🧠", "🐙", "🐝", "🌱", "🚀", "🛠️"];

pub(crate) const ACCENT_COLORS: [(BotAccentColor, &str); 6] = [
    (BotAccentColor::Blue, "Blue"),
    (BotAccentColor::Amber, "Amber"),
    (BotAccentColor::Green, "Green"),
    (BotAccentColor::Purple, "Purple"),
    (BotAccentColor::Rose, "Rose"),
    (BotAccentColor::Teal, "Teal"),
];

pub(super) enum AvatarClipboardPayload { Bytes(Vec<u8>), Path(PathBuf) }

pub(super) fn avatar_clipboard_payload(item: &gpui::ClipboardItem) -> Option<AvatarClipboardPayload> {
    for entry in &item.entries {
        match entry {
            gpui::ClipboardEntry::Image(img) => return Some(AvatarClipboardPayload::Bytes(img.bytes.clone())),
            gpui::ClipboardEntry::ExternalPaths(paths) => if let Some(p) = paths.paths().first() { return Some(AvatarClipboardPayload::Path(p.clone())); }
            _ => {}
        }
    }
    None
}

pub(super) fn pick_avatar_file() -> Option<PathBuf> {
    rfd::FileDialog::new().add_filter("Images", &["png", "jpg", "jpeg", "webp", "gif", "avif", "bmp"]).pick_file()
}

pub(super) fn looks_like_avatar_image_path(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "avif" | "bmp"
    )
}

impl BotsView {
    pub(crate) fn apply_create_avatar_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.state.apply_create_avatar_upload(crate::model::crop_avatar_file(&path));
        cx.notify();
    }

    pub(crate) fn apply_edit_avatar_result(&mut self, bot_id: &str, result: Result<String, String>, cx: &mut Context<Self>) {
        if result.is_ok() { self.state.edit_avatar_undo = self.state.selected_bot().map(|b| b.avatar.clone()); }
        if let Some(Ok(url)) = self.state.apply_edit_avatar_upload(result) {
            match self.state.set_bot_avatar_action(bot_id, &url) {
                Ok(a) => self.dispatch(a, cx),
                Err(err) => { self.state.edit_avatar_status = Some(err); self.state.edit_avatar_error = true; }
            }
        }
        cx.notify();
    }

    pub(crate) fn apply_edit_avatar_path(&mut self, bot_id: &str, path: PathBuf, cx: &mut Context<Self>) {
        self.apply_edit_avatar_result(bot_id, crate::model::crop_avatar_file(&path), cx);
    }

    pub(crate) fn render_banners(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let mut column = v_stack(4.).flex_none().px(px(14.)).pt(px(8.));
        let mut any = false;

        if let Some(err) = self.state.error.clone() {
            any = true;
            column = column.child(Callout::new(theme, Tone::Danger, format!("Error: {err}")).icon(icon_px(IconName::TriangleAlert, 13.)));
        }
        if let Some(notice) = self.state.notice.clone() {
            any = true;
            let dismiss = icon_btn(theme, "bots-notice-dismiss", IconName::X, "Dismiss")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| { this.state.notice = None; cx.notify(); }));
            column = column.child(Callout::new(theme, Tone::Accent, notice).action(dismiss));
        }
        for limit in self.state.snapshot.usage_limits.clone() {
            any = true;
            let (target, v_clr) = (limit.target_id.clone(), cx.entity().clone());
            let who = if limit.bot_id.is_some() { "bot session" } else { &limit.target_id };
            let msg = format!(
                "Usage limit ({}) for {who} · resumes {} · {}",
                limit.agent.as_str(),
                format_relative_time(Some(limit.effective_resume_at()), mt_plugin_bots::now_ms()),
                limit.reason,
            );
            column = column.child(
                Callout::new(theme, Tone::Warn, msg).action(
                    btn(theme, SharedString::from(format!("clear-limit-{}", limit.target_id)), "Clear limit").sm().on_click(move |_, _, cx| {
                        let t = target.clone();
                        v_clr.update(cx, |this, cx| this.dispatch(BotsAction::ClearUsageLimit { target_id: t }, cx));
                    }),
                ),
            );
        }
        if let Some(p) = self.state.active_progress(None).cloned() {
            any = true;
            let phase = match p.phase {
                BotAutomationProgressPhase::Starting => "Starting",
                BotAutomationProgressPhase::Streaming => "Streaming",
                BotAutomationProgressPhase::Retrying => "Retrying",
                BotAutomationProgressPhase::Finished => "Finished",
                BotAutomationProgressPhase::Failed => "Failed",
            };
            let tail = p.text_preview.map(|t| format!(" — {}", t.chars().take(140).collect::<String>())).unwrap_or_default();
            column = column.child(Callout::new(
                theme, Tone::Accent,
                format!("Automation {phase} · attempt {}/{} {}{tail}", p.attempt, p.max_attempts, p.status_line.unwrap_or_default()),
            ));
        }
        if let Some(bot_id) = self.state.selected_bot_id.clone() {
            let held = self.state.held_deliveries_for_bot(&bot_id).len();
            if held > 0 {
                any = true;
                let (v_rel, v_clr) = (cx.entity().clone(), cx.entity().clone());
                column = column.child(
                    Callout::new(theme, Tone::Neutral, format!("{held} held answer(s) waiting for batch release")).action(
                        h_stack(4.)
                            .child(btn(theme, "held-release", "Release all").sm().on_click(move |_, _, cx| {
                                v_rel.update(cx, |this, cx| match this.state.release_held_action() { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                            }))
                            .child(btn(theme, "held-clear", "Clear all").ghost().sm().on_click(move |_, _, cx| {
                                v_clr.update(cx, |this, cx| match this.state.clear_held_action() { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                            })),
                    ),
                );
            }
        }
        if any { column.into_any_element() } else { div().into_any_element() }
    }

    pub(crate) fn render_workspace_stage(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        if self.state.selected_bot().is_none() {
            return div()
                .flex_1().min_w_0().flex().items_center().justify_center()
                .text_size(px(theme.type_scale.body)).text_color(theme.fg_faint.to_hsla())
                .child("Select or create a bot to get started")
                .into_any_element();
        }
        match self.state.workspace_tab {
            BotWorkspaceTab::Chat => self.render_chat_stage(window, cx),
            BotWorkspaceTab::Items => self.render_tasks_tab(window, cx),
            BotWorkspaceTab::Automations => self.render_automations_workspace(window, cx),
            BotWorkspaceTab::Profile => self.render_profile_workspace(window, cx),
        }
    }

    fn render_chat_stage(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(bot) = self.state.selected_bot().cloned() else { return div().flex_1().into_any_element(); };
        let active_thread = self.state.bot_projection(&bot.id, mt_plugin_bots::now_ms()).and_then(|p| p.active_session().cloned());

        let embedded = if let (Some(renderer), Some(session)) = (self.chat_slot_renderer.clone(), active_thread.as_ref()) {
            renderer(&bot.id, &session.id, window, cx)
        } else {
            None
        };
        if let Some(chat_el) = embedded {
            return div().flex_1().min_h_0().min_w_0().flex().flex_col().child(chat_el).into_any_element();
        }
        if let Some(view) = self.chat_body.clone() {
            return div().flex_1().min_h_0().min_w_0().flex().flex_col().child(view).into_any_element();
        }

        let subtitle = match active_thread.as_ref() {
            Some(s) => format!("Active thread: {} · {} — start chatting or create a new thread.", s.title, s.agent.as_str()),
            None => "Start a new chat thread with this bot.".into(),
        };
        let mut actions = h_stack(8.);
        if let Some(s) = active_thread.as_ref() {
            let (bid, sid, v_op) = (bot.id.clone(), s.id.clone(), cx.entity().clone());
            actions = actions.child(btn(theme, "bots-chat-stage-open", "Open thread").primary().on_click(move |_, _, cx| {
                let (b, s) = (bid.clone(), sid.clone());
                v_op.update(cx, |this, cx| {
                    this.dispatch(BotsAction::SelectSession { bot_id: b.clone(), session_id: s.clone() }, cx);
                    this.emit(BotsViewEvent::OpenBotChat { bot_id: b, session_id: s });
                    this.flush_view_events();
                    cx.notify();
                });
            }));
        }
        let (bid_new, v_new) = (bot.id.clone(), cx.entity().clone());
        let new_btn = btn(theme, "bots-chat-stage-new", "+ New chat")
            .kind(if active_thread.is_some() { mt_gpui_ui::ButtonKind::Secondary } else { mt_gpui_ui::ButtonKind::Primary })
            .on_click(move |_, _, cx| {
                let id = bid_new.clone();
                v_new.update(cx, |this, cx| this.dispatch(BotsAction::CreateSession { bot_id: id, title: None, agent: None }, cx));
            });
        v_stack(10.)
            .flex_1().min_h_0().min_w_0().items_center().justify_center().p(px(24.))
            .child(EmptyState::new(theme, bot.name, subtitle).icon(icon_px(IconName::MessageSquare, 22.)))
            .child(actions.child(new_btn))
            .into_any_element()
    }

    fn render_automations_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(bot) = self.state.selected_bot().cloned() else { return div().flex_1().into_any_element(); };
        let autos = self.state.bot_automations();
        let enabled = autos.iter().filter(|a| a.enabled).count();
        let (bid, v_ins, v_new) = (bot.id.clone(), cx.entity().clone(), cx.entity().clone());

        let header = PageHeader::new(theme, "Automations")
            .count(autos.len())
            .subtitle(format!("{enabled} active · scheduled prompts and local triggers for {}", bot.name))
            .action(btn(theme, "automations-open-insights", "Insights").ghost().sm().on_click(move |_, _, cx| {
                let id = bid.clone();
                v_ins.update(cx, |this, cx| {
                    this.state.open_insights_modal(Some(id));
                    let d = this.state.observability_days;
                    this.dispatch(BotsAction::LoadObservability { days: Some(d) }, cx);
                });
            }))
            .action(btn(theme, "automations-new-btn", "+ New automation").primary().sm().on_click(move |_, w, cx| {
                v_new.update(cx, |this, cx| { this.state.start_new_automation(); this.sync_automation_inputs(w, cx); cx.notify(); });
            }));

        let runs_section = self.render_runs_tab(window, cx);
        let triggers_section = self.render_triggers_tab(window, cx);
        v_stack(0.)
            .flex_1().min_h_0().min_w_0()
            .child(header)
            .child(PageBody::new("bots-automations-scroll").children(vec![runs_section, triggers_section]))
            .into_any_element()
    }

    fn render_profile_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(bot) = self.state.selected_bot().cloned() else { return div().flex_1().into_any_element(); };
        let (skills_count, mcp_count) = (self.state.skills.len(), self.state.mcp_servers.len());
        let (hover_bg, hover_fg, rule) = (theme.row_hover.to_hsla(), theme.fg.to_hsla(), theme.rule.to_hsla());

        let mut subnav = h_stack(4.)
            .id("bots-profile-subnav").flex_none().px(px(14.)).py(px(8.))
            .border_b_1().border_color(rule).bg(theme.surface.to_hsla());
        for section in ProfileSection::ALL {
            let active = self.state.profile_section == section;
            let icon = match section { ProfileSection::Overview => IconName::User, ProfileSection::Skills => IconName::Sparkles, ProfileSection::Mcp => IconName::Wrench };
            let badge = match section { ProfileSection::Overview => None, ProfileSection::Skills => (skills_count > 0).then_some(skills_count), ProfileSection::Mcp => (mcp_count > 0).then_some(mcp_count) };
            let bot_id = bot.id.clone();
            let item = h_stack(5.)
                .id(SharedString::from(format!("bots-profile-subnav-{}", section.label().to_lowercase())))
                .h(px(26.)).px(px(9.)).rounded(px(4.)).border_1()
                .border_color(if active { theme.tab_active_ring.to_hsla() } else { gpui::transparent_black() })
                .bg(if active { theme.tab_active.to_hsla() } else { gpui::transparent_black() })
                .text_size(px(theme.type_scale.small)).font_weight(FontWeight::MEDIUM)
                .text_color(if active { theme.fg } else { theme.fg_faint }.to_hsla())
                .cursor_pointer()
                .when(!active, |el| el.hover(move |s| s.bg(hover_bg).border_color(rule).text_color(hover_fg)))
                .child(icon_px(icon, 13.).text_color(if active { theme.accent } else { theme.fg_faint }.to_hsla()))
                .child(section.label())
                .when_some(badge, |el, n| el.child(CountBadge::new(theme, n)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.state.select_profile_section(section);
                    match section {
                        ProfileSection::Overview => if this.state.profile.is_none() { this.dispatch(BotsAction::LoadProfile { bot_id: bot_id.clone() }, cx); }
                        ProfileSection::Skills => if this.state.skills.is_empty() { this.dispatch(BotsAction::LoadSkills { bot_id: bot_id.clone() }, cx); }
                        ProfileSection::Mcp => if this.state.mcp_servers.is_empty() { this.dispatch(BotsAction::LoadMcp { bot_id: bot_id.clone() }, cx); }
                    }
                    cx.notify();
                }));
            subnav = subnav.child(item);
        }

        let content = match self.state.profile_section {
            ProfileSection::Overview => self.render_profile_page(window, cx),
            ProfileSection::Skills => self.render_skills_tab(window, cx),
            ProfileSection::Mcp => self.render_mcp_tab(window, cx),
        };
        v_stack(0.).flex_1().min_h_0().min_w_0().child(subnav).child(content).into_any_element()
    }

    pub(crate) fn render_insights_modal(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let obs = self.render_observability_tab(cx);
        let v_cl = cx.entity().clone();
        ModalShell::new(theme, "bots-insights-modal", "Bot Insights")
            .width(660.)
            .max_height(680.)
            .on_close(move |_, _, cx| v_cl.update(cx, |this, cx| { this.state.close_insights_modal(); cx.notify(); }))
            .body(div().h(px(560.)).flex().flex_col().child(obs))
            .into_any_element()
    }

    pub(crate) fn render_modals(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.state.create_open { return Some(self.render_create_modal(window, cx)); }
        if self.state.edit_open { return Some(self.render_edit_modal(window, cx)); }
        if self.state.delete_modal.is_some() { return Some(self.render_delete_modal(cx)); }
        if self.state.import.open { return Some(self.render_import_modal(cx)); }
        if self.state.export_open { return Some(self.render_export_modal(window, cx)); }
        if self.state.takeover.is_some() { return Some(self.render_takeover_modal(window, cx)); }
        if self.state.run_transcript.is_some() { return Some(self.render_transcript_drawer(cx)); }
        if self.state.insights_open { return Some(self.render_insights_modal(cx)); }
        None
    }
}
