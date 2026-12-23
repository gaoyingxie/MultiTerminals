//! Gate approval and final human sign-off inspector panels built on [`mt_gpui_ui`].

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, FontWeight, SharedString};
use mt_gpui_theme::gpui_compat::{themed_textarea, ComponentIconName as IconName};
use mt_gpui_ui::{h_stack, v_stack, ActionChip, FormField, Hairline, PillBadge, Tone};
use mt_plugin_workflows::types::{
    WorkflowRun, WorkflowStepKind, WorkflowStepRun, WorkflowStepSpec, WorkflowStepStatus,
};

use crate::actions::WorkflowsAction;
use crate::model::step_status_label;
use crate::state::{
    can_apply_review_bounce, can_clean_merged_worktrees, can_decide_gate, can_merge_all,
    can_reject_gate, can_signoff, can_worktree_clean, can_worktree_diff, can_worktree_merge,
    find_latest_review_verdict, gate_skip_candidates, review_verdict_is_reject,
    unmerged_worktree_steps, worktree_state_label, worktree_step_pairs, InspectorTab,
};

use super::chrome::{
    body_copy, btn, callout, decision_hero_card, hint, icon_px, panel_body, panel_card,
    section_label, step_status_color, verdict_card, wash,
};
use super::WorkflowsWorkspace;

