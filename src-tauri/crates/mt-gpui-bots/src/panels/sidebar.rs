//! Bots sidebar renderer for the host-embedded section, built on `mt_gpui_ui`.

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, ClickEvent, Context, ElementId, FontWeight, Hsla, IntoElement,
    MouseButton, MouseDownEvent, SharedString,
};
use gpui_kit::assets::IconName;
use mt_gpui_theme::gpui_compat::tooltip_builder;
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::{h_stack, status_dot_color, v_stack, EllipsisLine, PillBadge, StatusDot, Tone};
use mt_plugin_bots::types::{BotAccentColor, BotRecord, BotSessionRecord, BotSessionSource, BotStatus};

use crate::actions::BotsAction;
use crate::chrome::{icon_btn, icon_px};
use crate::events::BotsViewEvent;
use crate::forms::BotWorker;
use crate::projection::{BotThreadProjection, ProjectedBotThread};
use crate::state::BotWorkspaceTab;
use crate::view::{accent_hsla, render_avatar_inner, BotsView};

fn sidebar_thread_is_active(selected: bool, active_surface: bool, active_session_id: Option<&str>, session_id: &str) -> bool {
    selected && active_surface && active_session_id == Some(session_id)
}

fn sidebar_bot_session(bot: &BotRecord) -> Option<(String, String)> {
    BotThreadProjection::from_parts(bot, &[], &[], &std::collections::BTreeMap::new(), 0)
        .active_session()
        .map(|s| (s.id.clone(), s.session_id.clone()))
}

fn worker_hint(label: &'static str, color: Hsla) -> AnyElement {
    div()
        .flex_none().px(px(5.)).rounded(px(3.)).border_1()
        .border_color(color.opacity(0.36)).bg(color.opacity(0.14))
        .text_size(px(9.5)).font_weight(FontWeight::SEMIBOLD).text_color(color)
        .child(label)
        .into_any_element()
}

fn sidebar_thread_close_button(
    theme: GraphiteTheme,
    bot_id: String,
    session_id: String,
    hover_group: SharedString,
    active: bool,
    tooltip: &'static str,
    cx: &mut Context<BotsView>,
) -> AnyElement {
    let hover_bg = theme.row_hover.to_hsla();
    div()
        .id(ElementId::Name(SharedString::from(format!("sidebar-thread-close-{session_id}"))))
        .flex_none().flex().items_center().justify_center().size(px(16.)).rounded(px(4.))
        .cursor_pointer()
        .opacity(if active { 0.85 } else { 0.0 })
        .group_hover(hover_group, |s| s.opacity(1.0))
        .hover(move |s| s.bg(hover_bg))
        .tooltip(tooltip_builder(tooltip))
        .child(icon_px(IconName::X, 11.).text_color(theme.fg_faint.to_hsla()))
        .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.close_bot_session(&bot_id, &session_id, cx);
        }))
        .into_any_element()
}

fn sidebar_thread_tooltip(session: &BotSessionRecord) -> &'static str {
    if session.source == BotSessionSource::Task { "Close task" } else { "Close chat" }
}

#[cfg(test)]
pub(crate) fn sidebar_thread_dot_color(
    theme: GraphiteTheme,
    session: &BotSessionRecord,
    activity: &crate::events::ThreadActivity,
    active_online: bool,
) -> Hsla {
    let is_task = session.source == BotSessionSource::Task || session.worker_status.is_some();
    let dot = crate::projection::compute_thread_dot(is_task, session.worker_status.as_deref(), activity);
    crate::projection::thread_dot_hsla(theme, dot, is_task, active_online, true, false)
        .unwrap_or_else(|| theme.fg_faint.to_hsla())
}

impl BotsView {
    pub(crate) fn avatar(&mut self, name: &str, avatar: &str, accent: BotAccentColor, size: f32) -> AnyElement {
        render_avatar_inner(self.theme, &mut self.avatar_cache, name, avatar, accent_hsla(accent), size)
    }

