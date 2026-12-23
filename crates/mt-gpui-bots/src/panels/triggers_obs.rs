//! Triggers and Observability (Bot Insights) tab renderers for [`BotsView`]
//! built on `mt_gpui_ui`.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, FontWeight, Hsla, IntoElement, SharedString, Window};
use gpui_kit::assets::IconName;
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::{
    h_stack, v_stack, Callout, Card, EllipsisLine, EmptyState, FormField, Hairline, InsetRow,
    PageBody, PillBadge, SectionHead, SegmentedControl, SegmentedOption, StatTile, StatusDot, Tone,
};
use mt_plugin_bots::types::BotAutomationRunStatus;

use crate::actions::BotsAction;
use crate::chrome::{
    btn, card_title_row, clamp_text, icon_line_tip, icon_px, meta_item, text_area, text_input,
    toggle_switch,
};
use crate::model::{
    build_snippet_parts, format_cost_usd, format_gc_summary_text, format_relative_time,
    format_success_rate, format_token_count, format_trigger_status_summary, group_search_hits,
    select_observability_totals, trigger_action_meta, trigger_kind_meta, BOT_TRIGGER_ACTIONS,
    BOT_TRIGGER_KINDS, TRIGGER_COOLDOWN_PRESETS,
};
use crate::view::{text_block, BotsView};

fn run_status_dot(theme: GraphiteTheme, status: BotAutomationRunStatus) -> Hsla {
    match status {
        BotAutomationRunStatus::Running => theme.accent.to_hsla(),
        BotAutomationRunStatus::Completed => theme.ok.to_hsla(),
        BotAutomationRunStatus::Quiet => theme.fg_faint.to_hsla(),
        BotAutomationRunStatus::Failed => theme.danger.to_hsla(),
        BotAutomationRunStatus::Skipped => theme.warn.to_hsla(),
    }
}

fn trigger_status_badge(state: &str, label: &str) -> (String, Tone) {
    match state {
        "disabled" => ("Paused".into(), Tone::Neutral),
        "error" => ("Error".into(), Tone::Danger),
        "cooldown" => (label.into(), Tone::Warn),
        _ => ("Watching".into(), Tone::Ok),
    }
}

impl BotsView {
    // ------------------------------------------------------------- Triggers

