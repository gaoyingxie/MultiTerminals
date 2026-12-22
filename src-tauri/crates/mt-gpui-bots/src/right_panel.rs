//! Toggleable right activity sidebar (`aside.bots-right-panel`), built on `mt_gpui_ui`.
//!
//! Shows the active Bot's `Activity` view (Needs you, Working on / Open items,
//! Automations, Up next & Recent runs, Workspace & Memory).
use std::collections::HashMap;

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, ClickEvent, Context, FontWeight, Hsla, IntoElement, SharedString,
};
use gpui_kit::assets::IconName;
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::{
    h_stack, status_dot_color, v_stack, CountBadge, EllipsisLine, IconButton, PillBadge,
    StatusDot, Tone,
};
use mt_plugin_bots::types::{
    BotAutomation, BotAutomationRun, BotAutomationRunStatus, BotItem, BotItemStatus, BotRecord,
    BotStatus,
};

use crate::actions::BotsAction;
use crate::chrome::{btn, icon_px};
use crate::events::BotsViewEvent;
use crate::forms::BotWorker;
use crate::model::{
    format_duration_ms, format_next_run, format_relative_time, is_item_snoozed,
    run_automation_label, runs_for_bot, sort_bot_automations, sort_bot_items,
};
use crate::state::{BotWorkspaceTab, BotsUiState, RightPanelCardKey};
use crate::view::BotsView;
use crate::workspace_bar::agent_display_name;

fn run_status_short_and_tone(status: BotAutomationRunStatus) -> (&'static str, Tone) {
    match status {
        BotAutomationRunStatus::Running => ("Running", Tone::Accent),
        BotAutomationRunStatus::Completed => ("Done", Tone::Ok),
        BotAutomationRunStatus::Failed => ("Failed", Tone::Danger),
        BotAutomationRunStatus::Quiet => ("Quiet", Tone::Neutral),
        BotAutomationRunStatus::Skipped => ("Skipped", Tone::Neutral),
    }
}

fn item_status_color(theme: GraphiteTheme, status: BotItemStatus) -> Hsla {
    match status {
        BotItemStatus::NeedsYou => theme.warn.to_hsla(),
        BotItemStatus::Working => theme.accent.to_hsla(),
        BotItemStatus::Waiting => theme.warn.to_hsla().opacity(0.75),
        BotItemStatus::Done => theme.ok.to_hsla(),
        BotItemStatus::Planned | BotItemStatus::Canceled => theme.fg_faint.to_hsla(),
    }
}

fn rp_empty_line(theme: GraphiteTheme, text: impl Into<SharedString>) -> AnyElement {
    div()
        .px(px(8.)).py(px(8.))
        .text_size(px(theme.type_scale.small))
        .text_color(theme.fg_faint.to_hsla())
        .child(text.into())
        .into_any_element()
}

fn rp_list_row(
    theme: GraphiteTheme,
    id: impl Into<SharedString>,
    dot_color: Hsla,
    title: impl Into<SharedString>,
    meta: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    let hover_bg = theme.row_hover.to_hsla();
    h_stack(6.)
        .id(id.into())
        .px(px(8.)).py(px(6.)).cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .child(StatusDot::new(dot_color).size(7.))
        .child(div().flex_1().min_w_0().child(EllipsisLine::new(title, theme.type_scale.small, theme.fg.to_hsla())))
        .child(div().flex_none().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(meta.into()))
}

fn rp_mini_icon(
    theme: GraphiteTheme,
    id: impl Into<SharedString>,
    icon: IconName,
    tooltip: impl Into<SharedString>,
) -> IconButton {
    IconButton::new(theme, id.into(), icon_px(icon, 11.)).size(20.).tooltip(tooltip)
}

/// Icon for the automation enable/pause toggle. It must never reuse the `Play`
/// glyph of the neighbouring "Run now" button, or a paused row shows two
/// identical play icons with different meanings.
fn rp_automation_toggle_icon(enabled: bool) -> IconName {
    if enabled { IconName::Pause } else { IconName::CircleCheck }
}

pub(crate) fn is_rp_automation_running(state: &BotsUiState, auto: &BotAutomation, runs: &[BotAutomationRun]) -> bool {
    auto.last_status == Some(BotAutomationRunStatus::Running)
        || state.is_automation_progress_active(&auto.id)
        || runs.iter().any(|r| r.automation_id == auto.id && r.status == BotAutomationRunStatus::Running)
}