    pub(crate) fn select_bot_and_load(&mut self, bot_id: &str, cx: &mut Context<Self>) {
        if self.state.select_bot(bot_id) {
            self.synced_profile_key = None;
            self.selected_purpose = 0;
            self.synced_knowledge_key = None;
            for action in crate::actions::load_actions_for_bot(bot_id) { self.dispatch(action, cx); }
            cx.notify();
        }
    }

    fn open_bot_from_sidebar(&mut self, bot_id: &str, cx: &mut Context<Self>) {
        self.select_bot_and_load(bot_id, cx);
        self.state.select_workspace_tab(BotWorkspaceTab::Chat);
        if let Some((record_id, _)) = self.state.selected_bot().and_then(sidebar_bot_session) {
            self.dispatch(BotsAction::SelectSession { bot_id: bot_id.into(), session_id: record_id.clone() }, cx);
            self.emit(BotsViewEvent::OpenBotChat { bot_id: bot_id.into(), session_id: record_id });
        } else {
            self.emit(BotsViewEvent::OpenBotsTab);
        }
        self.flush_view_events();
        cx.notify();
    }

    fn render_sidebar_worker_row(&self, worker: &BotWorker, theme: GraphiteTheme, cx: &mut Context<Self>) -> AnyElement {
        let waiting_answer = worker.status == "waiting_answer";
        let running = worker.status == "running";
        let needs_approval = worker.waiting_approval && (running || waiting_answer);
        let stalled = worker.stalled && running;
        let name = if worker.title.trim().is_empty() { worker.id.clone() } else { worker.title.clone() };
        let (hover_bg, hover_fg) = (theme.row_hover.to_hsla(), theme.fg.to_hsla());

        let leading = if waiting_answer {
            div()
                .flex().items_center().justify_center().size(px(12.)).rounded_full()
                .bg(theme.warn.to_hsla().opacity(0.2)).text_size(px(9.)).font_weight(FontWeight::BOLD)
                .text_color(theme.warn.to_hsla()).child("?").into_any_element()
        } else {
            let dot = if needs_approval { theme.warn.to_hsla() }
                else { status_dot_color(&theme, Some(&worker.status)).unwrap_or_else(|| theme.fg_faint.to_hsla()) };
            StatusDot::new(dot).into_any_element()
        };

        let mut row = h_stack(6.)
            .id(ElementId::Name(SharedString::from(format!("bot-worker-{}", worker.id))))
            .h(px(24.)).px(px(7.)).rounded(px(3.)).border_1().border_color(gpui::transparent_black())
            .text_color(theme.fg_dim.to_hsla()).cursor_pointer()
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .child(leading)
            .child(div().flex_1().min_w_0().child(EllipsisLine::new(name, 11.5, theme.fg_dim.to_hsla()).weight(FontWeight::MEDIUM)));
        if needs_approval { row = row.child(worker_hint("Approve", theme.warn.to_hsla())); }
        else if waiting_answer { row = row.child(worker_hint("Ask", theme.warn.to_hsla())); }
        else if stalled { row = row.child(worker_hint("Stall", theme.danger.to_hsla())); }

        let worker_id = worker.id.clone();
        row.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.emit(BotsViewEvent::OpenWorker { worker_id: worker_id.clone() });
            this.flush_view_events();
            cx.notify();
        })).into_any_element()
    }

    fn render_sidebar_thread_row(
        &self,
        bot_id: &str,
        thread: &ProjectedBotThread,
        active_thread: bool,
        theme: GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let session = &thread.session;
        let dot_color = crate::projection::thread_dot_hsla(theme, thread.dot, thread.is_task, false, true, false)
            .unwrap_or_else(|| theme.fg_faint.to_hsla());
        let hover_group = SharedString::from(format!("sidebar-thread-hover-{}", session.id));
        let hover_bg = theme.row_hover.to_hsla();
        let (row_bot, sid_alias) = (bot_id.to_string(), session.id.clone());

        let mut row = h_stack(5.)
            .id(ElementId::Name(SharedString::from(format!("sidebar-thread-{}", session.id))))
            .group(hover_group.clone())
            .h(px(24.)).px(px(5.)).rounded(px(4.)).cursor_pointer()
            .when(active_thread, |el| el.bg(theme.session_active.to_hsla()))
            .when(!active_thread, |el| el.hover(move |s| s.bg(hover_bg)))
            .child(StatusDot::new(dot_color))
            .child(div().flex_1().min_w_0().child(
                EllipsisLine::new(thread.display_title.clone(), 11.5, if active_thread { theme.fg } else { theme.fg_dim }.to_hsla()),
            ));

        if thread.closable {
            let (mid_bot, mid_rec) = (bot_id.to_string(), session.id.clone());
            row = row
                .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.close_bot_session(&mid_bot, &mid_rec, cx);
                }))
                .child(sidebar_thread_close_button(theme, bot_id.into(), session.id.clone(), hover_group, active_thread, sidebar_thread_tooltip(session), cx));
        }

        row.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.select_bot_and_load(&row_bot, cx);
            this.state.select_workspace_tab(BotWorkspaceTab::Chat);
            this.dispatch(BotsAction::SelectSession { bot_id: row_bot.clone(), session_id: sid_alias.clone() }, cx);
            this.emit(BotsViewEvent::OpenBotChat { bot_id: row_bot.clone(), session_id: sid_alias.clone() });
            this.flush_view_events();
            cx.notify();
        })).into_any_element()
    }

    pub(crate) fn render_embedded_sidebar(&mut self, active_surface: bool, groups_active: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let bots = self.state.visible_bots();
        let now = mt_plugin_bots::now_ms();
        let collapsed = self.host_collapsed;
        let selected_id = self.state.selected_bot_id.clone();
        let needs_total = self.state.needs_you_count(None, now);
        let hover_bg = theme.row_hover.to_hsla();

        let header_toggle = h_stack(6.)
            .id("bots-host-toggle").flex_1().min_w_0().h(px(24.)).px(px(4.)).rounded(px(4.))
            .cursor_pointer().hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| { this.host_collapsed = !this.host_collapsed; cx.notify(); }))
            .child(icon_px(if collapsed { IconName::ChevronRight } else { IconName::ChevronDown }, 12.).text_color(theme.fg_faint.to_hsla()))
            .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg_dim.to_hsla()).child("Bots"))
            .when(needs_total > 0, |el| el.child(PillBadge::new(theme, format!("{needs_total} Needs you"), Tone::Danger)));

        let (v_ins, v_imp, v_new) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let header = h_stack(2.)
            .flex_none().justify_between().h(px(32.)).px(px(6.))
            .child(header_toggle)
            .child(
                h_stack(1.).flex_none()
                    .child(icon_btn(theme, "bots-host-insights", IconName::Lightbulb, "Bot insights").on_click(move |_, _, cx| {
                        v_ins.update(cx, |this, cx| {
                            this.emit(BotsViewEvent::OpenBotsTab);
                            this.flush_view_events();
                            this.state.open_insights_modal(this.state.selected_bot_id.clone());
                            let days = this.state.observability_days;
                            this.dispatch(BotsAction::LoadObservability { days: Some(days) }, cx);
                        });
                    }))
                    .child(icon_btn(theme, "bots-host-import", IconName::Import, "Import bot").on_click(move |_, _, cx| {
                        v_imp.update(cx, |this, cx| {
                            this.emit(BotsViewEvent::OpenBotsTab);
                            this.flush_view_events();
                            this.state.import.open = true;
                            cx.notify();
                        });
                    }))
                    .child(icon_btn(theme, "bots-host-create", IconName::Plus, "New bot").on_click(move |_, _, cx| {
                        v_new.update(cx, |this, cx| {
                            this.emit(BotsViewEvent::OpenBotsTab);
                            this.flush_view_events();
                            this.state.open_create_modal();
                            cx.notify();
                        });
                    })),
            );

        let mut body = v_stack(1.).px(px(6.)).pb(px(6.));
        if bots.is_empty() {
            body = body.child(
                h_stack(6.)
                    .id("bots-host-empty-create").justify_center().h(px(30.)).rounded(px(5.))
                    .border_1().border_color(theme.rule.to_hsla()).cursor_pointer()
                    .text_size(px(12.)).text_color(theme.fg_dim.to_hsla())
                    .hover(move |s| s.bg(hover_bg).text_color(theme.fg.to_hsla()))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.emit(BotsViewEvent::OpenBotsTab);
                        this.flush_view_events();
                        this.state.open_create_modal();
                        cx.notify();
                    }))
                    .child(icon_px(IconName::Plus, 12.))
                    .child("Create your first bot"),
            );
        }

        for bot in bots {
            let selected = active_surface && selected_id.as_deref() == Some(bot.id.as_str());
            let active = bot.status == BotStatus::Active;
            let needs_you = self.state.needs_you_count(Some(&bot.id), now);
            let accent = accent_hsla(bot.accent_color);
            let avatar = self.avatar(&bot.name, &bot.avatar, bot.accent_color, 26.);
            let role = if bot.role.trim().is_empty() { bot.agent.as_str().to_string() } else { bot.role.clone() };
            let bot_id = bot.id.clone();
            let status_dot = if !active { theme.fg_faint } else if needs_you > 0 { theme.danger } else { theme.ok }.to_hsla();

            let row = h_stack(8.)
                .id(ElementId::Name(SharedString::from(format!("bot-row-{}", bot.id))))
                .relative().min_h(px(42.)).px(px(6.)).py(px(4.)).rounded(px(5.)).cursor_pointer()
                .when(selected, |el| el.bg(theme.session_active.to_hsla()).child(
                    div().absolute().left(px(0.)).top(px(5.)).bottom(px(5.)).w(px(2.)).rounded_full().bg(accent),
                ))
                .when(!selected, |el| el.hover(move |s| s.bg(hover_bg)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.open_bot_from_sidebar(&bot_id, cx)))
                .child(avatar)
                .child(
                    v_stack(1.).flex_1().min_w_0()
                        .child(
                            h_stack(4.)
                                .child(div().flex_1().min_w_0().child(EllipsisLine::new(bot.name.clone(), 12.5, theme.fg.to_hsla()).semibold()))
                                .when(needs_you > 0, |el| el.child(PillBadge::new(theme, format!("{needs_you}"), Tone::Danger))),
                        )
                        .child(EllipsisLine::new(role, 11., theme.fg_dim.to_hsla())),
                )
                .child(StatusDot::new(status_dot));
            body = body.child(row);

            if let Some(proj) = self.state.bot_projection(&bot.id, now) {
                let active_sid = proj.active_session_id.as_deref();
                if !proj.sidebar_threads.is_empty() {
                    let rows = proj.sidebar_threads.iter().map(|t| {
                        let is_act = sidebar_thread_is_active(selected, active_surface, active_sid, &t.session.id);
                        self.render_sidebar_thread_row(&bot.id, t, is_act, theme, cx)
                    }).collect::<Vec<_>>();
                    body = body.child(v_stack(1.).pl(px(28.)).pr(px(2.)).pb(px(4.)).children(rows));
                }
                if !proj.sidebar_workers.is_empty() {
                    let rows = proj.sidebar_workers.iter().map(|w| self.render_sidebar_worker_row(w, theme, cx)).collect::<Vec<_>>();
                    body = body.child(v_stack(1.).ml(px(18.)).pl(px(8.)).mb(px(4.)).border_l_1().border_color(theme.rule.to_hsla()).children(rows));
                }
            }
        }

        if let Some(groups) = self.groups_sidebar.clone() {
            let section = groups.update(cx, |v, cx| v.render_sidebar_section_active(groups_active, cx));
            body = body.child(div().mt(px(4.)).pt(px(6.)).border_t_1().border_color(theme.rule.to_hsla()).child(section));
        }

        v_stack(0.).flex_none().child(header).when(!collapsed, |el| el.child(body)).into_any_element()
    }
}

