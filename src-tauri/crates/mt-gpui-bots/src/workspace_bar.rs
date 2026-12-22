//! Bot workspace chrome: title-bar thread strip (`render_titlebar_threads`) and
//! 36px sub-view bar (`render_workspace_topbar`) built on `mt_gpui_ui`.

use gpui::prelude::*;
use gpui::{
    anchored, deferred, div, point, px, Anchor, AnyElement, ClickEvent, Context, FontWeight,
    IntoElement, MouseButton, MouseDownEvent, SharedString,
};
use gpui_kit::assets::IconName;
use mt_gpui_theme::gpui_compat::tooltip_builder;
use mt_gpui_theme::{tab_chip_new_button, tab_strip, GraphiteTheme};
use mt_gpui_ui::{h_stack, v_stack, ActionChip, CountBadge, Hairline, IconButton, Tone};
use mt_plugin_bots::types::{BotAgent, BotStatus};

use crate::actions::BotsAction;
use crate::chrome::{icon_px, BotsResponsiveLayout};
use crate::state::BotWorkspaceTab;
use crate::thread_tab::{render_thread_tab, ThreadTabArgs};
use crate::view::{BotsView, TopBarMenu};

pub(crate) fn agent_display_name(agent: BotAgent) -> &'static str {
    match agent { BotAgent::Claude => "Claude", BotAgent::Codex => "Codex", BotAgent::Pi => "Pi" }
}

fn menu_row(
    theme: GraphiteTheme,
    id: &'static str,
    label: impl Into<SharedString>,
    right: Option<SharedString>,
    danger: bool,
) -> gpui::Stateful<gpui::Div> {
    let hover_bg = if danger { theme.danger.to_hsla().opacity(0.12) } else { theme.row_hover.to_hsla() };
    let fg = if danger { theme.danger } else { theme.fg }.to_hsla();
    let mut row = h_stack(8.)
        .id(id).h(px(26.)).px(px(8.)).rounded(px(4.)).justify_between().cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .child(div().text_size(px(theme.type_scale.small)).text_color(fg).child(label.into()));
    if let Some(meta) = right {
        row = row.child(div().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(meta));
    }
    row
}