impl BotsView {
    pub(crate) fn render_activity_right_panel(
        &mut self,
        panel_width: f32,
        is_overlay: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let Some(bot) = self.state.selected_bot().cloned() else { return div().into_any_element(); };
        let now = mt_plugin_bots::now_ms();
        let Some(projection) = self.state.bot_projection(&bot.id, now) else { return div().into_any_element(); };
        let rule = theme.rule.to_hsla();

        // Live facts for identity row + activity cards
        let needs_you_items = sort_bot_items(
            &self.state.snapshot.items.iter()
                .filter(|i| i.bot_id == bot.id && i.status == BotItemStatus::NeedsYou && !is_item_snoozed(i, now))
                .cloned().collect::<Vec<_>>(),
        );
        let active_workers = &projection.working_on.active_workers;
        let open_items = &projection.working_on.open_items;
        let bot_runs = runs_for_bot(&self.state.snapshot.runs, &bot.id);
        let bot_autos = self.sorted_rp_automations(&bot.id, &bot_runs);
        let running_auto = bot_autos.iter().find(|a| is_rp_automation_running(&self.state, a, &bot_runs));
        let next_auto = bot_autos.iter().find(|a| a.enabled && a.next_run_at.is_some_and(|ts| ts > 0));

        let paused = bot.status == BotStatus::Paused;
        let status_line = if paused { "Paused".into() }
            else if let Some(a) = running_auto { format!("Running {}", a.title) }
            else if !needs_you_items.is_empty() { format!("{} waiting for you", needs_you_items.len()) }
            else if !active_workers.is_empty() {
                let n = active_workers.len();
                format!("{n} worker{} active", if n == 1 { "" } else { "s" })
            }
            else if let Some(a) = next_auto { format!("Idle · next {} · {}", format_next_run(a.next_run_at, now), a.title) }
            else if !bot.role.trim().is_empty() { bot.role.clone() }
            else { "Idle".into() };

        let view_pause = cx.entity().clone();
        let pause_bot_id = bot.id.clone();
        let rp_header = h_stack(8.)
            .id("bots-rp-header").flex_none().px(px(10.)).py(px(8.)).border_b_1().border_color(rule)
            .child(self.avatar(&bot.name, &bot.avatar, bot.accent_color, 30.))
            .child(
                v_stack(2.).flex_1().min_w_0()
                    .child(
                        h_stack(6.).min_w_0()
                            .child(div().flex_1().min_w_0().child(EllipsisLine::new(bot.name.clone(), theme.type_scale.base_md, theme.fg.to_hsla()).semibold()))
                            .child(PillBadge::new(theme, agent_display_name(bot.agent), Tone::Neutral)),
                    )
                    .child(EllipsisLine::new(status_line, theme.type_scale.micro, theme.fg_faint.to_hsla())),
            )
            .child(
                IconButton::new(theme, "bots-rp-toggle-pause", icon_px(if paused { IconName::Play } else { IconName::Pause }, 12.))
                    .size(24.).tooltip(if paused { "Resume bot" } else { "Pause bot" })
                    .on_click(move |_, _, cx| {
                        let id = pause_bot_id.clone();
                        let status = if paused { BotStatus::Active } else { BotStatus::Paused };
                        view_pause.update(cx, |this, cx| this.dispatch(BotsAction::SetBotStatus { bot_id: id, status }, cx));
                    }),
            );

        let body = self.render_rp_activity_body(&bot, &needs_you_items, active_workers, open_items, &bot_autos, &bot_runs, now, cx);

        div()
            .id("bots-right-panel").w(px(panel_width)).flex_none().h_full().flex().flex_col()
            .border_l_1().border_color(if is_overlay { theme.rule_strong.to_hsla() } else { rule })
            .bg(theme.surface.to_hsla()).overflow_hidden()
            .child(rp_header).child(body)
            .into_any_element()
    }

    fn sorted_rp_automations(&self, bot_id: &str, runs: &[BotAutomationRun]) -> Vec<BotAutomation> {
        let base_in: Vec<_> = self.state.snapshot.automations.iter().filter(|a| a.bot_id == bot_id).cloned().collect();
        let mut base = sort_bot_automations(&base_in);
        base.sort_by(|a, b| {
            u8::from(!is_rp_automation_running(&self.state, a, runs))
                .cmp(&u8::from(!is_rp_automation_running(&self.state, b, runs)))
                .then_with(|| u8::from(a.last_status != Some(BotAutomationRunStatus::Failed)).cmp(&u8::from(b.last_status != Some(BotAutomationRunStatus::Failed))))
        });
        base
    }