#[cfg(test)]
mod sidebar_target_tests {
    use super::*;
    use mt_plugin_bots::types::BotAgent;

    #[test]
    fn sidebar_bot_session_prefers_active_thread_and_falls_back_to_first() {
        let snapshot = crate::headless::fixture_snapshot();
        let bot = snapshot.bots.iter().find(|b| !b.sessions.is_empty()).expect("fixture has a bot with sessions");
        let mut chosen = bot.clone();
        chosen.active_session_id = Some(bot.sessions.last().unwrap().id.clone());
        let target = sidebar_bot_session(&chosen).expect("session target");
        assert_eq!(target.0, bot.sessions.last().unwrap().id);
        assert_eq!(target.1, bot.sessions.last().unwrap().session_id);
        chosen.active_session_id = Some("missing".into());
        let fallback = sidebar_bot_session(&chosen).expect("fallback session");
        assert_eq!(fallback.0, bot.sessions.first().unwrap().id);
        assert_eq!(fallback.1, bot.sessions.first().unwrap().session_id);
    }

    #[test]
    fn active_thread_highlight_requires_active_surface_and_selected_bot() {
        assert!(sidebar_thread_is_active(true, true, Some("s1"), "s1"));
        assert!(!sidebar_thread_is_active(false, true, Some("s1"), "s1"));
        assert!(!sidebar_thread_is_active(true, false, Some("s1"), "s1"));
        assert!(!sidebar_thread_is_active(true, true, Some("s1"), "s2"));
        assert!(!sidebar_thread_is_active(true, true, None, "s1"));
    }

