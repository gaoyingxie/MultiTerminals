//! Main run view: attention bar, canvas + inspector split, and agent step panel.

use gpui::prelude::*;
use gpui::{
    div, px, relative, AnyElement, ClickEvent, Context, CursorStyle, FontWeight, MouseButton,
};
use mt_gpui_theme::gpui_compat::{
    colored_icon, themed_textarea, ComponentIconName as IconName,
};
use mt_gpui_ui::{h_stack, v_stack, EllipsisLine, FormField, PillBadge, Tone};
use mt_plugin_workflows::types::{
    WorkflowRun, WorkflowStepKind, WorkflowStepRun, WorkflowStepSpec, WorkflowStepStatus,
    WorkflowWorkspaceMode,
};

use crate::model::{
    extract_step_transcript, format_duration_ms, format_step_model_line, format_tokens_compact,
    step_status_label,
};
use crate::state::{
    can_bounce_step, can_retry_step, can_stop_step, review_rule_line, review_verdict_is_reject,
    workspace_mode_label, InspectorTab, WorkspaceTab,
};

use super::chrome::{
    banner_strip, body_copy, btn, callout, ghost_tab, hint, kv_line, mono_box, panel_body,
    panel_card, section_label, status_dot_ring, step_status_color, step_status_tone, verdict_card,
    WorkflowsResponsiveLayout, MIN_INSPECTOR_WIDTH,
};
use super::WorkflowsWorkspace;