    pub(crate) fn render_triggers_tab(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        if self.state.selected_bot().is_none() {
            return text_block("No bot selected.", theme.type_scale.small, theme.fg_faint.to_hsla());
        }
        let triggers = self.state.bot_triggers();
        let now = mt_plugin_bots::now_ms();
        let kind_meta = trigger_kind_meta(self.state.trigger_form.kind);
        let action_meta = trigger_action_meta(self.state.trigger_form.action);
        let editing = self.state.trigger_edit_id.clone();

        let mut list = v_stack(10.).child(SectionHead::new(theme, "Local event triggers").count(triggers.len()));
        if triggers.is_empty() {
            list = list.child(EmptyState::new(theme, "No triggers yet", "Watch a project for events and run an automation when they fire.").icon(icon_px(IconName::Zap, 22.)));
        }
        if let Some(res) = self.state.trigger_eval.clone() {
            list = list.child(Callout::new(
                theme, Tone::Neutral,
                format!("Evaluation: {} · matched={} fired={} deduped={} cooldown={}", res.summary, res.matched, res.fired, res.deduped, res.in_cooldown),
            ).icon(icon_px(IconName::Activity, 13.)));
        }
        for trigger in triggers {
            let status = format_trigger_status_summary(&trigger, now);
            let meta = trigger_kind_meta(trigger.kind);
            let (status_label, status_tone) = trigger_status_badge(status.state, &status.label);
            let badges = vec![
                PillBadge::new(theme, meta.label, Tone::Accent).into_any_element(),
                PillBadge::new(theme, status_label, status_tone).into_any_element(),
            ];
            let (id_eval, id_tog, id_del, enabled) = (trigger.id.clone(), trigger.id.clone(), trigger.id.clone(), trigger.enabled);
            let (t_click, t_edit) = (trigger.clone(), trigger.clone());
            let (v_ev, v_tg, v_ed, v_dl) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone());

            let mut card = Card::new(theme)
                .elevated(editing.as_deref() == Some(trigger.id.as_str()))
                .child(
                    div()
                        .id(SharedString::from(format!("trig-title-{}", trigger.id))).cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                            this.state.start_edit_trigger(&t_click);
                            this.trigger_enabled = t_click.enabled;
                            this.sync_trigger_inputs(w, cx);
                            cx.notify();
                        }))
                        .child(card_title_row(theme, trigger.title.clone(), badges)),
                )
                .child(
                    h_stack(12.).flex_wrap()
                        .child(meta_item(theme, IconName::Clock, format!("Cooldown {}s", trigger.cooldown_secs)))
                        .child(meta_item(theme, IconName::Activity, status.label)),
                );
            if let Some(p) = trigger.project_path.as_deref().filter(|s| !s.trim().is_empty()) {
                card = card.child(icon_line_tip(theme, SharedString::from(format!("trig-proj-{}", trigger.id)), IconName::Folder, p.to_string()));
            }
            if let Some(pat) = trigger.glob_or_pattern.as_deref().filter(|s| !s.trim().is_empty()) {
                card = card.child(meta_item(theme, IconName::Search, format!("Filter: {pat}")));
            }
            if !trigger.prompt_template.trim().is_empty() {
                card = card.child(clamp_text(trigger.prompt_template.clone(), theme.type_scale.small, theme.fg_dim.to_hsla(), 2));
            }
            if let Some(err) = trigger.last_error.as_deref().filter(|s| !s.trim().is_empty()) {
                card = card.child(Callout::new(theme, Tone::Danger, err.to_string()).icon(icon_px(IconName::TriangleAlert, 13.)));
            }
            card = card.child(Hairline::new(theme)).child(
                h_stack(6.).flex_wrap().justify_between()
                    .child(
                        h_stack(6.).flex_wrap()
                            .child(btn(theme, SharedString::from(format!("trig-eval-{}", trigger.id)), "Evaluate now").sm().on_click(move |_, _, cx| {
                                let id = id_eval.clone();
                                v_ev.update(cx, |this, cx| this.dispatch(BotsAction::EvaluateTrigger { id }, cx));
                            }))
                            .child(btn(theme, SharedString::from(format!("trig-toggle-{}", trigger.id)), if enabled { "Pause" } else { "Enable" }).ghost().sm().on_click(move |_, _, cx| {
                                let id = id_tog.clone();
                                v_tg.update(cx, |this, cx| this.dispatch(BotsAction::TriggerToggle { id, enabled: !enabled }, cx));
                            }))
                            .child(btn(theme, SharedString::from(format!("trig-edit-{}", trigger.id)), "Edit").ghost().sm().on_click(move |_, w, cx| {
                                let t = t_edit.clone();
                                v_ed.update(cx, |this, cx| { this.state.start_edit_trigger(&t); this.trigger_enabled = t.enabled; this.sync_trigger_inputs(w, cx); cx.notify(); });
                            })),
                    )
                    .child(btn(theme, SharedString::from(format!("trig-del-{}", trigger.id)), "Delete").danger().sm().on_click(move |_, _, cx| {
                        let id = id_del.clone();
                        v_dl.update(cx, |this, cx| this.dispatch(BotsAction::DeleteTrigger { id }, cx));
                    })),
            );
            list = list.child(card);
        }

        // Trigger form
        let (v_k, v_a, v_en, v_sub, v_can) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let kinds = SegmentedControl::new(
            theme, "trig-kind",
            BOT_TRIGGER_KINDS.iter().map(|k| SegmentedOption::new(k.kind, k.short_label)).collect(),
            self.state.trigger_form.kind,
        ).on_select(move |k, _, cx| v_k.update(cx, |this, cx| { this.state.trigger_form.kind = k; cx.notify(); }));
        let actions = SegmentedControl::new(
            theme, "trig-action",
            BOT_TRIGGER_ACTIONS.iter().map(|a| SegmentedOption::new(a.action, a.label)).collect(),
            self.state.trigger_form.action,
        ).on_select(move |a, _, cx| v_a.update(cx, |this, cx| { this.state.trigger_form.action = a; cx.notify(); }));

        let mut presets = h_stack(5.).flex_wrap();
        for &(secs_val, label) in &TRIGGER_COOLDOWN_PRESETS {
            let v_p = cx.entity().clone();
            let secs = secs_val.to_string();
            presets = presets.child(btn(theme, SharedString::from(format!("trig-cd-{secs_val}")), label).ghost().sm().on_click(move |_, w, cx| {
                let s = secs.clone();
                v_p.update(cx, |this, cx| {
                    this.state.trigger_form.cooldown = s.clone();
                    this.set_input_value(this.inputs.trigger_cooldown.clone(), s, w, cx);
                    cx.notify();
                });
            }));
        }

        let mut form_actions = h_stack(6.).flex_wrap().justify_end().child(
            btn(theme, "trig-submit", if editing.is_some() { "Save trigger" } else { "Create trigger" }).primary().sm().on_click(move |_, w, cx| {
                v_sub.update(cx, |this, cx| {
                    this.state.trigger_form.title = this.inputs.trigger_title.read(cx).value().to_string();
                    this.state.trigger_form.project_path = this.inputs.trigger_project.read(cx).value().to_string();
                    this.state.trigger_form.glob_or_pattern = this.inputs.trigger_pattern.read(cx).value().to_string();
                    this.state.trigger_form.prompt_template = this.inputs.trigger_prompt.read(cx).value().to_string();
                    this.state.trigger_form.cooldown = this.inputs.trigger_cooldown.read(cx).value().to_string();
                    this.state.trigger_form.enabled = this.trigger_enabled;
                    match this.state.trigger_submit_action() {
                        Ok(a) => {
                            this.state.clear_trigger_edit();
                            this.set_input_value(this.inputs.trigger_title.clone(), String::new(), w, cx);
                            this.set_input_value(this.inputs.trigger_project.clone(), String::new(), w, cx);
                            this.set_input_value(this.inputs.trigger_pattern.clone(), String::new(), w, cx);
                            this.set_textarea_value(this.inputs.trigger_prompt.clone(), String::new(), w, cx);
                            this.dispatch(a, cx);
                        }
                        Err(e) => this.fail(e, cx),
                    }
                });
            }),
        );
        if editing.is_some() {
            form_actions = form_actions.child(btn(theme, "trig-cancel-edit", "Cancel edit").ghost().sm().on_click(move |_, w, cx| {
                v_can.update(cx, |this, cx| { this.state.clear_trigger_edit(); this.sync_trigger_inputs(w, cx); cx.notify(); });
            }));
        }

        let form = Card::new(theme)
            .gap(14.)
            .child(SectionHead::new(theme, if editing.is_some() { "Edit trigger" } else { "New trigger" }).icon(icon_px(IconName::Zap, 14.)))
            .child(FormField::new(theme, "KIND").hint(kind_meta.description).child(kinds))
            .child(FormField::new(theme, "ACTION").hint(action_meta.description).child(actions))
            .child(Hairline::new(theme))
            .child(FormField::new(theme, "TITLE").child(text_input(theme, &self.inputs.trigger_title)))
            .child(FormField::new(theme, "PROJECT PATH").hint("Blank watches the bot's home project.").child(text_input(theme, &self.inputs.trigger_project)))
            .child(FormField::new(theme, kind_meta.pattern_label).hint(kind_meta.pattern_placeholder).child(text_input(theme, &self.inputs.trigger_pattern)))
            .child(FormField::new(theme, "PROMPT").child(text_area(theme, &self.inputs.trigger_prompt)))
            .child(Hairline::new(theme))
            .child(FormField::new(theme, "COOLDOWN").hint("Seconds between two firings of the same event.").child(v_stack(8.).child(text_input(theme, &self.inputs.trigger_cooldown)).child(presets)))
            .child(Hairline::new(theme))
            .child(
                h_stack(8.).flex_wrap().justify_between()
                    .child(toggle_switch(theme, "trig-enabled", self.trigger_enabled, if self.trigger_enabled { "Enabled" } else { "Paused" }).on_click(move |_, _, cx| {
                        v_en.update(cx, |this, cx| { this.trigger_enabled = !this.trigger_enabled; cx.notify(); });
                    }))
                    .child(form_actions),
            );

        v_stack(18.).id("bots-triggers-section").child(list).child(form).into_any_element()
    }

    // ------------------------------------------------------------- Observability

    pub(crate) fn render_observability_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let days = self.state.observability_days;
        let now = mt_plugin_bots::now_ms();
        let filter_label = self.state.obs_bot_filter.as_deref()
            .and_then(|id| self.state.snapshot.bots.iter().find(|b| b.id == id).map(|b| b.name.clone()))
            .unwrap_or_else(|| "All bots".into());

        let (v_win, v_flt, v_ref) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let window_row = SegmentedControl::new(
            theme, "obs-win",
            vec![SegmentedOption::new(7u32, "Last 7 days"), SegmentedOption::new(30u32, "Last 30 days")],
            days,
        ).on_select(move |d, _, cx| v_win.update(cx, |this, cx| {
            this.state.observability_days = d;
            this.dispatch(BotsAction::LoadObservability { days: Some(d) }, cx);
        }));

        let mut sections: Vec<AnyElement> = vec![
            h_stack(8.).flex_wrap().justify_between()
                .child(window_row)
                .child(
                    h_stack(6.).flex_wrap()
                        .child(btn(theme, "obs-bot-filter", format!("Bot: {filter_label}")).ghost().sm().on_click(move |_, _, cx| {
                            v_flt.update(cx, |this, cx| {
                                let ids: Vec<Option<String>> = std::iter::once(None).chain(this.state.snapshot.bots.iter().map(|b| Some(b.id.clone()))).collect();
                                let idx = ids.iter().position(|id| id.as_deref() == this.state.obs_bot_filter.as_deref()).unwrap_or(0);
                                this.state.obs_bot_filter = ids[(idx + 1) % ids.len()].clone();
                                cx.notify();
                            });
                        }))
                        .child(btn(theme, "obs-refresh", "Refresh").ghost().sm().on_click(move |_, _, cx| {
                            v_ref.update(cx, |this, cx| { let d = this.state.observability_days; this.dispatch(BotsAction::LoadObservability { days: Some(d) }, cx); });
                        })),
                )
                .into_any_element(),
        ];

        let Some(summary) = self.state.observability.clone() else {
            sections.push(EmptyState::new(theme, "Loading observability…", "Run metrics appear as soon as the first summary is generated.").icon(icon_px(IconName::ChartColumn, 22.)).into_any_element());
            return PageBody::new("bots-obs-scroll").children(sections).into_any_element();
        };

        let totals = select_observability_totals(&summary, days);
        sections.push(
            v_stack(10.)
                .child(SectionHead::new(theme, "Summary"))
                .child(
                    h_stack(8.).flex_wrap()
                        .child(StatTile::new(theme, "Runs", totals.runs_count.to_string()))
                        .child(StatTile::new(theme, "Success rate", format_success_rate(totals.success_rate, Some(totals.runs_count))))
                        .child(StatTile::new(theme, "Cost", format_cost_usd(totals.cost_usd)))
                        .child(StatTile::new(theme, "Tokens", format_token_count(totals.total_tokens))),
                )
                .into_any_element(),
        );

        // Per-bot rows
        let rows = self.state.observability_rows();
        if !rows.is_empty() {
            let mut per_bot = v_stack(6.).child(SectionHead::new(theme, "Per bot").count(rows.len()));
            for row in rows {
                per_bot = per_bot.child(
                    InsetRow::new(theme).horizontal()
                        .child(div().flex_1().min_w_0().child(EllipsisLine::new(row.bot_name, theme.type_scale.small, theme.fg.to_hsla()).semibold()))
                        .child(text_block(
                            format!("{} runs · {} · {} · {}", row.runs, format_success_rate(row.success_rate, Some(row.runs)), format_cost_usd(row.cost_usd), format_token_count(row.total_tokens)),
                            theme.type_scale.micro, theme.fg_dim.to_hsla(),
                        )),
                );
            }
            sections.push(per_bot.into_any_element());
        }

        // Recent runs
        let runs = self.state.bot_runs();
        let mut log = v_stack(6.).child(SectionHead::new(theme, "Recent runs").count(runs.len()));
        for run in runs.iter().take(10) {
            let (rid, v_det) = (run.id.clone(), cx.entity().clone());
            let detail = run.summary.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "No summary".into());
            let mut row = InsetRow::new(theme).horizontal()
                .child(StatusDot::new(run_status_dot(theme, run.status)))
                .child(
                    v_stack(2.).flex_1().min_w_0()
                        .child(
                            h_stack(8.).min_w_0()
                                .child(div().flex_1().min_w_0().child(EllipsisLine::new(crate::state::run_summary_line(run), theme.type_scale.small, theme.fg.to_hsla()).weight(FontWeight::MEDIUM)))
                                .child(div().flex_none().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(format_relative_time(Some(run.started_at), now))),
                        )
                        .child(clamp_text(detail, theme.type_scale.micro, theme.fg_dim.to_hsla(), 2)),
                );
            if let Some(err) = run.error.as_deref().filter(|s| !s.trim().is_empty()) {
                row = row.child(text_block(format!("Error: {err}"), theme.type_scale.micro, theme.danger.to_hsla()));
            }
            row = row.child(btn(theme, SharedString::from(format!("obs-run-{}", run.id)), "Details").ghost().sm().on_click(move |_, _, cx| {
                let id = rid.clone();
                v_det.update(cx, |this, cx| match this.state.open_run_transcript_action(&id) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
            }));
            log = log.child(row);
        }
        sections.push(log.into_any_element());

        // Transcript search
        let v_srch = cx.entity().clone();
        let mut search = v_stack(10.)
            .child(SectionHead::new(theme, "Transcript search"))
            .child(
                h_stack(6.)
                    .child(div().flex_1().min_w_0().child(text_input(theme, &self.inputs.obs_query)))
                    .child(btn(theme, "obs-search", "Search").primary().sm().on_click(move |_, _, cx| {
                        v_srch.update(cx, |this, cx| {
                            let query = this.inputs.obs_query.read(cx).value().to_string();
                            if query.trim().is_empty() { this.fail("Search query is required.".into(), cx); return; }
                            let bot_id = this.state.obs_bot_filter.clone().or_else(|| this.state.selected_bot_id.clone());
                            this.dispatch(BotsAction::SearchTranscripts { query, bot_id, limit: Some(50) }, cx);
                        });
                    })),
            );
        if let Some(results) = self.state.transcript_search.clone() {
            let grouped = group_search_hits(&results.hits);
            search = search.child(text_block(
                format!("{} match(es) in {} group(s) · truncated={}", results.total_matches, grouped.len(), results.truncated),
                theme.type_scale.micro, theme.fg_faint.to_hsla(),
            ));
            let query = results.query.clone();
            for group in grouped.into_iter().take(12) {
                let mut card = Card::new(theme).padding(10.).gap(6.).child(
                    h_stack(8.).justify_between()
                        .child(div().flex_1().min_w_0().child(EllipsisLine::new(group.label.clone(), theme.type_scale.small, theme.fg.to_hsla()).semibold()))
                        .child(text_block(format_relative_time(Some(group.latest_timestamp), now), theme.type_scale.micro, theme.fg_faint.to_hsla())),
                );
                for hit in group.hits.iter().take(3) {
                    let mut snip = h_stack(0.).flex_wrap();
                    for part in build_snippet_parts(&hit.snippet, &query) {
                        snip = snip.child(text_block(part.text, theme.type_scale.micro, if part.r#match { theme.warn } else { theme.fg_dim }.to_hsla()));
                    }
                    card = card.child(
                        h_stack(8.).items_start().pl(px(13.)).min_w_0()
                            .child(div().flex_none().w(px(56.)).text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(hit.role.clone()))
                            .child(div().flex_1().min_w_0().child(snip)),
                    );
                }
                if let Some(hit) = group.hits.first().cloned().filter(|_| group.source != "group") {
                    let hint = if group.run_id.as_deref().is_some_and(|id| !id.trim().is_empty()) { "Open run transcript" } else { "Open automation" };
                    let v_op = cx.entity().clone();
                    card = card.child(
                        h_stack(6.).justify_end().child(btn(theme, SharedString::from(format!("obs-open-{}", group.key)), hint).ghost().sm().on_click(move |_, w, cx| {
                            let h = hit.clone();
                            v_op.update(cx, |this, cx| {
                                if let Some(a) = this.state.click_transcript_hit(&h) { this.dispatch(a, cx); }
                                this.sync_automation_inputs(w, cx);
                                cx.notify();
                            });
                        })),
                    );
                }
                search = search.child(card);
            }
        }
        sections.push(search.into_any_element());

        // Attachment cleanup (GC)
        let (v_dry, v_clean) = (cx.entity().clone(), cx.entity().clone());
        let mut gc = v_stack(10.)
            .child(SectionHead::new(theme, "Attachment cleanup"))
            .child(
                h_stack(6.).flex_wrap()
                    .child(btn(theme, "gc-dry", "Dry run").sm().on_click(move |_, _, cx| v_dry.update(cx, |this, cx| this.dispatch(BotsAction::AttachmentsGc { dry_run: true }, cx))))
                    .child(btn(theme, "gc-clean", "Clean orphans").ghost().sm().on_click(move |_, _, cx| v_clean.update(cx, |this, cx| this.dispatch(BotsAction::AttachmentsGc { dry_run: false }, cx)))),
            );
        if let Some(res) = self.state.gc_result.clone() {
            gc = gc.child(Callout::new(theme, Tone::Neutral, format_gc_summary_text(&res)).icon(icon_px(IconName::Trash, 13.)));
        }
        sections.push(gc.into_any_element());

        PageBody::new("bots-obs-scroll").children(sections).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_status_badge_maps_every_state_to_one_quiet_tone() {
        let paused = trigger_status_badge("disabled", "Paused");
        assert!(paused.0 == "Paused" && paused.1 == Tone::Neutral);
        let failed = trigger_status_badge("error", "boom");
        assert!(failed.0 == "Error" && failed.1 == Tone::Danger);
        let cooling = trigger_status_badge("cooldown", "Cooldown 5m");
        assert!(cooling.0 == "Cooldown 5m" && cooling.1 == Tone::Warn);
        let watching = trigger_status_badge("watching", "ignored");
        assert!(watching.0 == "Watching" && watching.1 == Tone::Ok);
    }

    #[test]
    fn run_status_dot_uses_the_semantic_tokens_in_both_themes() {
        for theme in [GraphiteTheme::dark(), GraphiteTheme::light()] {
            assert_eq!(run_status_dot(theme, BotAutomationRunStatus::Running), theme.accent.to_hsla());
            assert_eq!(run_status_dot(theme, BotAutomationRunStatus::Completed), theme.ok.to_hsla());
            assert_eq!(run_status_dot(theme, BotAutomationRunStatus::Quiet), theme.fg_faint.to_hsla());
            assert_eq!(run_status_dot(theme, BotAutomationRunStatus::Failed), theme.danger.to_hsla());
            assert_eq!(run_status_dot(theme, BotAutomationRunStatus::Skipped), theme.warn.to_hsla());
        }
    }
}