    fn make_session(source: BotSessionSource, worker_status: Option<&str>) -> BotSessionRecord {
        BotSessionRecord {
            id: "bsess-test".into(), bot_id: "bot-test".into(), title: "Test thread".into(),
            agent: BotAgent::Pi, session_id: "sess-test".into(), created_at: 1, updated_at: 1,
            source, title_auto: None, automation_id: None, archived: false,
            worker_id: worker_status.map(|_| "wrk-test".into()),
            worker_status: worker_status.map(str::to_string),
            parent_session_id: None, worktree_path: None, cwd: None, extra: Default::default(),
        }
    }

    #[test]
    fn sidebar_task_thread_dot_color_matches_worker_status_and_is_not_grey_when_running() {
        let theme = GraphiteTheme::dark();
        let idle = crate::events::ThreadActivity::default();
        let running = make_session(BotSessionSource::Task, Some("running"));
        assert_eq!(sidebar_thread_dot_color(theme, &running, &idle, false), theme.accent.to_hsla());
        assert_ne!(sidebar_thread_dot_color(theme, &running, &idle, false), theme.fg_faint.to_hsla());
        assert_eq!(sidebar_thread_dot_color(theme, &running, &idle, true), theme.accent.to_hsla());
        assert_eq!(sidebar_thread_dot_color(theme, &make_session(BotSessionSource::Task, Some("waiting_answer")), &idle, false), theme.warn.to_hsla());
        assert_eq!(sidebar_thread_dot_color(theme, &make_session(BotSessionSource::Task, Some("waiting")), &idle, false), theme.warn.to_hsla());
        assert_eq!(sidebar_thread_dot_color(theme, &make_session(BotSessionSource::Task, Some("completed")), &idle, false), theme.ok.to_hsla());
        assert_eq!(sidebar_thread_dot_color(theme, &make_session(BotSessionSource::Task, Some("failed")), &idle, false), theme.danger.to_hsla());
        assert_eq!(sidebar_thread_dot_color(theme, &make_session(BotSessionSource::Task, Some("cancelled")), &idle, false), theme.fg_faint.to_hsla());
    }

    #[test]
    fn sidebar_static_chat_and_main_rows_keep_restrained_dot_colors() {
        let theme = GraphiteTheme::dark();
        let idle = crate::events::ThreadActivity::default();
        let working = crate::events::ThreadActivity { working: true, attention: false };
        let attention = crate::events::ThreadActivity { working: false, attention: true };
        let chat = make_session(BotSessionSource::Chat, None);
        assert_eq!(sidebar_thread_dot_color(theme, &chat, &idle, false), theme.fg_faint.to_hsla());
        assert_eq!(sidebar_thread_dot_color(theme, &chat, &idle, true), theme.ok.to_hsla());
        assert_eq!(sidebar_thread_dot_color(theme, &chat, &working, false), theme.accent.to_hsla());
        assert_eq!(sidebar_thread_dot_color(theme, &chat, &attention, false), theme.danger.to_hsla());
    }
}
