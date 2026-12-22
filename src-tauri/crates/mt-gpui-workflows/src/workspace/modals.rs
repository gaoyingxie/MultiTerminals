//! Launch workflow modal (`ModalShell` + `FormField`) and expanded flowchart lightbox.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, FontWeight, SharedString};
use mt_gpui_theme::gpui_compat::{themed_input, themed_textarea};
use mt_gpui_ui::{h_stack, v_stack, FormField, ModalShell, Tone};
use mt_plugin_workflows::types::{WorkflowStepKind, WorkflowStepSpec};

use crate::model::{
    flatten_models_for_agent, format_model_spec, workflow_effort_options_for_agent,
    WORKFLOW_AGENT_IDS,
};

use super::chrome::{btn, callout, hint, panel_card, template_card};
use super::WorkflowsWorkspace;

impl WorkflowsWorkspace {
    pub(super) fn render_launch_modal(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let templates = self.state.snapshot.templates.clone();
        let project_label = self.state.projects.iter().find(|p| p.id == self.state.launch.project_id)
            .map(|p| format!("{} — {}", p.name, p.path)).unwrap_or_else(|| "(select project)".into());
        let has_projects = !self.state.projects.is_empty();

        let mut body = v_stack(12.).id("wf-launch-body").max_h(px(560.)).overflow_y_scroll().pr(px(4.));
        if !has_projects {
            body = body.child(callout(theme, Tone::Danger, "Add at least one project to the workspace before running a workflow."));
        }
        if let Some(err) = self.state.error.clone() {
            body = body.child(callout(theme, Tone::Danger, err));
        }

        let mut template_cards = v_stack(6.).id("wf-launch-template-cards").max_h(px(216.)).overflow_y_scroll().pr(px(2.));
        if templates.is_empty() {
            template_cards = template_cards.child(hint(theme, "No templates yet — create one in the Templates tab."));
        }
        for tpl in &templates {
            let tpl_id = tpl.id.clone();
            let selected = tpl.id == self.state.launch.template_id;
            template_cards = template_cards.child(
                template_card(theme, SharedString::from(format!("wf-launch-tpl-{}", tpl.id)), tpl.name.clone(), tpl.description.clone(), tpl.steps.len(), tpl.builtin, selected)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.capture_launch(cx);
                        if this.state.select_launch_template(&tpl_id) {
                            this.sync_launch_override_inputs(window, cx);
                            this.synced_launch_revision = Some(this.state.launch_revision);
                            this.sync_canvas(cx);
                        }
                        cx.notify();
                    })),
            );
        }

        body = body
            .child(FormField::new(theme, "Project").required(true).child(
                btn(theme, "wf-launch-project", project_label).disabled(!has_projects).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                    this.capture_launch(cx);
                    this.state.cycle_launch_project(1);
                    cx.notify();
                })),
            ))
            .child(FormField::new(theme, "Template").required(true).child(template_cards))
            .child(FormField::new(theme, "Run title (optional)").child(themed_input(&theme, &self.inputs.launch_title)))
            .child(FormField::new(theme, "Task brief (saved to brief.md)").required(true).child(themed_textarea(&theme, &self.inputs.launch_brief, 110.)));

        let preview_steps = self.state.launch_preview_steps();
        if !preview_steps.is_empty() {
            body = body.child(
                FormField::new(theme, "Pipeline flowchart preview").child(
                    panel_card(theme).gap(px(6.))
                        .child(hint(theme, "Scroll to zoom · Drag to pan · Double-click to toggle 100%"))
                        .child(div().h(px(160.)).w_full().rounded(px(4.)).bg(theme.canvas.to_hsla()).border_1().border_color(theme.rule.to_hsla()).overflow_hidden().child(self.launch_canvas.clone())),
                ),
            );
        }

        let agent_steps: Vec<WorkflowStepSpec> = preview_steps.into_iter().filter(|s| s.kind == WorkflowStepKind::Agent).collect();
        if !agent_steps.is_empty() {
            let mut overrides_col = v_stack(4.);
            for step in agent_steps {
                let step_id = step.id.clone();
                let current_agent = if step.agent.trim().is_empty() { "pi".to_string() } else { step.agent.clone() };
                let agent_pos = WORKFLOW_AGENT_IDS.iter().position(|a| *a == current_agent.as_str()).unwrap_or(0);
                let next_agent = WORKFLOW_AGENT_IDS[(agent_pos + 1) % WORKFLOW_AGENT_IDS.len()].to_string();

                let current_effort = step.effort.clone().unwrap_or_default();
                let effort_opts = workflow_effort_options_for_agent(&current_agent);
                let effort_pos = effort_opts.iter().position(|e| *e == current_effort.as_str()).unwrap_or(0);
                let next_effort = effort_opts[(effort_pos + 1) % effort_opts.len()].to_string();

                let has_override = self.state.launch_override(&step_id).is_some();
                let skipped = self.state.launch_override(&step_id).is_some_and(|o| o.skipped);
                let (sid_agent, sid_effort, sid_reset, sid_skip) = (step_id.clone(), step_id.clone(), step_id.clone(), step_id.clone());
                let model_input = match self.launch_model_inputs.get(&step.id).cloned() {
                    Some(input) => themed_input(&theme, &input).into_any_element(),
                    None => themed_input(&theme, &self.inputs.step_model).into_any_element(),
                };

                let mut row = v_stack(3.)
                    .id(SharedString::from(format!("wf-override-row-{}", step.id)))
                    .p(px(6.)).rounded(px(theme.metrics.radius)).bg(theme.canvas.to_hsla()).border_1()
                    .border_color(if has_override { theme.accent } else { theme.rule }.to_hsla())
                    .child(
                        h_stack(6.).flex_wrap()
                            .child(div().text_size(px(theme.type_scale.small)).text_color(theme.fg.to_hsla()).child(format!("{} ({})", step.title, step.id)))
                            .child(btn(theme, SharedString::from(format!("wf-override-agent-{}", step.id)), format!("agent: {current_agent}")).ghost().on_click(
                                cx.listener(move |this, _: &ClickEvent, _w, cx| {
                                    this.capture_launch(cx);
                                    this.state.set_launch_override_agent(&sid_agent, &next_agent);
                                    this.sync_canvas(cx);
                                    cx.notify();
                                }),
                            ))
                            .child(btn(
                                theme,
                                SharedString::from(format!("wf-override-effort-{}", step.id)),
                                format!("effort: {}", if current_effort.is_empty() { "default" } else { current_effort.as_str() }),
                            ).ghost().on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                                let effort = (!next_effort.is_empty()).then_some(next_effort.as_str());
                                this.state.set_launch_override_effort(&sid_effort, effort);
                                this.sync_canvas(cx);
                                cx.notify();
                            }))),
                    )
                    .child(
                        h_stack(4.)
                            .child(div().flex_1().min_w_0().child(model_input))
                            .child(btn(theme, SharedString::from(format!("wf-override-skip-{}", step.id)), if skipped { "Skipped [x]" } else { "Skip role" }).ghost().on_click(
                                cx.listener(move |this, _: &ClickEvent, _w, cx| {
                                    let next = !this.state.launch_override(&sid_skip).is_some_and(|o| o.skipped);
                                    this.state.set_launch_override_skipped(&sid_skip, next);
                                    this.sync_canvas(cx);
                                    cx.notify();
                                }),
                            ))
                            .when(has_override, |d| {
                                d.child(btn(theme, SharedString::from(format!("wf-override-reset-{}", step.id)), "Reset").ghost().on_click(
                                    cx.listener(move |this, _: &ClickEvent, _w, cx| {
                                        this.state.reset_launch_override(&sid_reset);
                                        this.sync_canvas(cx);
                                        cx.notify();
                                    }),
                                ))
                            }),
                    );

                let launch_models = flatten_models_for_agent(self.state.models.as_ref(), &current_agent);
                if !launch_models.is_empty() {
                    let mut opts = h_stack(2.).flex_wrap();
                    for model in launch_models {
                        let raw = format_model_spec(model.provider.as_deref(), Some(model.id.as_str()));
                        let sid = step_id.clone();
                        opts = opts.child(
                            btn(theme, SharedString::from(format!("wf-override-model-{}-{}", step_id, model.id)), model.label).ghost().xs()
                                .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                                    this.state.set_launch_override_model(&sid, &raw);
                                    this.sync_canvas(cx);
                                    cx.notify();
                                })),
                        );
                    }
                    row = row.child(opts);
                }
                overrides_col = overrides_col.child(row);
            }
            body = body.child(
                FormField::new(theme, "Role agent & model overrides (this run)")
                    .hint("Overrides apply to this run only. Reset restores the template role values.")
                    .child(overrides_col),
            );
        }

        ModalShell::new(theme, "wf-launch-modal", "Run Workflow")
            .width(560.0)
            .max_height(700.0)
            .on_close(cx.listener(|this, _: &ClickEvent, _w, cx| { this.state.close_launch(); cx.notify(); }))
            .body(body)
            .footer_action(btn(theme, "wf-launch-cancel", "Cancel").ghost().on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                this.state.close_launch();
                cx.notify();
            })))
            .footer_action(btn(theme, "wf-launch-submit", "Start Workflow").primary().disabled(!has_projects).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                this.capture_launch(cx);
                match this.state.launch_action() {
                    Ok(action) => { this.state.error = None; this.state.close_launch(); this.dispatch(action, cx); }
                    Err(err) => { this.state.error = Some(err); cx.notify(); }
                }
            })))
            .into_any_element()
    }

    pub(super) fn render_flow_lightbox(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let title = self.state.selected_run().map(|r| format!("{} — Pipeline Flowchart", r.template_name))
            .or_else(|| self.state.template_draft.as_ref().map(|t| format!("{} — Pipeline Preview", t.name)))
            .unwrap_or_else(|| "Workflow Pipeline Flowchart".into());

        div()
            .id("wf-flow-lightbox-scrim")
            .absolute().top(px(0.)).left(px(0.)).size_full().p(px(24.))
            .flex().items_center().justify_center().bg(theme.scrim.to_hsla())
            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| { this.flow_lightbox_open = false; cx.notify(); }))
            .child(
                v_stack(0.)
                    .id("wf-flow-lightbox")
                    .size_full().rounded(px(6.)).bg(theme.surface.to_hsla())
                    .border_1().border_color(theme.rule_strong.to_hsla()).overflow_hidden()
                    .on_click(cx.listener(|_: &mut WorkflowsWorkspace, _: &ClickEvent, _w, cx| cx.stop_propagation()))
                    .child(
                        h_stack(8.).flex_none().justify_between().px(px(16.)).py(px(12.)).border_b_1().border_color(theme.rule.to_hsla())
                            .child(
                                v_stack(1.)
                                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg.to_hsla()).child(title))
                                    .child(hint(theme, "Scroll to zoom · Drag to pan · Double-click to toggle 100% · Esc to close")),
                            )
                            .child(btn(theme, "wf-lightbox-close", "Close").ghost().on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                                this.flow_lightbox_open = false;
                                cx.notify();
                            }))),
                    )
                    .child(div().flex_1().min_h_0().relative().overflow_hidden().child(self.lightbox_canvas.clone())),
            )
            .into_any_element()
    }
}