impl WorkflowsWorkspace {
    pub(super) fn render_main(
        &mut self,
        layout: WorkflowsResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let topbar = self.render_topbar(layout, cx);
        let mut center = v_stack(0.).flex_1().min_w_0().h_full().child(topbar);

        if let Some(err) = self.state.error.clone() {
            center = center.child(banner_strip(
                theme,
                callout(theme, Tone::Danger, err).action(btn(theme, "wf-dismiss-error", "Dismiss").ghost().on_click(
                    cx.listener(|this, _: &ClickEvent, _w, cx| { this.state.error = None; cx.notify(); }),
                )),
            ));
        }
        if let Some(notice) = self.state.notice.clone() {
            center = center.child(banner_strip(
                theme,
                callout(theme, Tone::Accent, notice).action(btn(theme, "wf-dismiss-notice", "Dismiss").ghost().on_click(
                    cx.listener(|this, _: &ClickEvent, _w, cx| { this.state.notice = None; cx.notify(); }),
                )),
            ));
        }

        if self.state.tab == WorkspaceTab::Templates {
            return center.child(self.render_templates_body(cx)).into_any_element();
        }

        if let Some(run) = self.state.selected_run().cloned() {
            if let Some(bar) = self.render_attention_bar(&run, cx) {
                center = center.child(bar);
            }
        }

        let canvas = div().flex_1().min_w_0().min_h(px(140.)).relative().overflow_hidden().child(self.canvas.clone());
        let mut body = div().relative().flex().flex_row().flex_1().min_h_0().child(canvas);

        if let Some(inspector) = self.render_inspector(layout, cx) {
            if layout.inspector_overlay {
                body = body.child(
                    div()
                        .id("wf-inspector-overlay-scrim")
                        .absolute().top(px(0.)).left(px(0.)).size_full()
                        .flex().flex_row().justify_end().bg(theme.scrim.to_hsla())
                        .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                            this.inspector_narrow_open = false;
                            cx.notify();
                        }))
                        .child(
                            div().id("wf-inspector-overlay-shell").h_full()
                                .on_click(cx.listener(|_this, _: &ClickEvent, _w, cx| cx.stop_propagation()))
                                .child(inspector),
                        ),
                );
            } else {
                body = body
                    .child(
                        div()
                            .id("wf-canvas-resizer")
                            .flex_none().w(px(6.)).h_full().cursor(CursorStyle::ResizeLeftRight)
                            .bg(theme.rule.to_hsla()).hover(|s| s.bg(theme.accent.to_hsla()))
                            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_resizer_mouse_down)),
                    )
                    .child(inspector);
            }
        }

        center.child(body).into_any_element()
    }

    fn render_attention_bar(&mut self, run: &WorkflowRun, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = self.theme;
        let waiting = run.step_runs.iter().find(|sr| {
            matches!(sr.status, WorkflowStepStatus::WaitingGate | WorkflowStepStatus::WaitingSignoff)
                && run.steps_spec.iter().any(|s| s.id == sr.step_id && Some(s.id.as_str()) != self.state.selected_step_id.as_deref())
        })?;
        let spec = run.steps_spec.iter().find(|s| s.id == waiting.step_id)?;
        let has_reject = waiting.status == WorkflowStepStatus::WaitingSignoff
            && run.step_runs.iter().any(|s| s.review_verdict.as_ref().is_some_and(review_verdict_is_reject));
        let (verb, jump_label) = if waiting.status == WorkflowStepStatus::WaitingGate {
            ("is waiting for your gate approval", "Review Gate →")
        } else if has_reject {
            ("has a REJECT verdict from Review — action needed", "Review Sign-off →")
        } else {
            ("is ready for final sign-off", "Review Sign-off →")
        };
        let step_id = spec.id.clone();
        let bar = callout(theme, if has_reject { Tone::Danger } else { Tone::Accent }, format!("{} {verb}", spec.title))
            .action(btn(theme, "wf-jump-waiting", jump_label).ghost().on_click(cx.listener(
                move |this, _: &ClickEvent, _w, cx| {
                    if this.state.select_step(&step_id) {
                        this.state.inspector_tab = InspectorTab::Step;
                        this.inspector_visible = true;
                        this.inspector_narrow_open = true;
                        this.sync_canvas(cx);
                        cx.notify();
                    }
                },
            )));
        Some(banner_strip(theme, bar).into_any_element())
    }

    fn render_inspector(&mut self, layout: WorkflowsResponsiveLayout, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !layout.show_inspector { return None; }
        let theme = self.theme;
        let content = match self.state.tab {
            WorkspaceTab::Runs => self.render_run_inspector(&self.state.selected_run().cloned()?, cx),
            WorkspaceTab::Templates => {
                self.state.template_draft.as_ref()?;
                self.render_template_inspector(cx)
            }
        };
        let mut panel = v_stack(0.)
            .id("wf-inspector")
            .w(px(layout.inspector_width)).min_w(px(MIN_INSPECTOR_WIDTH)).h_full().flex_none()
            .overflow_y_scroll().bg(theme.surface.to_hsla()).border_l_1()
            .border_color(if layout.inspector_overlay { theme.rule_strong } else { theme.rule }.to_hsla());
        if layout.inspector_overlay {
            // The workspace top bar already owns `wf-toggle-inspector` (visible in
            // docked and overlay mode) and the scrim closes on click, so this strip
            // only labels the panel instead of adding a second close entry.
            panel = panel.child(
                h_stack(6.).flex_none().px(px(12.)).py(px(6.))
                    .border_b_1().border_color(theme.rule.to_hsla())
                    .child(section_label(theme, "INSPECTOR")),
            );
        }
        Some(panel.child(content).into_any_element())
    }

    fn render_run_inspector(&mut self, run: &WorkflowRun, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(spec) = self.state.selected_spec().cloned() else {
            return div().p(px(16.)).child(body_copy(theme, "Select a node to inspect the step.")).into_any_element();
        };
        let Some(sr) = run.step_runs.iter().find(|s| s.step_id == spec.id).cloned() else {
            return div().p(px(16.)).child(body_copy(theme, "No run state for this step.")).into_any_element();
        };

        let is_active = matches!(sr.status, WorkflowStepStatus::Running | WorkflowStepStatus::WaitingGate | WorkflowStepStatus::WaitingSignoff);
        let has_wt_tab = sr.worktree.is_some()
            || (spec.kind == WorkflowStepKind::Agent && spec.workspace_mode == WorkflowWorkspaceMode::Worktree);
        let artifacts_label = if self.state.artifacts_run_id.as_deref() == Some(run.id.as_str()) && !self.state.artifacts.is_empty() {
            format!("Artifacts ({})", self.state.artifacts.len())
        } else {
            "Artifacts".into()
        };

        let mut tabs = h_stack(3.)
            .child(
                ghost_tab(theme, "wf-insp-tab-step", if spec.kind == WorkflowStepKind::Agent { "Step Session" } else { "Decision" }, self.state.inspector_tab == InspectorTab::Step)
                    .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.switch_inspector_tab(InspectorTab::Step, cx))),
            )
            .child(
                ghost_tab(theme, "wf-insp-tab-artifacts", artifacts_label, self.state.inspector_tab == InspectorTab::Artifacts)
                    .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.switch_inspector_tab(InspectorTab::Artifacts, cx))),
            );
        if has_wt_tab {
            tabs = tabs.child(
                ghost_tab(theme, "wf-insp-tab-worktree", "Worktree", self.state.inspector_tab == InspectorTab::Worktree)
                    .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.switch_inspector_tab(InspectorTab::Worktree, cx))),
            );
        }

        let head = v_stack(8.)
            .px(px(14.)).pt(px(12.)).pb(px(10.)).border_b_1().border_color(theme.rule.to_hsla())
            .child(
                h_stack(7.).min_w_0()
                    .child(status_dot_ring(step_status_color(&theme, sr.status), 8., is_active))
                    .child(div().flex_1().min_w_0().child(EllipsisLine::new(spec.title.clone(), 13.5, theme.fg.to_hsla()).semibold()))
                    .child(PillBadge::new(theme, step_status_label(sr.status), step_status_tone(sr.status))),
            )
            .child(
                v_stack(3.).min_w_0()
                    .child(kv_line(theme, "Model", format_step_model_line(&spec)))
                    .child(kv_line(theme, "Workspace", workspace_mode_label(spec.workspace_mode))),
            )
            .child(tabs);

        let content = match self.state.inspector_tab {
            InspectorTab::Step => match spec.kind {
                WorkflowStepKind::Gate => self.render_gate_panel(run, &spec, &sr, cx),
                WorkflowStepKind::Signoff => self.render_signoff_panel(run, &spec, &sr, cx),
                WorkflowStepKind::Agent => self.render_agent_panel(run, &spec, &sr, cx),
            },
            InspectorTab::Artifacts => self.render_artifacts_panel(run, cx),
            InspectorTab::Worktree => self.render_worktree_panel(run, &spec, &sr, cx),
        };
        v_stack(0.).flex_1().min_w_0().child(head).child(content).into_any_element()
    }

    fn render_agent_panel(
        &mut self,
        run: &WorkflowRun,
        spec: &WorkflowStepSpec,
        sr: &WorkflowStepRun,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let mut col = panel_body();

        let mut actions = h_stack(6.).flex_wrap();
        let has_action = can_stop_step(spec, sr) || can_retry_step(spec, sr) || can_bounce_step(spec, sr);
        if can_stop_step(spec, sr) {
            actions = actions.child(self.action_btn("wf-step-stop", "Stop Step", cx, |s| s.stop_step_action()).danger());
        }
        if can_retry_step(spec, sr) {
            actions = actions.child(self.action_btn("wf-step-retry", "Retry Step", cx, |s| s.retry_step_action()).primary());
        }
        if can_bounce_step(spec, sr) {
            let label = if self.state.bounce_open { "Cancel Bounce" } else { "Bounce / Re-run…" };
            actions = actions.child(btn(theme, "wf-step-bounce-toggle", label).ghost().on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| {
                    this.state.bounce_open = !this.state.bounce_open;
                    if !this.state.bounce_open {
                        this.state.bounce_reason.clear();
                        this.clear_area(&this.inputs.bounce_reason, window, cx);
                    }
                    cx.notify();
                },
            )));
        }
        col = col.child(if has_action { actions.into_any_element() } else { hint(theme, "No actions available for this step state.").into_any_element() });

        if self.state.bounce_open && can_bounce_step(spec, sr) {
            let resume = self.state.bounce_resume_existing;
            col = col.child(
                panel_card(theme)
                    .child(themed_textarea(&theme, &self.inputs.bounce_reason, 68.))
                    .child(
                        h_stack(8.).flex_wrap()
                            .child(
                                h_stack(5.).id("wf-bounce-resume").cursor_pointer()
                                    .text_size(px(11.)).text_color(theme.fg_dim.to_hsla()).hover(|s| s.text_color(theme.fg.to_hsla()))
                                    .child(colored_icon(
                                        if resume { IconName::CircleCheck } else { IconName::Square },
                                        12.,
                                        if resume { theme.accent } else { theme.fg_faint }.to_hsla(),
                                    ))
                                    .child("Keep previous session context")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                                        this.state.bounce_resume_existing = !this.state.bounce_resume_existing;
                                        cx.notify();
                                    })),
                            )
                            .child(div().flex_1())
                            .child(btn(theme, "wf-bounce-go", format!("Re-run {}", spec.title)).primary().on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    this.state.bounce_reason = this.inputs.bounce_reason.read(cx).value().to_string();
                                    if let Some(action) = this.state.bounce_action() {
                                        this.clear_area(&this.inputs.bounce_reason, window, cx);
                                        this.state.bounce_open = false;
                                        this.dispatch(action, cx);
                                    }
                                },
                            )))
                            .child(btn(theme, "wf-bounce-cancel", "Cancel").ghost().on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    this.state.bounce_open = false;
                                    this.state.bounce_reason.clear();
                                    this.clear_area(&this.inputs.bounce_reason, window, cx);
                                    cx.notify();
                                },
                            ))),
                    ),
            );
        }

        if sr.waiting_approval {
            let tool = sr.approval_tool.as_deref().map(|t| format!(" ({t})")).unwrap_or_default();
            col = col.child(callout(theme, Tone::Warn, format!("Needs owner attention: approval requested{tool}")));
        }
        if let Some(err) = &sr.error { col = col.child(callout(theme, Tone::Danger, err.clone())); }
        if let Some(verdict) = &sr.review_verdict { col = col.child(verdict_card(theme, &spec.title, verdict, run)); }
        if spec.review_config.is_some() { col = col.child(hint(theme, review_rule_line(spec))); }

        if let Some(summary) = &sr.summary {
            let mut meta = Vec::new();
            if sr.usage.total_tokens > 0 { meta.push(format!("{} tok", format_tokens_compact(sr.usage.total_tokens))); }
            if let (Some(s), Some(f)) = (sr.started_at, sr.finished_at) { if f >= s { meta.push(format_duration_ms(f - s)); } }
            if sr.attempt > 1 { meta.push(format!("attempt #{}", sr.attempt)); }
            let raw_mode = self.state.summary_raw_mode;
            let body: AnyElement = if raw_mode {
                mono_box(theme, "wf-step-summary-raw", None, summary.clone()).into_any_element()
            } else {
                crate::markdown::render_markdown_with_links(summary, &theme, "wf-step-summary", self.open_path_callback(cx))
            };
            let mut head_left = h_stack(7.).flex_wrap().child(section_label(theme, "Step Output"));
            if !meta.is_empty() { head_left = head_left.child(hint(theme, meta.join(" · "))); }
            let toggles = h_stack(3.)
                .child(ghost_tab(theme, "wf-summary-formatted", "Formatted", !raw_mode).on_click(cx.listener(
                    |this, _: &ClickEvent, _w, cx| { if this.state.set_summary_raw_mode(false) { cx.notify(); } },
                )))
                .child(ghost_tab(theme, "wf-summary-raw", "Raw", raw_mode).on_click(cx.listener(
                    |this, _: &ClickEvent, _w, cx| { if this.state.set_summary_raw_mode(true) { cx.notify(); } },
                )));
            let mut card = panel_card(theme).gap(px(10.))
                .child(h_stack(8.).justify_between().flex_wrap().child(head_left).child(toggles));
            if sr.session_id.is_some() || sr.active_tab_id.is_some() {
                let (run_id, step_id) = (run.id.clone(), spec.id.clone());
                card = card.child(self.open_transcript_btn("wf-summary-open-transcript", run_id, step_id, cx));
            }
            col = col.child(card.child(body));
        } else if matches!(sr.status, WorkflowStepStatus::Pending | WorkflowStepStatus::Ready) {
            let deps: Vec<String> = spec.deps.iter().map(|id| {
                run.steps_spec.iter().find(|s| &s.id == id).map(|s| s.title.clone()).unwrap_or_else(|| id.clone())
            }).collect();
            let desc = if deps.is_empty() { "Ready to start.".into() } else { format!("Waiting for upstream dependencies: {}.", deps.join(", ")) };
            col = col.child(
                panel_card(theme)
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(theme.fg.to_hsla()).child(format!("{} has not started yet", spec.title)))
                    .child(hint(theme, desc)),
            );
        } else if sr.status == WorkflowStepStatus::Skipped {
            col = col.child(panel_card(theme).child(body_copy(theme, "Step skipped · This branch was skipped at the approval gate.")));
        }

        let transcript = extract_step_transcript(sr);
        if !transcript.is_empty() || sr.session_id.is_some() || sr.active_tab_id.is_some() {
            let mut section = panel_card(theme).child(section_label(theme, "Step session"));
            if !transcript.is_empty() {
                let mut lines = v_stack(6.).id("wf-step-transcript").max_h(px(220.)).overflow_y_scroll();
                for line in &transcript {
                    lines = lines.child(
                        v_stack(1.)
                            .child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg_faint.to_hsla()).child(line.role.clone()))
                            .child(div().text_size(px(12.)).text_color(theme.fg.to_hsla()).line_height(relative(1.45)).child(line.text.clone())),
                    );
                }
                section = section.child(lines);
            } else {
                section = section.child(hint(theme, "No transcript captured in this snapshot yet."));
            }
            let (run_id, step_id) = (run.id.clone(), spec.id.clone());
            section = section.child(self.open_transcript_btn("wf-step-open-transcript", run_id, step_id, cx));
            col = col.child(section);
        }

        if !spec.role_prompt.trim().is_empty() {
            col = col.child(FormField::new(theme, "Role prompt").child(body_copy(theme, spec.role_prompt.clone())));
        }
        col.into_any_element()
    }
}