    // ------------------------------------------------------------ Activity mode (decomposed per card)

    #[allow(clippy::too_many_arguments)]
    fn render_rp_activity_body(
        &mut self,
        bot: &BotRecord,
        needs_you: &[BotItem],
        active_workers: &[BotWorker],
        open_items: &[BotItem],
        bot_autos: &[BotAutomation],
        bot_runs: &[BotAutomationRun],
        now: u64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut body = v_stack(10.).id("bots-rp-activity-scroll").flex_1().min_h_0().overflow_y_scroll().p(px(10.));
        if !needs_you.is_empty() { body = body.child(self.render_rp_needs_card(needs_you, now, cx)); }
        body = body
            .child(self.render_rp_working_card(active_workers, open_items, now, cx))
            .child(self.render_rp_automations_card(bot, bot_autos, bot_runs, now, cx));
        if let Some(recent) = self.render_rp_recent_card(bot, bot_autos, bot_runs, now, cx) {
            body = body.child(recent);
        }
        body.child(self.render_rp_workspace_card(bot, cx)).into_any_element()
    }

    fn render_rp_needs_card(&mut self, needs_you: &[BotItem], now: u64, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let hover_bg = theme.row_hover.to_hsla();
        let mut children: Vec<AnyElement> = needs_you.iter().take(4).map(|item| {
            let prompt = item.question.as_ref().map(|q| q.prompt.as_str()).unwrap_or(item.description.as_str()).trim().to_string();
            let options = item.question.as_ref().map(|q| q.options.clone()).unwrap_or_default();
            let mut actions = v_stack(3.).pt(px(3.));
            for (idx, opt) in options.iter().take(3).enumerate() {
                let (item_id, answer) = (item.id.clone(), opt.clone());
                actions = actions.child(
                    h_stack(6.)
                        .id(SharedString::from(format!("rp-need-opt-{}-{idx}", item.id)))
                        .px(px(7.)).py(px(4.)).rounded(px(4.)).border_1().border_color(theme.rule.to_hsla())
                        .bg(theme.canvas.to_hsla()).cursor_pointer().hover(move |s| s.bg(hover_bg))
                        .child(div().flex_none().text_size(px(theme.type_scale.micro)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg_faint.to_hsla()).child(format!("{}", idx + 1)))
                        .child(div().flex_1().min_w_0().child(EllipsisLine::new(opt.clone(), theme.type_scale.small, theme.fg.to_hsla())))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.dispatch(BotsAction::AnswerItem { item_id: item_id.clone(), answer: answer.clone(), hold: false, attachments: Vec::new() }, cx);
                        })),
                );
            }
            let item_open = item.clone();
            actions = actions.child(
                h_stack(4.)
                    .id(SharedString::from(format!("rp-need-open-{}", item.id)))
                    .justify_end().pt(px(2.)).text_size(px(theme.type_scale.micro)).font_weight(FontWeight::MEDIUM)
                    .text_color(theme.accent.to_hsla()).cursor_pointer()
                    .child(if options.is_empty() { "Reply" } else { "More…" })
                    .child(icon_px(IconName::ArrowRight, 11.))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.state.select_item(&item_open);
                        this.state.select_workspace_tab(BotWorkspaceTab::Items);
                        cx.notify();
                    })),
            );
            let mut row = v_stack(3.)
                .px(px(8.)).py(px(7.)).border_b_1().border_color(theme.rule.to_hsla().opacity(0.6))
                .child(
                    h_stack(6.)
                        .child(StatusDot::tone(&theme, Tone::Warn).size(7.))
                        .child(div().flex_1().min_w_0().child(EllipsisLine::new(item.title.clone(), theme.type_scale.small, theme.fg.to_hsla()).semibold()))
                        .child(div().flex_none().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(format_relative_time(Some(item.updated_at), now))),
                );
            if !prompt.is_empty() {
                row = row.child(div().text_size(px(theme.type_scale.micro)).text_color(theme.fg_dim.to_hsla()).child(prompt));
            }
            row.child(actions).into_any_element()
        }).collect();
        if needs_you.len() > 4 {
            children.push(self.render_rp_footer_link("rp-needs-all", format!("View all {} needs you", needs_you.len()), BotWorkspaceTab::Items, cx));
        }
        self.render_rp_card("Needs you", Some(needs_you.len()), RightPanelCardKey::Needs, true, None, children, cx)
    }

    fn render_rp_working_card(
        &mut self,
        active_workers: &[BotWorker],
        open_items: &[BotItem],
        now: u64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let mut children: Vec<AnyElement> = Vec::new();
        for w in active_workers.iter().take(3) {
            let dot = if w.waiting_approval { theme.warn.to_hsla() } else { status_dot_color(&theme, Some(&w.status)).unwrap_or_else(|| theme.accent.to_hsla()) };
            let title = if w.title.trim().is_empty() { w.id.clone() } else { w.title.clone() };
            let meta = if w.status == "waiting_answer" || w.waiting_approval { "Ask" } else { "Worker" };
            let wc = w.clone();
            children.push(
                rp_list_row(theme, format!("rp-worker-{}", w.id), dot, title, meta)
                    .on_click(cx.listener(move |this, _: &ClickEvent, win, cx| {
                        let target = this.state.click_worker(&wc.bot_id, &wc.id);
                        this.apply_bot_click_target(target, win, cx);
                    }))
                    .into_any_element(),
            );
        }
        let max_open = 5usize.saturating_sub(active_workers.len().min(3));
        for item in open_items.iter().take(max_open) {
            let ic = item.clone();
            children.push(
                rp_list_row(theme, format!("rp-item-{}", item.id), item_status_color(theme, item.status), item.title.clone(), format_relative_time(Some(item.updated_at), now))
                    .on_click(cx.listener(move |this, _: &ClickEvent, win, cx| {
                        let target = this.state.click_item(&ic);
                        this.apply_bot_click_target(target, win, cx);
                    }))
                    .into_any_element(),
            );
        }
        if children.is_empty() { children.push(rp_empty_line(theme, "Nothing active or queued right now.")); }
        if open_items.len() > max_open {
            children.push(self.render_rp_footer_link("rp-items-all", format!("All {} open items", open_items.len()), BotWorkspaceTab::Items, cx));
        }
        let view_new = cx.entity().clone();
        let new_btn = rp_mini_icon(theme, "rp-new-item", IconName::Plus, "New item")
            .on_click(move |_, _, cx| view_new.update(cx, |this, cx| { this.state.select_workspace_tab(BotWorkspaceTab::Items); cx.notify(); }))
            .into_any_element();
        let title = if active_workers.is_empty() { "Open items" } else { "Working on" };
        self.render_rp_card(title, Some(active_workers.len() + open_items.len()), RightPanelCardKey::Working, false, Some(new_btn), children, cx)
    }

    fn render_rp_automations_card(
        &mut self,
        bot: &BotRecord,
        bot_autos: &[BotAutomation],
        bot_runs: &[BotAutomationRun],
        now: u64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let hover_bg = theme.row_hover.to_hsla();
        let mut children: Vec<AnyElement> = bot_autos.iter().take(5).map(|auto| {
            let running = is_rp_automation_running(&self.state, auto, bot_runs);
            let dot = if running { theme.accent }
                else if auto.last_status == Some(BotAutomationRunStatus::Failed) { theme.danger }
                else if auto.enabled { theme.ok } else { theme.fg_faint }.to_hsla();
            let sub = if running { "Running now…".into() }
                else if auto.last_status == Some(BotAutomationRunStatus::Failed) { "Last run failed".into() }
                else if !auto.enabled { "Paused".into() }
                else if auto.next_run_at.is_some() { format!("Next {}", format_next_run(auto.next_run_at, now)) }
                else { "Scheduled".into() };
            let (run_id, auto_click, auto_toggle, enabled) = (auto.id.clone(), auto.clone(), auto.clone(), auto.enabled);
            let (v_run, v_tog) = (cx.entity().clone(), cx.entity().clone());
            h_stack(4.)
                .id(SharedString::from(format!("rp-auto-{}", auto.id)))
                .px(px(8.)).py(px(6.)).hover(move |s| s.bg(hover_bg)).cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, win, cx| {
                    this.state.click_automation(&auto_click);
                    this.sync_automation_inputs(win, cx);
                    cx.notify();
                }))
                .child(
                    h_stack(7.).id(SharedString::from(format!("rp-auto-main-{}", auto.id))).flex_1().min_w_0()
                        .child(StatusDot::new(dot).size(7.))
                        .child(
                            v_stack(1.).flex_1().min_w_0()
                                .child(EllipsisLine::new(auto.title.clone(), theme.type_scale.small, theme.fg.to_hsla()))
                                .child(EllipsisLine::new(sub, theme.type_scale.micro, theme.fg_faint.to_hsla())),
                        ),
                )
                .child(
                    rp_mini_icon(theme, format!("rp-auto-run-{}", auto.id), IconName::Play, "Run now")
                        .disabled(running)
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            if !running {
                                let id = run_id.clone();
                                v_run.update(cx, |this, cx| this.dispatch(BotsAction::RunAutomation { automation_id: id }, cx));
                            }
                        }),
                )
                .child(
                    rp_mini_icon(theme, format!("rp-auto-toggle-{}", auto.id), rp_automation_toggle_icon(enabled), if enabled { "Pause automation" } else { "Enable automation" })
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            let a = auto_toggle.clone();
                            v_tog.update(cx, |this, cx| { let act = this.state.automation_toggle_action(&a); this.dispatch(act, cx); });
                        }),
                )
                .into_any_element()
        }).collect();
        if bot_autos.is_empty() {
            children.push(rp_empty_line(theme, format!("Ask {} in chat to run something on a schedule.", bot.name)));
        }
        if bot_autos.len() > 5 {
            children.push(self.render_rp_footer_link("rp-autos-all", format!("All {} automations", bot_autos.len()), BotWorkspaceTab::Automations, cx));
        }
        let view_new = cx.entity().clone();
        let new_btn = rp_mini_icon(theme, "rp-new-auto", IconName::Plus, "New automation")
            .on_click(move |_, win, cx| {
                view_new.update(cx, |this, cx| {
                    this.state.start_new_automation();
                    this.sync_automation_inputs(win, cx);
                    this.state.select_workspace_tab(BotWorkspaceTab::Automations);
                    cx.notify();
                });
            })
            .into_any_element();
        self.render_rp_card("Automations", Some(bot_autos.len()), RightPanelCardKey::Automations, false, Some(new_btn), children, cx)
    }

    fn render_rp_recent_card(
        &mut self,
        bot: &BotRecord,
        bot_autos: &[BotAutomation],
        bot_runs: &[BotAutomationRun],
        now: u64,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let suggestions = self.state.open_suggestions(&bot.id);
        if suggestions.is_empty() && bot_runs.is_empty() { return None; }
        let theme = self.theme;
        let hover_bg = theme.row_hover.to_hsla();
        let mut children: Vec<AnyElement> = Vec::new();

        for s in suggestions.iter().take(3) {
            let (start_id, dismiss_id) = (s.id.clone(), s.id.clone());
            let (v_start, v_dis) = (cx.entity().clone(), cx.entity().clone());
            let mut row = v_stack(4.)
                .px(px(8.)).py(px(7.)).border_b_1().border_color(theme.rule.to_hsla().opacity(0.6))
                .child(div().text_size(px(theme.type_scale.small)).font_weight(FontWeight::MEDIUM).text_color(theme.fg.to_hsla()).child(s.title.clone()));
            if !s.rationale.trim().is_empty() {
                row = row.child(div().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(s.rationale.clone()));
            }
            row = row.child(
                h_stack(6.)
                    .child(btn(theme, SharedString::from(format!("rp-sug-start-{}", s.id)), "Start").primary().sm().on_click(move |_, _, cx| {
                        let id = start_id.clone();
                        v_start.update(cx, |this, cx| match this.state.suggestion_start_action(&id) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                    }))
                    .child(rp_mini_icon(theme, format!("rp-sug-dismiss-{}", s.id), IconName::X, "Dismiss suggestion").on_click(move |_, _, cx| {
                        let id = dismiss_id.clone();
                        v_dis.update(cx, |this, cx| match this.state.suggestion_dismiss_action(&id) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                    })),
            );
            children.push(row.into_any_element());
        }

        let auto_titles: HashMap<String, String> = bot_autos.iter().map(|a| (a.id.clone(), a.title.clone())).collect();
        let trigger_titles: HashMap<String, String> = self.state.snapshot.triggers.iter().map(|t| (t.id.clone(), t.title.clone())).collect();
        for run in bot_runs.iter().take(4) {
            let (status_lbl, tone) = run_status_short_and_tone(run.status);
            let name = run_automation_label(run, &auto_titles, &trigger_titles);
            let dur = run.finished_at.map(|f| format!("{} · ", format_duration_ms(f.saturating_sub(run.started_at))))
                .or_else(|| (run.duration_ms > 0).then(|| format!("{} · ", format_duration_ms(run.duration_ms))))
                .unwrap_or_default();
            let age = format!("{dur}{}", format_relative_time(Some(run.started_at), now));
            let rc = run.clone();
            children.push(
                h_stack(6.)
                    .id(SharedString::from(format!("rp-run-{}", run.id)))
                    .px(px(8.)).py(px(6.)).cursor_pointer().hover(move |s| s.bg(hover_bg))
                    .child(PillBadge::new(theme, status_lbl, tone))
                    .child(div().flex_1().min_w_0().child(EllipsisLine::new(name, theme.type_scale.small, theme.fg.to_hsla())))
                    .child(div().flex_none().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(age))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let action = this.state.click_run(&rc);
                        this.dispatch(action, cx);
                    }))
                    .into_any_element(),
            );
        }

        let title = if suggestions.is_empty() { "Recent runs" } else { "Up next & Recent" };
        Some(self.render_rp_card(title, (!suggestions.is_empty()).then_some(suggestions.len()), RightPanelCardKey::Recent, false, None, children, cx))
    }

    fn render_rp_workspace_card(&mut self, bot: &BotRecord, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let (hover_bg, hover_fg) = (theme.row_hover.to_hsla(), theme.fg.to_hsla());
        let mut children: Vec<AnyElement> = bot.linked_projects.iter().map(|proj| {
            let path = proj.path.clone();
            h_stack(6.)
                .id(SharedString::from(format!("rp-proj-{}", proj.project_id)))
                .px(px(8.)).py(px(6.)).cursor_pointer().hover(move |s| s.bg(hover_bg))
                .child(icon_px(IconName::Folder, 12.).text_color(theme.fg_faint.to_hsla()))
                .child(div().flex_1().min_w_0().child(EllipsisLine::new(proj.name.clone(), theme.type_scale.small, theme.fg.to_hsla())))
                .child(div().flex_none().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child("Open"))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, _| {
                    this.emit(BotsViewEvent::OpenPath(path.clone()));
                    this.flush_view_events();
                }))
                .into_any_element()
        }).collect();

        let chip = |id: &'static str, icon: IconName, label: &'static str| {
            h_stack(4.)
                .id(id).h(px(24.)).px(px(7.)).rounded(px(4.)).border_1()
                .border_color(theme.rule.to_hsla()).bg(theme.canvas.to_hsla())
                .text_size(px(theme.type_scale.micro)).font_weight(FontWeight::MEDIUM)
                .text_color(theme.fg_dim.to_hsla()).cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .child(icon_px(icon, 11.)).child(label)
        };
        let home_path = bot.home_path.clone();
        children.push(
            h_stack(5.).flex_wrap().px(px(8.)).py(px(7.))
                .child(chip("rp-open-folder", IconName::FolderOpen, "Open folder").on_click(cx.listener(move |this, _: &ClickEvent, _, _| {
                    this.emit(BotsViewEvent::OpenPath(home_path.clone()));
                    this.flush_view_events();
                })))
                .child(chip("rp-open-soul", IconName::FileText, "SOUL.md").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.open_knowledge_quick_link("SOUL.md", cx);
                })))
                .child(chip("rp-open-memory", IconName::FileText, "MEMORY.md").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.open_knowledge_quick_link("MEMORY.md", cx);
                })))
                .into_any_element(),
        );
        self.render_rp_card("Workspace & Memory", (!bot.linked_projects.is_empty()).then_some(bot.linked_projects.len()), RightPanelCardKey::Workspace, false, None, children, cx)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_rp_card(
        &mut self,
        title: &'static str,
        count: Option<usize>,
        card_key: RightPanelCardKey,
        warning: bool,
        action_el: Option<AnyElement>,
        children: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let collapsed = self.state.is_right_panel_card_collapsed(card_key);
        let slug = match card_key {
            RightPanelCardKey::Needs => "needs",
            RightPanelCardKey::Working => "working",
            RightPanelCardKey::Automations => "automations",
            RightPanelCardKey::Recent => "recent",
            RightPanelCardKey::Workspace => "workspace",
        };
        let mut fold = h_stack(5.)
            .id(SharedString::from(format!("rp-card-toggle-{slug}")))
            .flex_1().min_w_0().py(px(2.)).cursor_pointer().text_color(theme.fg_dim.to_hsla())
            .hover(move |s| s.text_color(theme.fg.to_hsla()))
            .child(icon_px(if collapsed { IconName::ChevronRight } else { IconName::ChevronDown }, 11.))
            .child(div().text_size(px(theme.type_scale.micro)).font_weight(FontWeight::SEMIBOLD).child(title));
        if let Some(n) = count.filter(|n| *n > 0) { fold = fold.child(CountBadge::new(theme, n)); }
        fold = fold.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.state.toggle_right_panel_card(card_key);
            cx.notify();
        }));
        let mut head = h_stack(4.).justify_between().child(fold);
        if let Some(act) = action_el { head = head.child(act); }
        let mut wrap = v_stack(4.).child(head);
        if !collapsed {
            wrap = wrap.child(
                v_stack(0.).rounded(px(6.)).border_1()
                    .border_color(if warning { theme.warn.to_hsla().opacity(0.45) } else { theme.rule.to_hsla() })
                    .bg(if warning { theme.warn.to_hsla().opacity(0.06) } else { theme.canvas.to_hsla() })
                    .overflow_hidden().children(children),
            );
        }
        wrap.into_any_element()
    }

    fn render_rp_footer_link(&self, id: &'static str, label: String, target: BotWorkspaceTab, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let hover_bg = theme.row_hover.to_hsla();
        h_stack(4.)
            .id(id).justify_between().px(px(8.)).py(px(6.))
            .border_t_1().border_color(theme.rule.to_hsla().opacity(0.6))
            .text_size(px(theme.type_scale.micro)).font_weight(FontWeight::MEDIUM)
            .text_color(theme.fg_dim.to_hsla()).cursor_pointer()
            .hover(move |s| s.bg(hover_bg).text_color(theme.fg.to_hsla()))
            .child(label).child(icon_px(IconName::ArrowRight, 11.))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.state.select_workspace_tab(target);
                cx.notify();
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::BotsExternalEvent;
    use crate::headless::fixture_snapshot;
    use mt_plugin_bots::types::{BotAutomationProgressEvent, BotAutomationProgressPhase};

    const NOW: u64 = 1_700_000_000_000;

    #[test]
    fn automation_progress_terminal_phase_clears_running_state_and_restarts() {
        let mut state = BotsUiState::new(fixture_snapshot());
        let auto = state.snapshot.automations.iter().find(|a| a.id == "auto_1").cloned().unwrap();
        let event = |run_id: &str, phase: BotAutomationProgressPhase| BotAutomationProgressEvent {
            run_id: run_id.into(),
            automation_id: auto.id.clone(),
            bot_id: auto.bot_id.clone(),
            phase,
            attempt: 1,
            max_attempts: 1,
            status_line: None,
            text_preview: None,
            next_retry_at: None,
            ts: NOW,
        };
        let push = |state: &mut BotsUiState, run_id: &str, phase: BotAutomationProgressPhase| {
            let _ = state.apply_external_event(BotsExternalEvent::AutomationProgress(event(run_id, phase)), NOW);
        };
        let is_running = |state: &BotsUiState| is_rp_automation_running(state, &auto, &[]);
        use BotAutomationProgressPhase::{Failed, Finished, Starting};

        assert!(!state.is_automation_progress_active(&auto.id));
        assert!(!is_running(&state));

        push(&mut state, "run_started_1", Starting);
        assert!(state.is_automation_progress_active(&auto.id));
        assert!(is_running(&state));

        push(&mut state, "run_finished_1", Finished);
        assert!(!state.is_automation_progress_active(&auto.id));
        assert!(!is_running(&state));
        assert!(state.automation_progress.iter().any(|p| p.automation_id == auto.id && p.phase == Starting));

        push(&mut state, "run_started_2", Starting);
        assert!(state.is_automation_progress_active(&auto.id));
        assert!(is_running(&state));

        push(&mut state, "run_failed_2", Failed);
        assert!(!state.is_automation_progress_active(&auto.id));
        assert!(!is_running(&state));
        assert!(state.automation_progress.iter().any(|p| p.automation_id == auto.id && p.phase == Starting));
    }

    #[test]
    fn automation_toggle_icon_never_collides_with_run_now_icon() {
        assert!(matches!(rp_automation_toggle_icon(true), IconName::Pause));
        assert!(matches!(rp_automation_toggle_icon(false), IconName::CircleCheck));
    }
}
