//! Automations & Runs workspace tab renderer built on `mt_gpui_ui`.

use std::collections::HashMap;

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, IntoElement, SharedString, Window};
use gpui_kit::assets::IconName;
use mt_gpui_ui::{
    h_stack, v_stack, Callout, Card, EllipsisLine, EmptyState, FormField, Hairline, PillBadge,
    SectionHead, SegmentedControl, SegmentedOption, Tone,
};
use mt_plugin_bots::types::{
    BotAutomationKind, BotAutomationRunStatus, BotScheduleKind, BotTemplateAutomation,
};

use crate::actions::BotsAction;
use crate::chrome::{btn, card_title_row, clamp_text, icon_px, meta_item, text_area, text_input};
use crate::forms::{effort_label, permission_label, AutomationDraft, TIDY_UP_TITLE};
use crate::model::{
    format_duration_ms, format_next_run, format_relative_time, format_schedule_label,
    run_automation_label, run_status_label, SchedulePreview, BOT_SCHEDULE_PRESETS,
};
use crate::view::{render_markdown, text_block, BotsView};

#[derive(Clone, Copy, PartialEq, Eq)]
enum TemplateScope { Recommended, All }

impl BotsView {
    pub(crate) fn render_runs_tab(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(bot) = self.state.selected_bot().cloned() else {
            return text_block("No bot selected.", theme.type_scale.small, theme.fg_faint.to_hsla());
        };
        let now = mt_plugin_bots::now_ms();
        let automations = self.state.bot_automations();
        let runs = self.state.bot_runs();
        let draft = self.state.automation_draft.clone();
        let all_choices = self.state.automation_templates_for_selected();
        let scope = if self.state.automation_template_scope == "all" { TemplateScope::All } else { TemplateScope::Recommended };
        let editing = draft.editing_id.clone();
        let kind_label = match draft.schedule_kind {
            BotScheduleKind::Cron => "Cron", BotScheduleKind::Interval => "Interval", BotScheduleKind::Once => "Once",
        };
        let title_map: HashMap<String, String> = automations.iter().map(|a| (a.id.clone(), a.title.clone())).collect();

        // Scope toggle + template preset chips
        let v_sc = cx.entity().clone();
        let scope_row = SegmentedControl::new(
            theme, "auto-scope",
            vec![SegmentedOption::new(TemplateScope::Recommended, "Recommended"), SegmentedOption::new(TemplateScope::All, "All")],
            scope,
        ).on_select(move |s, _, cx| v_sc.update(cx, |this, cx| {
            this.state.automation_template_scope = match s { TemplateScope::Recommended => "recommended", TemplateScope::All => "all" }.into();
            cx.notify();
        }));

        let v_blank = cx.entity().clone();
        let mut tpl_row = h_stack(6.).flex_wrap().child(
            btn(theme, "auto-template-blank", "Blank").secondary().sm().on_click(move |_, w, cx| {
                v_blank.update(cx, |this, cx| { this.state.start_new_automation(); this.sync_automation_inputs(w, cx); cx.notify(); });
            }),
        );
        for choice in all_choices.iter().filter(|c| scope == TemplateScope::All || c.recommended).cloned() {
            let (cid, v_t) = (choice.id.clone(), cx.entity().clone());
            tpl_row = tpl_row.child(
                btn(theme, SharedString::from(format!("auto-template-{}", choice.id)), choice.label.clone()).secondary().sm().on_click(move |_, w, cx| {
                    let cid = cid.clone();
                    v_t.update(cx, |this, cx| {
                        if let Some(c) = this.state.automation_templates_for_selected().into_iter().find(|c| c.id == cid) {
                            let tpl = BotTemplateAutomation {
                                title: c.title, prompt: c.prompt, schedule_kind: c.schedule_kind,
                                schedule_expr: c.schedule_expr, default_enabled: c.default_enabled,
                            };
                            let mut d = AutomationDraft::new_for_bot(this.state.selected_bot());
                            d.apply_template(&tpl, Some(c.id));
                            this.state.automation_draft = d;
                            this.sync_automation_inputs(w, cx);
                            cx.notify();
                        }
                    });
                }),
            );
        }

        // Schedule presets
        let mut preset_row = h_stack(6.).flex_wrap();
        for p in BOT_SCHEDULE_PRESETS {
            let v_p = cx.entity().clone();
            preset_row = preset_row.child(
                btn(theme, SharedString::from(format!("auto-preset-{}", p.id)), p.label).ghost().sm().on_click(move |_, w, cx| {
                    v_p.update(cx, |this, cx| {
                        this.state.automation_draft.schedule_kind = p.kind;
                        this.state.automation_draft.expr = p.expr.into();
                        this.state.automation_draft.mark_schedule_touched();
                        this.set_input_value(this.inputs.auto_expr.clone(), p.expr.into(), w, cx);
                        cx.notify();
                    });
                }),
            );
        }

        let v_kind = cx.entity().clone();
        let schedule_controls = v_stack(8.)
            .child(
                h_stack(8.)
                    .child(btn(theme, "auto-kind", format!("Kind: {kind_label}")).secondary().sm().on_click(move |_, _, cx| {
                        v_kind.update(cx, |this, cx| {
                            this.state.automation_draft.schedule_kind = match this.state.automation_draft.schedule_kind {
                                BotScheduleKind::Cron => BotScheduleKind::Interval,
                                BotScheduleKind::Interval => BotScheduleKind::Once,
                                BotScheduleKind::Once => BotScheduleKind::Cron,
                            };
                            this.state.automation_draft.mark_schedule_touched();
                            cx.notify();
                        });
                    }))
                    .child(div().flex_1().min_w_0().child(text_input(theme, &self.inputs.auto_expr))),
            )
            .child(preset_row);

        let preview_row = match draft.schedule_preview(now) {
            SchedulePreview::Valid(text) => Callout::new(theme, Tone::Neutral, text).icon(icon_px(IconName::CalendarClock, 13.)),
            SchedulePreview::Invalid(err) => Callout::new(theme, Tone::Danger, format!("Invalid schedule: {err}")).icon(icon_px(IconName::TriangleAlert, 13.)),
            SchedulePreview::Idle => Callout::new(theme, Tone::Neutral, "Choose a preset or enter a schedule to preview the next run.").icon(icon_px(IconName::CalendarClock, 13.)),
        };

        let runtime_hint = format!(
            "Runs with bot runtime · agent {} · effort {} · permission {}",
            bot.agent.as_str(), effort_label(bot.effort.as_deref().unwrap_or("")), permission_label(&bot.permission),
        );

        let (v_en, v_chk, v_save, v_cancel) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let mut form_actions = h_stack(6.).flex_wrap().justify_end()
            .child(btn(theme, "auto-check", "Check schedule").ghost().sm().on_click(move |_, _, cx| {
                v_chk.update(cx, |this, cx| {
                    this.sync_automation_draft_from_inputs(cx);
                    this.state.automation_draft.mark_schedule_touched();
                    match this.state.automation_draft.next_run_preview(mt_plugin_bots::now_ms()) {
                        Ok(text) => { this.state.notice = Some(text); cx.notify(); }
                        Err(e) => this.fail(e, cx),
                    }
                });
            }))
            .child(btn(theme, "auto-save", if editing.is_some() { "Save changes" } else { "Create" }).primary().sm().on_click(move |_, w, cx| {
                v_save.update(cx, |this, cx| {
                    this.sync_automation_draft_from_inputs(cx);
                    this.state.automation_draft.mark_schedule_touched();
                    match this.state.automation_save_action() {
                        Ok(action) => {
                            this.state.automation_draft.editing_id = None;
                            this.state.automation_draft.schedule_touched = false;
                            this.set_input_value(this.inputs.auto_title.clone(), String::new(), w, cx);
                            this.set_input_value(this.inputs.auto_expr.clone(), String::new(), w, cx);
                            this.set_textarea_value(this.inputs.auto_prompt.clone(), String::new(), w, cx);
                            this.dispatch(action, cx);
                        }
                        Err(err) => this.fail(err, cx),
                    }
                });
            }));
        if editing.is_some() {
            form_actions = form_actions.child(btn(theme, "auto-cancel", "Cancel edit").ghost().sm().on_click(move |_, w, cx| {
                v_cancel.update(cx, |this, cx| { this.state.start_new_automation(); this.sync_automation_inputs(w, cx); cx.notify(); });
            }));
        }

        let form_card = Card::new(theme)
            .gap(14.)
            .child(SectionHead::new(theme, if editing.is_some() { "Edit automation" } else { "New automation" }).icon(icon_px(IconName::Clock, 14.)).right(scope_row))
            .child(FormField::new(theme, "TEMPLATES").child(tpl_row))
            .child(FormField::new(theme, "TITLE").child(text_input(theme, &self.inputs.auto_title)))
            .child(FormField::new(theme, "PROMPT").child(text_area(theme, &self.inputs.auto_prompt)))
            .child(FormField::new(theme, "SCHEDULE").hint(runtime_hint).child(schedule_controls))
            .child(preview_row)
            .child(Hairline::new(theme))
            .child(
                h_stack(8.).flex_wrap().justify_between()
                    .child(
                        btn(theme, "auto-enabled", if draft.enabled { "Enabled" } else { "Disabled" })
                            .kind(if draft.enabled { mt_gpui_ui::ButtonKind::Secondary } else { mt_gpui_ui::ButtonKind::Ghost }).sm()
                            .on_click(move |_, _, cx| v_en.update(cx, |this, cx| { this.state.automation_draft.enabled = !this.state.automation_draft.enabled; cx.notify(); })),
                    )
                    .child(form_actions),
            );

        // Built-in Nightly Memory Tidy-up quick card when not yet created
        let mut sections: Vec<AnyElement> = vec![form_card.into_any_element()];
        if self.state.tidy_up_automation().is_none() {
            let (v_tt, v_tr) = (cx.entity().clone(), cx.entity().clone());
            sections.push(
                Card::new(theme)
                    .child(SectionHead::new(theme, TIDY_UP_TITLE).icon(icon_px(IconName::Sparkles, 14.)))
                    .child(clamp_text("Distill recent memory/*.md notes into MEMORY.md automatically every night.", theme.type_scale.small, theme.fg_dim.to_hsla(), 2))
                    .child(
                        h_stack(6.)
                            .child(btn(theme, "auto-tidy-enable", "Enable tidy-up").primary().sm().on_click(move |_, _, cx| {
                                v_tt.update(cx, |this, cx| match this.state.tidy_up_toggle_action() { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                            }))
                            .child(btn(theme, "auto-tidy-run", "Run now").ghost().sm().on_click(move |_, _, cx| {
                                v_tr.update(cx, |this, cx| match this.state.tidy_up_run_now_action() { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                            })),
                    )
                    .into_any_element(),
            );
        }

        // Automations list
        let mut auto_list = v_stack(10.).child(SectionHead::new(theme, "Automations").count(automations.len()));
        if automations.is_empty() {
            auto_list = auto_list.child(EmptyState::new(theme, "No automations yet", "Create one from a template or from a blank schedule.").icon(icon_px(IconName::Play, 22.)));
        }
        for auto in automations {
            let (id_run, id_del, enabled) = (auto.id.clone(), auto.id.clone(), auto.enabled);
            let schedule = format_schedule_label(auto.schedule_kind, &auto.schedule_expr);
            let last = auto.last_run_at.map(|ts| format_relative_time(Some(ts), now)).unwrap_or_else(|| "Never".into());
            let next = format_next_run(auto.next_run_at, now);
            let last_error = runs.iter().find(|r| r.automation_id == auto.id && r.error.as_deref().is_some_and(|e| !e.trim().is_empty())).and_then(|r| r.error.clone());
            let mut badges: Vec<AnyElement> = Vec::new();
            if auto.kind == BotAutomationKind::TidyUp { badges.push(PillBadge::new(theme, "Built-in", Tone::Accent).into_any_element()); }
            badges.push(PillBadge::new(theme, if enabled { "Enabled" } else { "Paused" }, if enabled { Tone::Ok } else { Tone::Neutral }).into_any_element());

            let (auto_title_click, auto_edit, auto_tog) = (auto.clone(), auto.clone(), auto.clone());
            let (v_run, v_tog, v_ed, v_del) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
            let mut card = Card::new(theme)
                .elevated(editing.as_deref() == Some(auto.id.as_str()))
                .child(
                    div()
                        .id(SharedString::from(format!("auto-title-{}", auto.id))).cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                            this.state.click_automation(&auto_title_click);
                            this.sync_automation_inputs(w, cx);
                            cx.notify();
                        }))
                        .child(card_title_row(theme, auto.title.clone(), badges)),
                )
                .child(
                    h_stack(12.).flex_wrap()
                        .child(meta_item(theme, IconName::Clock, schedule))
                        .child(meta_item(theme, IconName::Activity, format!("Last run {last}")))
                        .child(meta_item(theme, IconName::CalendarClock, format!("Next {next}"))),
                );
            if !auto.prompt.trim().is_empty() {
                card = card.child(clamp_text(auto.prompt.clone(), theme.type_scale.small, theme.fg_dim.to_hsla(), 2));
            }
            if let Some(s) = auto.last_summary.as_deref().filter(|s| !s.trim().is_empty()) {
                card = card.child(clamp_text(format!("Last summary: {s}"), theme.type_scale.micro, theme.fg_faint.to_hsla(), 1));
            }
            if let Some(err) = last_error {
                card = card.child(Callout::new(theme, Tone::Danger, format!("Last run failed: {err}")).icon(icon_px(IconName::TriangleAlert, 13.)));
            }
            card = card.child(Hairline::new(theme)).child(
                h_stack(6.).flex_wrap().justify_between()
                    .child(
                        h_stack(6.).flex_wrap()
                            .child(btn(theme, SharedString::from(format!("auto-run-{}", auto.id)), "Run now").sm().on_click(move |_, _, cx| {
                                let id = id_run.clone();
                                v_run.update(cx, |this, cx| this.dispatch(BotsAction::RunAutomation { automation_id: id }, cx));
                            }))
                            .child(btn(theme, SharedString::from(format!("auto-toggle-{}", auto.id)), if enabled { "Pause" } else { "Enable" }).ghost().sm().on_click(move |_, _, cx| {
                                let a = auto_tog.clone();
                                v_tog.update(cx, |this, cx| { let act = this.state.automation_toggle_action(&a); this.dispatch(act, cx); });
                            }))
                            .child(btn(theme, SharedString::from(format!("auto-edit-{}", auto.id)), "Edit").ghost().sm().on_click(move |_, w, cx| {
                                let a = auto_edit.clone();
                                v_ed.update(cx, |this, cx| { this.state.start_edit_automation(&a); this.sync_automation_inputs(w, cx); cx.notify(); });
                            })),
                    )
                    .child(btn(theme, SharedString::from(format!("auto-delete-{}", auto.id)), "Delete").danger().sm().on_click(move |_, _, cx| {
                        let id = id_del.clone();
                        v_del.update(cx, |this, cx| this.dispatch(BotsAction::DeleteAutomation { automation_id: id }, cx));
                    })),
            );
            auto_list = auto_list.child(card);
        }
        sections.push(auto_list.into_any_element());

        // Run history
        let mut history = v_stack(10.).child(SectionHead::new(theme, "Run history").count(runs.len()));
        if runs.is_empty() {
            history = history.child(EmptyState::new(theme, "No runs yet", "Automation runs and their transcripts will appear here.").icon(icon_px(IconName::Activity, 22.)));
        }
        for run in runs {
            let label = run_automation_label(&run, &title_map, &HashMap::new());
            let tone = match run.status {
                BotAutomationRunStatus::Running => Tone::Accent,
                BotAutomationRunStatus::Completed => Tone::Ok,
                BotAutomationRunStatus::Failed => Tone::Danger,
                BotAutomationRunStatus::Skipped => Tone::Warn,
                BotAutomationRunStatus::Quiet => Tone::Neutral,
            };
            let (rid, rid_cont, v_tr, v_co) = (run.id.clone(), run.id.clone(), cx.entity().clone(), cx.entity().clone());
            let mut card = Card::new(theme)
                .child(
                    h_stack(10.).justify_between()
                        .child(div().flex_1().min_w_0().child(EllipsisLine::new(label, theme.type_scale.base_md, theme.fg.to_hsla()).semibold()))
                        .child(
                            h_stack(6.).flex_none()
                                .child(PillBadge::new(theme, run_status_label(run.status), tone))
                                .child(div().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(format_relative_time(Some(run.started_at), now))),
                        ),
                )
                .child(
                    h_stack(12.).flex_wrap()
                        .child(meta_item(theme, IconName::Play, crate::state::run_summary_line(&run)))
                        .child(meta_item(theme, IconName::Timer, format!("{} attempt(s) · {}", run.attempts, format_duration_ms(run.duration_ms)))),
                );
            if let Some(s) = run.summary.as_deref().filter(|s| !s.trim().is_empty()) {
                card = card.child(render_markdown(s, &theme, &format!("run-{}", run.id)));
            }
            if !run.activity.is_empty() {
                card = card.child(clamp_text(format!("Activity: {}", run.activity.join(" · ")), theme.type_scale.micro, theme.fg_faint.to_hsla(), 1));
            }
            if let Some(err) = run.error.as_deref().filter(|e| !e.trim().is_empty()) {
                card = card.child(Callout::new(theme, Tone::Danger, err.to_string()).icon(icon_px(IconName::TriangleAlert, 13.)));
            }
            card = card.child(Hairline::new(theme)).child(
                h_stack(6.).flex_wrap()
                    .child(btn(theme, SharedString::from(format!("run-transcript-{}", run.id)), "Transcript").ghost().sm().on_click(move |_, _, cx| {
                        let id = rid.clone();
                        v_tr.update(cx, |this, cx| match this.state.open_run_transcript_action(&id) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                    }))
                    .child(btn(theme, SharedString::from(format!("run-continue-{}", run.id)), "Continue in chat").secondary().sm().on_click(move |_, _, cx| {
                        let id = rid_cont.clone();
                        v_co.update(cx, |this, cx| match this.state.continue_run_action(&id) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                    })),
            );
            history = history.child(card);
        }
        sections.push(history.into_any_element());

        v_stack(18.).children(sections).into_any_element()
    }

    fn sync_automation_draft_from_inputs(&mut self, cx: &Context<Self>) {
        self.state.automation_draft.title = self.inputs.auto_title.read(cx).value().to_string();
        self.state.automation_draft.prompt = self.inputs.auto_prompt.read(cx).value().to_string();
        self.state.automation_draft.expr = self.inputs.auto_expr.read(cx).value().to_string();
    }
}