impl WorkflowsWorkspace {
    fn submit_signoff(&mut self, merge: bool, window: &mut gpui::Window, cx: &mut Context<Self>) {
        self.state.signoff_note = self.inputs.signoff_note.read(cx).value().to_string();
        if let Some(action) = self.state.signoff_action(merge) {
            self.clear_area(&self.inputs.signoff_note, window, cx);
            self.dispatch(action, cx);
        }
    }
    pub(super) fn render_gate_panel(
        &mut self,
        run: &WorkflowRun,
        spec: &WorkflowStepSpec,
        sr: &WorkflowStepRun,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let waiting = can_decide_gate(spec, sr);
        let accent = if waiting { theme.warn } else { step_status_color(&theme, sr.status) };
        let title = if waiting { "Waiting for your approval".into() } else { format!("{} ({})", spec.title, step_status_label(sr.status)) };
        let desc = if spec.role_prompt.trim().is_empty() {
            "Review upstream plan & contract artifacts before approving downstream execution.".into()
        } else {
            spec.role_prompt.clone()
        };
        let mut col = panel_body().child(decision_hero_card(
            theme,
            accent,
            if waiting { wash(theme.warn, 0.45) } else { theme.rule.to_hsla() },
            title,
            if waiting { "Awaiting approval" } else { step_status_label(sr.status) },
            if waiting { Tone::Warn } else { Tone::Neutral },
            desc,
        ));

        if waiting {
            let candidates = gate_skip_candidates(run, &spec.id);
            if candidates.len() > 1 {
                let mut row = h_stack(6.).flex_wrap();
                for cand in candidates {
                    let checked = self.state.gate_skips.contains(&cand.id);
                    let id = cand.id.clone();
                    row = row.child(
                        ActionChip::new(theme, SharedString::from(format!("wf-gate-skip-{}", cand.id)), format!("Skip {}", cand.title))
                            .active(checked)
                            .icon(icon_px(if checked { IconName::CircleCheck } else { IconName::Square }, 12.))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                                this.state.toggle_gate_skip(&id);
                                cx.notify();
                            })),
                    );
                }
                col = col.child(FormField::new(theme, "Optional branches").child(row));
            }
            let reject_ok = can_reject_gate(spec, sr);
            col = col
                .child(
                    FormField::new(theme, "Decision note (optional approval note or revision feedback)")
                        .child(themed_textarea(&theme, &self.inputs.gate_note, 76.)),
                )
                .child(
                    h_stack(6.).flex_wrap()
                        .child(
                            btn(theme, "wf-gate-approve", "Approve & Continue").primary().icon(icon_px(IconName::Check, 12.5))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.state.gate_note = this.inputs.gate_note.read(cx).value().to_string();
                                    if let Some(action) = this.state.gate_approve_action() {
                                        this.clear_area(&this.inputs.gate_note, window, cx);
                                        this.state.gate_skips.clear();
                                        this.dispatch(action, cx);
                                    }
                                })),
                        )
                        .child(
                            btn(theme, "wf-gate-reject", "Request Revision (Bounce)").danger().icon(icon_px(IconName::RotateCw, 12.5))
                                .disabled(!reject_ok)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.state.gate_note = this.inputs.gate_note.read(cx).value().to_string();
                                    if let Some(action) = this.state.gate_reject_action() {
                                        this.clear_area(&this.inputs.gate_note, window, cx);
                                        this.dispatch(action, cx);
                                    }
                                })),
                        )
                        .child(
                            btn(theme, "wf-gate-artifacts", "Inspect / Edit Contract Artifacts").ghost().icon(icon_px(IconName::FileText, 12.5))
                                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.switch_inspector_tab(InspectorTab::Artifacts, cx))),
                        ),
                );
            if !reject_ok {
                col = col.child(hint(theme, "This gate has no upstream dependency to bounce back to."));
            }
        } else if let Some(text) = sr.gate_note.clone().or_else(|| sr.summary.clone()) {
            col = col.child(panel_card(theme).child(body_copy(theme, text)));
        }
        col.into_any_element()
    }

    pub(super) fn render_signoff_panel(
        &mut self,
        run: &WorkflowRun,
        spec: &WorkflowStepSpec,
        sr: &WorkflowStepRun,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let waiting = can_signoff(spec, sr);
        let latest_review = find_latest_review_verdict(run).and_then(|review_sr| {
            let verdict = review_sr.review_verdict.as_ref()?;
            let reviewer_title = run.steps_spec.iter().find(|s| s.id == review_sr.step_id)
                .map(|s| s.title.clone()).unwrap_or_else(|| review_sr.step_id.clone());
            Some((reviewer_title, verdict.clone()))
        });
        let is_rejected = latest_review.as_ref().is_some_and(|(_, v)| review_verdict_is_reject(v));
        let unmerged = unmerged_worktree_steps(run);
        let wt_steps = worktree_step_pairs(run);

        let accent = if is_rejected { theme.danger } else if waiting { theme.warn } else { step_status_color(&theme, sr.status) };
        let border = if is_rejected { wash(theme.danger, 0.45) } else if waiting { wash(theme.warn, 0.45) } else { theme.rule.to_hsla() };
        let title = if waiting {
            if is_rejected { "Review reported REJECT".into() } else { "Ready for final human sign-off".into() }
        } else {
            format!("{} ({})", spec.title, step_status_label(sr.status))
        };
        let desc = if spec.role_prompt.trim().is_empty() {
            "Inspect reviewer findings, artifacts, and repository changes before completing the run.".into()
        } else {
            spec.role_prompt.clone()
        };
        let (badge_text, badge_tone) = if waiting {
            if is_rejected { ("REJECT", Tone::Danger) } else { ("Sign-off", Tone::Warn) }
        } else {
            (step_status_label(sr.status), Tone::Neutral)
        };

        let mut col = panel_body().child(decision_hero_card(theme, accent, border, title, badge_text, badge_tone, desc));

        if let Some((reviewer_title, verdict)) = &latest_review {
            col = col.child(verdict_card(theme, reviewer_title, verdict, run));
            if waiting && can_apply_review_bounce(run, sr) && is_rejected {
                let names: Vec<String> = verdict.bounce_to.iter().map(|t| {
                    run.steps_spec.iter().find(|s| s.id == t.step_id).map(|s| s.title.clone()).unwrap_or_else(|| t.step_id.clone())
                }).collect();
                col = col.child(
                    self.action_btn("wf-signoff-apply-bounce", format!("Apply Reviewer Bounce ({})", names.join(", ")), cx, |s| s.apply_review_bounce_action())
                        .danger().icon(icon_px(IconName::RotateCw, 12.5)),
                );
            }
        }

        if sr.status == WorkflowStepStatus::Completed && !unmerged.is_empty() {
            let count = unmerged.len();
            col = col.child(
                callout(theme, Tone::Warn, format!("{count} isolated worktree(s) have not been merged into the main repository yet."))
                    .action(self.action_btn("wf-signoff-merge-all-warn", format!("Merge All ({count})"), cx, |s| s.worktree_merge_all_action()).primary()),
            );
        }

        if waiting {
            let agent_steps: Vec<&WorkflowStepSpec> = run.steps_spec.iter().filter(|s| s.kind == WorkflowStepKind::Agent).collect();
            let bounce_target_title = self.state.signoff_bounce_target.as_deref()
                .or_else(|| agent_steps.first().map(|s| s.id.as_str()))
                .and_then(|id| run.steps_spec.iter().find(|s| s.id == id))
                .map(|s| s.title.clone()).unwrap_or_else(|| "Step".into());

            let mut actions = h_stack(6.).flex_wrap();
            if unmerged.is_empty() {
                let mut complete = btn(theme, "wf-signoff-complete", "Approve & Complete Run").icon(icon_px(IconName::Check, 12.5));
                if !is_rejected { complete = complete.primary(); }
                actions = actions.child(complete.on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.submit_signoff(false, w, cx))));
            } else {
                let mut merge_btn = btn(theme, "wf-signoff-merge-complete", format!("Merge All ({}) & Complete Run", unmerged.len()));
                if !is_rejected { merge_btn = merge_btn.primary(); }
                actions = actions
                    .child(merge_btn.on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.submit_signoff(true, w, cx))))
                    .child(btn(theme, "wf-signoff-complete", "Complete Without Merging").on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.submit_signoff(false, w, cx))));
            }
            if !agent_steps.is_empty() {
                actions = actions
                    .child(btn(theme, "wf-signoff-bounce-target", format!("Bounce: {bounce_target_title}")).ghost().on_click(
                        cx.listener(|this, _: &ClickEvent, _w, cx| {
                            let ids: Vec<String> = this.state.selected_run()
                                .map(|r| r.steps_spec.iter().filter(|s| s.kind == WorkflowStepKind::Agent).map(|s| s.id.clone()).collect())
                                .unwrap_or_default();
                            if ids.is_empty() { return; }
                            let cur = this.state.signoff_bounce_target.as_deref().unwrap_or(ids[0].as_str());
                            let pos = ids.iter().position(|id| id == cur).unwrap_or(0);
                            this.state.signoff_bounce_target = Some(ids[(pos + 1) % ids.len()].clone());
                            cx.notify();
                        }),
                    ))
                    .child(btn(theme, "wf-signoff-bounce", "Bounce Selected Step").danger().on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            this.state.signoff_note = this.inputs.signoff_note.read(cx).value().to_string();
                            if let Some(action) = this.state.signoff_bounce_action() {
                                this.clear_area(&this.inputs.signoff_note, window, cx);
                                this.dispatch(action, cx);
                            }
                        },
                    )));
            }
            actions = actions.child(
                btn(theme, "wf-signoff-artifacts", "Inspect Review & Artifacts").ghost().icon(icon_px(IconName::FileText, 12.5))
                    .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.switch_inspector_tab(InspectorTab::Artifacts, cx))),
            );
            col = col
                .child(FormField::new(theme, "Sign-off note (optional)").child(themed_textarea(&theme, &self.inputs.signoff_note, 76.)))
                .child(actions);
        } else if let Some(text) = sr.gate_note.clone().or_else(|| sr.summary.clone()) {
            col = col.child(panel_card(theme).child(body_copy(theme, text)));
        }

        if !wt_steps.is_empty() {
            let mut head_btns = h_stack(4.);
            if can_merge_all(run) {
                head_btns = head_btns.child(
                    self.action_btn("wf-wt-merge-all", format!("Merge All ({})", unmerged.len()), cx, |s| s.worktree_merge_all_action()).primary(),
                );
            }
            if can_clean_merged_worktrees(run) {
                head_btns = head_btns.child(
                    self.action_btn("wf-wt-clean-run", "Clean Merged", cx, |s| s.worktree_clean_run_action(false)).ghost(),
                );
            }
            let mut wt_box = panel_card(theme).gap(px(10.))
                .child(
                    h_stack(8.).justify_between().flex_wrap()
                        .child(section_label(theme, format!("Isolated worktrees ({} · {} unmerged)", wt_steps.len(), unmerged.len())))
                        .child(head_btns),
                )
                .child(Hairline::new(theme));
            for (w_spec, w_sr) in wt_steps {
                let Some(wt) = w_sr.worktree.clone() else { continue };
                let (diff_id, merge_id, clean_id) = (w_spec.id.clone(), w_spec.id.clone(), w_spec.id.clone());
                let mut btns = h_stack(3.);
                if can_worktree_diff(&w_sr) {
                    btns = btns.child(btn(theme, SharedString::from(format!("wf-wt-row-diff-{}", w_spec.id)), "Diff").ghost().on_click(
                        cx.listener(move |this, _: &ClickEvent, _w, cx| {
                            if this.state.select_step(&diff_id) {
                                this.switch_inspector_tab(InspectorTab::Worktree, cx);
                                this.sync_canvas(cx);
                            }
                        }),
                    ));
                }
                if can_worktree_merge(&w_sr) {
                    let merge_run_id = run.id.clone();
                    btns = btns.child(btn(theme, SharedString::from(format!("wf-wt-row-merge-{}", w_spec.id)), "Merge").on_click(
                        cx.listener(move |this, _: &ClickEvent, _w, cx| {
                            this.dispatch(WorkflowsAction::WorktreeMerge { run_id: merge_run_id.clone(), step_id: merge_id.clone() }, cx);
                        }),
                    ));
                }
                if can_worktree_clean(&w_sr) {
                    btns = btns.child(btn(theme, SharedString::from(format!("wf-wt-row-clean-{}", w_spec.id)), "Clean").danger().on_click(
                        cx.listener(move |this, _: &ClickEvent, _w, cx| {
                            if this.state.select_step(&clean_id) {
                                if let Some(action) = this.state.worktree_clean_action(false) { this.dispatch(action, cx); }
                            }
                        }),
                    ));
                }
                wt_box = wt_box.child(
                    h_stack(6.).justify_between().flex_wrap()
                        .child(
                            v_stack(2.).min_w_0()
                                .child(
                                    h_stack(6.)
                                        .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(theme.fg.to_hsla()).child(w_spec.title))
                                        .child(PillBadge::new(theme, worktree_state_label(&wt), Tone::Neutral)),
                                )
                                .child(div().text_size(px(10.5)).font_family(mt_gpui_theme::MONO_FONT_FAMILY).text_color(theme.fg_faint.to_hsla()).child(wt.branch)),
                        )
                        .child(btns),
                );
            }
            col = col.child(wt_box);
        }
        col.into_any_element()
    }
}
