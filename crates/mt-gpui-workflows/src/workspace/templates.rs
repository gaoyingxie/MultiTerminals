//! Template library sidebar, editor header, step strip and step inspector built on [`mt_gpui_ui`].

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, ElementId, FontWeight, SharedString};
use mt_gpui_theme::gpui_compat::{themed_input, themed_textarea, ComponentIconName as IconName};
use mt_gpui_ui::{h_stack, v_stack, EllipsisLine, EmptyState, FormField, Hairline, Tone};
use mt_plugin_workflows::types::WorkflowStepKind;

use crate::model::flatten_models_for_agent;
use crate::state::{bounce_mode_label, step_kind_label, workspace_mode_label, WorkflowsUiState};

use super::chrome::{
    btn, callout, hint, icon_px, panel_body, panel_card, section_label, select_chip, steps_label,
};
use super::WorkflowsWorkspace;

impl WorkflowsWorkspace {
    fn step_cycle_chip(
        &self,
        id: &'static str,
        label: &'static str,
        value: impl Into<SharedString>,
        sync_canvas: bool,
        cx: &mut Context<Self>,
        cycle: impl Fn(&mut WorkflowsUiState) -> bool + 'static,
    ) -> AnyElement {
        select_chip(self.theme, id, label, value)
            .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                this.apply_template_edits(cx);
                if cycle(&mut this.state) {
                    if sync_canvas { this.sync_canvas(cx); }
                    cx.notify();
                }
            }))
            .into_any_element()
    }

    pub(super) fn render_templates_body(&mut self, cx: &mut Context<Self>) -> AnyElement {
        div().flex().flex_row().flex_1().min_h_0().min_w_0()
            .child(self.render_template_sidebar_internal(cx))
            .child(self.render_template_editor(cx))
            .into_any_element()
    }

    fn render_template_sidebar_internal(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let selected_id = self.state.selected_template_id.clone();
        let mut list = v_stack(2.).id("wf-tpl-list").flex_1().min_h_0().overflow_y_scroll().p(px(8.));
        for tpl in self.state.snapshot.templates.clone() {
            let id = tpl.id.clone();
            let active = selected_id.as_deref() == Some(tpl.id.as_str()) && !self.state.template_is_new;
            let sub = format!("{}{}", steps_label(tpl.steps.len()), if tpl.builtin { " · built-in" } else { "" });
            list = list.child(
                v_stack(2.)
                    .id(SharedString::from(format!("wf-tpl-item-{id}")))
                    .px(px(10.)).py(px(8.)).rounded(px(4.)).cursor_pointer()
                    .when(active, |d| d.bg(theme.session_active.to_hsla()))
                    .when(!active, |d| d.hover(|s| s.bg(theme.row_hover.to_hsla())))
                    .child(EllipsisLine::new(tpl.name, 13., theme.fg.to_hsla()).weight(FontWeight::MEDIUM))
                    .child(div().text_size(px(11.5)).text_color(theme.fg_faint.to_hsla()).child(sub))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| this.select_template(&id, cx))),
            );
        }

        v_stack(0.)
            .id("wf-tpl-sidebar")
            .w(px(260.)).flex_none().h_full().overflow_hidden()
            .bg(theme.surface.to_hsla()).border_r_1().border_color(theme.rule.to_hsla())
            .child(
                h_stack(8.).flex_none().justify_between().px(px(12.)).py(px(10.)).border_b_1().border_color(theme.rule.to_hsla())
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg.to_hsla()).child("Templates"))
                    .child(btn(theme, "wf-tpl-new-side", "+ New").primary().on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                        this.state.new_template(mt_plugin_workflows::store::now_ms());
                        this.sync_canvas(cx);
                        cx.notify();
                    }))),
            )
            .child(list)
            .into_any_element()
    }

    fn render_template_editor(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(draft) = self.state.template_draft.clone() else {
            return div().flex_1().min_w_0().p(px(22.)).child(hint(theme, "Select a template to view or edit.")).into_any_element();
        };

        let mut head_actions = h_stack(8.).flex_wrap();
        if let Some(status) = self.state.template_status.clone() {
            head_actions = head_actions.child(hint(theme, status));
        }
        let can_run = !self.state.template_is_new && !draft.id.is_empty();
        head_actions = head_actions
            .child(
                btn(theme, "wf-tpl-run", "Run This Template…").primary().icon(icon_px(IconName::Play, 12.5)).disabled(!can_run)
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                        let id = this.state.selected_template_id.clone();
                        this.open_launch(id.as_deref(), w, cx);
                    })),
            )
            .child(
                self.action_btn("wf-tpl-duplicate", "Duplicate", cx, |s| s.duplicate_template_action())
                    .ghost().disabled(self.state.duplicate_template_action().is_none()),
            );
        if self.state.can_delete_template() {
            head_actions = head_actions.child(self.action_btn("wf-tpl-delete", "Delete", cx, |s| s.delete_template_action()).danger());
        }
        let save_btn = if self.state.template_dirty {
            btn(theme, "wf-tpl-save", "Save Template *").primary()
        } else {
            btn(theme, "wf-tpl-save", "Save Template")
        };
        head_actions = head_actions.child(save_btn.on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
            this.apply_template_edits(cx);
            match this.state.prepare_template_save() {
                Ok(action) => this.dispatch(action, cx),
                Err(_) => cx.notify(),
            }
        })));

        let mut editor = v_stack(14.)
            .id("wf-tpl-editor")
            .flex_1().min_w_0().min_h_0().overflow_y_scroll().px(px(22.)).pt(px(16.)).pb(px(32.))
            .child(h_stack(10.).justify_between().flex_wrap().child(EllipsisLine::new(draft.name, 14., theme.fg.to_hsla()).semibold()).child(head_actions));
        if let Some(err) = self.state.template_error.clone() {
            editor = editor.child(callout(theme, Tone::Danger, err));
        }
        editor
            .child(
                h_stack(10.).items_start().flex_wrap()
                    .child(div().flex_1().min_w(px(180.)).child(FormField::new(theme, "Template name").child(themed_input(&theme, &self.inputs.tpl_name))))
                    .child(div().flex_1().min_w(px(180.)).child(FormField::new(theme, "Description").child(themed_input(&theme, &self.inputs.tpl_description)))),
            )
            .child(
                v_stack(0.).flex_none().rounded(px(5.)).border_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla()).overflow_hidden()
                    .child(
                        h_stack(8.).justify_between().px(px(12.)).py(px(8.)).border_b_1().border_color(theme.rule.to_hsla())
                            .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg_dim.to_hsla()).child(format!("Pipeline Flowchart Preview · {} steps", draft.steps.len())))
                            .child(hint(theme, "Click any node to jump to its step configuration")),
                    )
                    .child(div().flex_none().h(px(320.)).w_full().relative().overflow_hidden().child(self.canvas.clone())),
            )
            .child(self.render_template_strip(cx))
            .child(self.render_template_inspector(cx))
            .into_any_element()
    }

    pub(super) fn render_template_strip(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let selected_id = self.state.selected_step_id.clone();
        let mut list = h_stack(6.).id("wf-template-steps").overflow_x_scroll().px(px(10.)).py(px(7.));
        for (idx, step) in self.state.template_steps().to_vec().iter().enumerate() {
            let id = step.id.clone();
            let selected = selected_id.as_deref() == Some(step.id.as_str());
            list = list.child(
                v_stack(1.)
                    .id(ElementId::Name(SharedString::from(format!("wf-tpl-step-{}", step.id))))
                    .flex_none().px(px(9.)).py(px(5.)).rounded(px(4.)).border_1().cursor_pointer()
                    .border_color(if selected { theme.accent_ring } else { theme.rule }.to_hsla())
                    .bg(if selected { theme.session_active } else { theme.surface }.to_hsla())
                    .when(!selected, |d| d.hover(|s| s.bg(theme.row_hover.to_hsla()).border_color(theme.rule_strong.to_hsla())))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                        if this.state.select_step(&id) { this.sync_canvas(cx); cx.notify(); }
                    }))
                    .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(if selected { theme.accent } else { theme.fg }.to_hsla()).child(format!("{}. {}", idx + 1, step.title)))
                    .child(div().text_size(px(10.)).text_color(theme.fg_faint.to_hsla()).child(format!("{} · {}", step.id, step_kind_label(step.kind)))),
            );
        }
        list = list.child(
            btn(theme, "wf-tpl-add-step", "Add Step").ghost().icon(icon_px(IconName::Plus, 12.5)).on_click(cx.listener(
                |this, _: &ClickEvent, _w, cx| {
                    this.apply_template_edits(cx);
                    if this.state.add_step().is_some() { this.sync_canvas(cx); cx.notify(); }
                },
            )),
        );
        div().flex_none().border_t_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla()).child(list).into_any_element()
    }

    pub(super) fn render_template_inspector(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(draft) = self.state.template_draft.clone() else {
            return panel_body().child(hint(theme, "Select a template to view or edit.")).into_any_element();
        };
        let Some(spec) = self.state.selected_spec().cloned() else {
            return panel_body().child(panel_card(theme).child(
                EmptyState::new(theme, "No step selected", "Add a step to start building this workflow.")
                    .icon(icon_px(IconName::LayoutDashboard, 18.)),
            )).into_any_element();
        };

        let idx = draft.steps.iter().position(|s| s.id == spec.id).unwrap_or(0);
        let step_count = draft.steps.len();
        let agent_key = if spec.agent.trim().is_empty() { "pi" } else { spec.agent.trim() };
        let discovered_models = flatten_models_for_agent(self.state.models.as_ref(), agent_key);

        let mut step_btns = h_stack(4.);
        if idx > 0 {
            step_btns = step_btns.child(btn(theme, "wf-step-up", "↑").ghost().on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                this.apply_template_edits(cx);
                if this.state.move_selected_step(-1) { this.sync_canvas(cx); cx.notify(); }
            })));
        }
        if idx + 1 < step_count {
            step_btns = step_btns.child(btn(theme, "wf-step-down", "↓").ghost().on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                this.apply_template_edits(cx);
                if this.state.move_selected_step(1) { this.sync_canvas(cx); cx.notify(); }
            })));
        }
        if step_count > 1 {
            step_btns = step_btns.child(btn(theme, "wf-step-remove", "Remove").danger().on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                this.apply_template_edits(cx);
                let cur_id = this.state.selected_step_id.as_deref().unwrap_or("");
                let index = this.state.template_steps().iter().position(|s| s.id == cur_id).unwrap_or(idx);
                if this.state.remove_step(index).is_some() { this.sync_canvas(cx); cx.notify(); }
            })));
        }

        let mut step_card = panel_card(theme).gap(px(10.))
            .child(
                h_stack(6.).justify_between().flex_wrap()
                    .child(v_stack(2.).min_w_0().child(section_label(theme, "Step")).child(EllipsisLine::new(format!("{} ({})", spec.title, spec.id), 13.5, theme.fg.to_hsla()).semibold()))
                    .child(step_btns),
            )
            .child(Hairline::new(theme))
            .child(FormField::new(theme, "Step ID (slug)").child(themed_input(&theme, &self.inputs.step_id)))
            .child(FormField::new(theme, "Title").child(themed_input(&theme, &self.inputs.step_title)))
            .child(self.step_cycle_chip("wf-cycle-kind", "Kind", step_kind_label(spec.kind), true, cx, |s| s.cycle_selected_step_kind()))
            .child(FormField::new(theme, "Depends on (comma-separated step IDs)").child(themed_input(&theme, &self.inputs.step_deps)));

        if spec.kind == WorkflowStepKind::Agent {
            let effort_val = spec.effort.clone().unwrap_or_else(|| "default".into());
            step_card = step_card
                .child(
                    h_stack(8.).flex_wrap()
                        .child(div().flex_1().min_w(px(130.)).child(self.step_cycle_chip("wf-cycle-agent", "Agent", spec.agent.clone(), false, cx, |s| s.cycle_selected_step_agent())))
                        .child(div().flex_1().min_w(px(130.)).child(self.step_cycle_chip("wf-cycle-effort", "Effort", effort_val, false, cx, |s| s.cycle_selected_step_effort())))
                        .child(div().flex_1().min_w(px(130.)).child(self.step_cycle_chip("wf-cycle-permission", "Permission", spec.permission.clone(), false, cx, |s| s.cycle_selected_step_permission()))),
                )
                .child(FormField::new(theme, "Provider").child(themed_input(&theme, &self.inputs.step_provider)))
                .child(FormField::new(theme, "Model (any provider/model)").child(themed_input(&theme, &self.inputs.step_model)));

            if !discovered_models.is_empty() {
                let mut opts = h_stack(4.).flex_wrap();
                for model in &discovered_models {
                    let (provider, id) = (model.provider.clone(), model.id.clone());
                    opts = opts.child(
                        btn(theme, SharedString::from(format!("wf-model-pick-{}", model.id)), model.label.clone()).ghost()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                                if this.state.set_selected_step_model(provider.as_deref(), Some(&id)) { this.sync_canvas(cx); cx.notify(); }
                            })),
                    );
                }
                step_card = step_card.child(
                    FormField::new(theme, "Discovered models")
                        .hint("Pick a discovered model or type any provider/model free-text above.")
                        .child(opts),
                );
            }

            step_card = step_card
                .child(self.step_cycle_chip("wf-cycle-workspace", "Workspace", workspace_mode_label(spec.workspace_mode), true, cx, |s| s.cycle_selected_step_workspace_mode()))
                .child(FormField::new(theme, "Input artifacts (comma-separated)").child(themed_input(&theme, &self.inputs.step_in_artifacts)))
                .child(FormField::new(theme, "Output artifacts (comma-separated)").child(themed_input(&theme, &self.inputs.step_out_artifacts)))
                .child(self.step_cycle_chip(
                    "wf-cycle-review-mode",
                    "Review bounce",
                    bounce_mode_label(spec.review_config.as_ref()).replace(" bounces)", ")"),
                    false,
                    cx,
                    |s| s.cycle_selected_step_review_mode(),
                ));
            if spec.review_config.is_some() {
                step_card = step_card
                    .child(FormField::new(theme, "Max auto-bounces (1-10)").child(themed_input(&theme, &self.inputs.step_max_bounces)))
                    .child(FormField::new(theme, "Allowed bounce targets (step IDs)").child(themed_input(&theme, &self.inputs.step_review_targets)));
            }
        }

        let prompt_label = if spec.kind == WorkflowStepKind::Agent { "Role prompt" } else { "Human checklist / guidance" };
        step_card = step_card
            .child(FormField::new(theme, prompt_label).child(themed_textarea(&theme, &self.inputs.step_prompt, 110.)))
            .child(
                btn(theme, "wf-step-apply", "Apply Step Changes").primary().icon(icon_px(IconName::Check, 12.5)).on_click(cx.listener(
                    |this, _: &ClickEvent, _w, cx| { this.apply_template_edits(cx); this.sync_canvas(cx); cx.notify(); },
                )),
            );

        let footer = format!(
            "{} step(s) · {} · {}",
            draft.steps.len(),
            if draft.builtin { "built-in (editable, not deletable)" } else { "custom" },
            if self.state.template_dirty { "unsaved changes" } else { "saved" }
        );
        panel_body().child(step_card).child(hint(theme, footer)).into_any_element()
    }
}