impl BotsView {
    /// The bot's thread strip, rendered by the host in the window title bar.
    pub fn render_titlebar_threads(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(bot) = self.state.selected_bot().cloned() else { return div().into_any_element(); };
        let Some(projection) = self.state.bot_projection(&bot.id, mt_plugin_bots::now_ms()) else {
            return div().into_any_element();
        };
        let active_session = projection.active_session().cloned();

        let mut strip = tab_strip(SharedString::from("bots-titlebar-threads"));
        for thread in &projection.tab_threads {
            let selected = self.state.workspace_tab == BotWorkspaceTab::Chat && thread.is_active;
            let agent_tag = (thread.session.agent != bot.agent).then(|| agent_display_name(thread.session.agent));
            strip = strip.child(render_thread_tab(ThreadTabArgs {
                theme, bot_id: &bot.id, record_id: &thread.session.id, title: &thread.display_title,
                is_automation: thread.is_automation, agent_tag, selected, is_main: thread.is_main,
                is_task: thread.is_task, archived: thread.session.archived, dot: thread.dot,
                closable: thread.closable,
            }, cx));
        }

        strip = strip.child(
            tab_chip_new_button(&theme, SharedString::from("bots-topbar-new-thread"), "New chat")
                .on_mouse_down(MouseButton::Left, |_, w, cx| { w.prevent_default(); cx.stop_propagation(); })
                .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                    let pos = w.mouse_position();
                    let (x, y) = (pos.x.as_f32().round() as i32, pos.y.as_f32().round() as i32);
                    this.topbar_menu = match this.topbar_menu {
                        Some(TopBarMenu::NewThreadAgent(_, _)) => None,
                        _ => Some(TopBarMenu::NewThreadAgent(x, y)),
                    };
                    cx.notify();
                })),
        );

        if let Some(active) = active_session.as_ref() {
            let queued = self.state.queued_deliveries_for_session(&active.id).len()
                + if active.session_id != active.id { self.state.queued_deliveries_for_session(&active.session_id).len() } else { 0 };
            if queued > 0 {
                let drain_sid = active.id.clone();
                let view = cx.entity().clone();
                strip = strip.child(
                    ActionChip::new(theme, "bots-topbar-drain-queue", format!("{queued} queued · Flush"))
                        .tone(Tone::Warn)
                        .on_click(move |_, _, cx| {
                            let sid = drain_sid.clone();
                            view.update(cx, |this, cx| this.dispatch(BotsAction::SessionDrainQueue { session_id: sid }, cx));
                        }),
                );
            }
        }

        if let Some(menu @ TopBarMenu::NewThreadAgent(_, _)) = self.topbar_menu {
            let popup = self.render_topbar_menu_popup(theme, menu, cx);
            return div().relative().flex().flex_1().min_w_0().h_full().child(strip).child(popup).into_any_element();
        }
        strip.into_any_element()
    }

    pub(crate) fn render_workspace_topbar(&mut self, layout: BotsResponsiveLayout, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(bot) = self.state.selected_bot().cloned() else { return div().into_any_element(); };
        let now = mt_plugin_bots::now_ms();

        let mut tabs_bar = h_stack(2.).id("bots-topbar-tabs").flex_none();
        for tab in BotWorkspaceTab::ALL {
            let selected = self.state.workspace_tab == tab;
            let icon = match tab {
                BotWorkspaceTab::Chat => IconName::MessageSquare,
                BotWorkspaceTab::Items => IconName::ListTodo,
                BotWorkspaceTab::Automations => IconName::Clock,
                BotWorkspaceTab::Profile => IconName::User,
            };
            let bg = if selected { theme.tab_active.to_hsla() } else { gpui::transparent_black() };
            let border = if selected { theme.tab_active_ring.to_hsla() } else { gpui::transparent_black() };
            let fg = if selected { theme.fg } else { theme.fg_faint }.to_hsla();
            let icon_fg = if selected { theme.accent } else { theme.fg_faint }.to_hsla();
            let (hover_bg, hover_fg, rule) = (theme.row_hover.to_hsla(), theme.fg.to_hsla(), theme.rule.to_hsla());
            let bot_id_tab = bot.id.clone();

            let mut item = h_stack(5.)
                .id(SharedString::from(format!("bots-workspace-tab-{}", tab.label().to_lowercase())))
                .flex_none().h(px(26.)).px(px(8.)).rounded(px(4.)).border_1().border_color(border).bg(bg)
                .text_size(px(theme.type_scale.small)).font_weight(FontWeight::MEDIUM).text_color(fg)
                .cursor_pointer()
                .when(!selected, |el| el.hover(move |s| s.bg(hover_bg).border_color(rule).text_color(hover_fg)))
                .child(icon_px(icon, 13.).text_color(icon_fg))
                .child(tab.label());
            if let Some((count, is_warn)) = self.state.workspace_tab_badge(tab, &bot.id, now) {
                let badge = CountBadge::new(theme, count);
                item = item.child(if is_warn { badge.tone(Tone::Warn) } else { badge });
            }
            item = item.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.topbar_menu = None;
                if this.state.workspace_tab == tab { return; }
                this.state.select_workspace_tab(tab);
                if tab == BotWorkspaceTab::Profile {
                    if this.state.profile.is_none() { this.dispatch(BotsAction::LoadProfile { bot_id: bot_id_tab.clone() }, cx); }
                    if this.state.mcp_servers.is_empty() { this.dispatch(BotsAction::LoadMcp { bot_id: bot_id_tab.clone() }, cx); }
                    if this.state.skills.is_empty() { this.dispatch(BotsAction::LoadSkills { bot_id: bot_id_tab.clone() }, cx); }
                }
                cx.notify();
            }));
            tabs_bar = tabs_bar.child(item);
        }

        let rp_open = layout.show_inspector;
        let rp_overlay = layout.inspector_overlay;
        let view_more = cx.entity().clone();
        let view_rp = cx.entity().clone();
        let controls = h_stack(3.)
            .id("bots-topbar-controls").flex_none()
            .child(div().w(px(1.)).h(px(15.)).mx(px(2.)).bg(theme.rule.to_hsla()))
            .child(
                IconButton::new(theme, "bots-topbar-more-menu", icon_px(IconName::Ellipsis, 13.))
                    .tooltip("Bot actions")
                    .on_click(move |_, w, cx| {
                        let pos = w.mouse_position();
                        let (x, y) = (pos.x.as_f32().round() as i32, pos.y.as_f32().round() as i32);
                        view_more.update(cx, |this, cx| {
                            this.topbar_menu = match this.topbar_menu {
                                Some(TopBarMenu::BotActions(_, _)) => None,
                                _ => Some(TopBarMenu::BotActions(x, y)),
                            };
                            cx.notify();
                        });
                    }),
            )
            .child({
                let (hover_bg, hover_fg, rule) = (theme.row_hover.to_hsla(), theme.fg.to_hsla(), theme.rule.to_hsla());
                div()
                    .id("bots-topbar-toggle-right-panel")
                    .flex().items_center().justify_center().size(px(26.)).rounded(px(4.)).border_1()
                    .border_color(if rp_open { theme.tab_active_ring.to_hsla() } else { gpui::transparent_black() })
                    .bg(if rp_open { theme.tab_active.to_hsla() } else { gpui::transparent_black() })
                    .text_color(if rp_open { theme.fg } else { theme.fg_faint }.to_hsla())
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).border_color(rule).text_color(hover_fg))
                    .tooltip(tooltip_builder(if rp_open { "Hide Bot sidebar" } else { "Show Bot sidebar" }))
                    .child(icon_px(if rp_open { IconName::PanelRightClose } else { IconName::PanelRightOpen }, 13.))
                    .on_click(move |_, _, cx| {
                        view_rp.update(cx, |this, cx| {
                            this.topbar_menu = None;
                            if rp_overlay { this.state.inspector_narrow_open = !this.state.inspector_narrow_open; }
                            else { this.state.inspector_open = !this.state.inspector_open; }
                            cx.notify();
                        });
                    })
            });

        let bar = h_stack(8.)
            .id("bots-workspace-topbar").flex_none().h(px(36.)).min_h(px(36.)).px(px(10.))
            .justify_between().border_b_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla())
            .child(tabs_bar)
            .child(controls);

        if let Some(menu @ TopBarMenu::BotActions(_, _)) = self.topbar_menu {
            let popup = self.render_topbar_menu_popup(theme, menu, cx);
            return div().relative().flex_none().child(bar).child(popup).into_any_element();
        }
        bar.into_any_element()
    }

    fn render_topbar_menu_popup(&mut self, theme: GraphiteTheme, menu: TopBarMenu, cx: &mut Context<Self>) -> AnyElement {
        let Some(bot) = self.state.selected_bot().cloned() else { return div().into_any_element(); };
        let (x, y, anchor) = match menu {
            TopBarMenu::NewThreadAgent(x, y) => (x, y, Anchor::TopLeft),
            TopBarMenu::BotActions(x, y) => (x, y, Anchor::TopRight),
        };
        let mut panel = v_stack(2.)
            .id("bots-topbar-popup").w(px(200.)).p(px(4.)).rounded(px(6.))
            .bg(theme.surface.to_hsla()).border_1().border_color(theme.rule_strong.to_hsla())
            .shadow(theme.shadow_sm.to_box_shadows()).occlude()
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| { this.topbar_menu = None; cx.notify(); }));

        match menu {
            TopBarMenu::NewThreadAgent(_, _) => {
                let agents = if self.state.available_agents.is_empty() {
                    vec![BotAgent::Pi, BotAgent::Claude, BotAgent::Codex]
                } else {
                    self.state.available_agents.clone()
                };
                for agent in agents {
                    let bot_id = bot.id.clone();
                    let id: &'static str = match agent {
                        BotAgent::Pi => "topbar-new-agent-pi",
                        BotAgent::Claude => "topbar-new-agent-claude",
                        BotAgent::Codex => "topbar-new-agent-codex",
                    };
                    panel = panel.child(
                        menu_row(theme, id, format!("New {} chat", agent_display_name(agent)), (agent == bot.agent).then(|| "Default".into()), false)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.topbar_menu = None;
                                this.state.select_workspace_tab(BotWorkspaceTab::Chat);
                                this.dispatch(BotsAction::CreateSession { bot_id: bot_id.clone(), title: None, agent: Some(agent) }, cx);
                            })),
                    );
                }
            }
            TopBarMenu::BotActions(_, _) => {
                let paused = bot.status == BotStatus::Paused;
                let (id_st, id_ins, id_rst, id_del) = (bot.id.clone(), bot.id.clone(), bot.id.clone(), bot.id.clone());
                panel = panel
                    .child(menu_row(theme, "topbar-action-toggle-status", if paused { "Resume bot" } else { "Pause bot" }, Some(if paused { "Paused" } else { "Active" }.into()), false)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.topbar_menu = None;
                            this.dispatch(BotsAction::SetBotStatus { bot_id: id_st.clone(), status: if paused { BotStatus::Active } else { BotStatus::Paused } }, cx);
                        })))
                    .child(menu_row(theme, "topbar-action-insights", "Bot Insights…", None, false)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.topbar_menu = None;
                            this.state.open_insights_modal(Some(id_ins.clone()));
                            let days = this.state.observability_days;
                            this.dispatch(BotsAction::LoadObservability { days: Some(days) }, cx);
                        })))
                    .child(menu_row(theme, "topbar-action-reset-main", "Reset Main context", None, false)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.reset_main_session(&id_rst, cx);
                        })))
                    .child(div().py(px(2.)).child(Hairline::new(theme)))
                    .child(menu_row(theme, "topbar-action-delete", "Delete bot…", None, true)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.topbar_menu = None;
                            this.state.open_delete_modal(&id_del);
                            cx.notify();
                        })));
            }
        }

        deferred(anchored().anchor(anchor).position(point(px(x as f32), px(y as f32 + 6.0))).snap_to_window_with_margin(px(8.)).child(panel))
            .with_priority(3)
            .into_any_element()
    }
}
