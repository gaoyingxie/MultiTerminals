//! Workflows workspace top bar and embedded host sidebar section.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, ElementId, SharedString};
use mt_gpui_theme::gpui_compat::{colored_icon, ComponentIconName as IconName};
use mt_gpui_ui::{
    h_stack, v_stack, EllipsisLine, Hairline, PillBadge, StatusDot, Tone,
};
use mt_plugin_workflows::types::WorkflowRunStatus;

use crate::events::WorkflowsViewEvent;
use crate::model::{
    extract_step_transcript, format_duration_ms, run_status_label,
};
use crate::state::{
    can_cancel_run, can_delete_run, format_relative_time, run_aggregate_line, WorkspaceTab,
};

use super::chrome::{
    btn, ghost_tab, icon_btn, icon_px, run_status_tone, section_label, tone_color,
    WorkflowsResponsiveLayout,
};
use super::WorkflowsWorkspace;

fn run_pill_label(status: WorkflowRunStatus, short_gate: bool) -> &'static str {
    match status {
        WorkflowRunStatus::Running => "Running",
        WorkflowRunStatus::WaitingGate => if short_gate { "Gate" } else { "Gate waiting" },
        WorkflowRunStatus::WaitingSignoff => "Sign-off",
        WorkflowRunStatus::Completed => "Done",
        WorkflowRunStatus::Failed => "Failed",
        WorkflowRunStatus::Cancelled => "Cancelled",
        WorkflowRunStatus::Interrupted => "Interrupted",
    }
}

impl WorkflowsWorkspace {

    pub(super) fn render_topbar(&mut self, layout: WorkflowsResponsiveLayout, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let mut left = h_stack(9.).flex_1().min_w_0()
            .child(ghost_tab(theme, "wf-mode-runs", "Runs", self.state.tab == WorkspaceTab::Runs)
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.switch_tab(WorkspaceTab::Runs, cx))))
            .child(ghost_tab(theme, "wf-mode-templates", "Templates", self.state.tab == WorkspaceTab::Templates)
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.switch_tab(WorkspaceTab::Templates, cx))));
        let mut right = h_stack(6.).flex_none();

        if self.state.tab == WorkspaceTab::Runs {
            if let Some(run) = self.state.selected_run().cloned() {
                let dur = if run.created_at > 0 {
                    let end = run.finished_at.unwrap_or_else(mt_plugin_workflows::store::now_ms);
                    format!(" · {}", format_duration_ms(end.saturating_sub(run.created_at)))
                } else {
                    String::new()
                };
                left = left
                    .child(div().h(px(16.)).child(Hairline::new(theme).vertical()))
                    .child(div().flex_none().child(EllipsisLine::new(run.title.clone(), 13., theme.fg.to_hsla()).semibold()))
                    .child(PillBadge::new(theme, run_status_label(run.status), run_status_tone(run.status)))
                    .child(div().flex_1().min_w_0().child(EllipsisLine::new(
                        format!("{} · {}{}", run.project_name, run_aggregate_line(&run), dur),
                        11.5,
                        theme.fg_dim.to_hsla(),
                    )));

                if self.state.selected_step_run().is_some_and(|sr| {
                    sr.session_id.is_some() || sr.active_tab_id.is_some() || !extract_step_transcript(sr).is_empty()
                }) {
                    right = right.child(
                        btn(theme, "wf-topbar-transcript", "Transcript").ghost().icon(icon_px(IconName::FileText, 12.5))
                            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| { this.request_selected_step_chat(cx); })),
                    );
                }
                if can_cancel_run(&run) {
                    right = right.child(self.action_btn("wf-cancel-run", "Cancel Run", cx, |s| s.cancel_run_action()).danger());
                } else if can_delete_run(&run) {
                    right = right.child(self.action_btn("wf-delete-run", "Delete Run", cx, |s| s.delete_run_action()).ghost().icon(icon_px(IconName::Delete, 12.5)));
                }
            } else {
                left = left.child(div().text_size(px(12.5)).text_color(theme.fg_dim.to_hsla()).child("No run selected"));
            }
        }

        right = right.child(btn(theme, "wf-topbar-new-run", "+ New Run").primary().on_click(
            cx.listener(|this, _: &ClickEvent, w, cx| this.open_launch(None, w, cx)),
        ));
        if self.state.tab == WorkspaceTab::Runs {
            let is_overlay = layout.inspector_overlay;
            right = right.child(icon_btn(theme, "wf-toggle-inspector", IconName::PanelRight).tooltip("Toggle inspector").on_click(
                cx.listener(move |this, _: &ClickEvent, _w, cx| {
                    if is_overlay { this.inspector_narrow_open = !this.inspector_narrow_open; }
                    else { this.inspector_visible = !this.inspector_visible; }
                    cx.notify();
                }),
            ));
        }

        h_stack(10.)
            .flex_none().h(px(46.)).justify_between().px(px(14.))
            .border_b_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla())
            .child(left).child(right)
            .into_any_element()
    }

    pub fn render_sidebar_section(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.render_sidebar_section_active(true, cx)
    }

    pub fn render_sidebar_section_active(&mut self, active_surface: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let (attention, active) = (self.state.attention_run_count(), self.state.active_run_count());
        let chevron = if self.host_collapsed { IconName::ChevronRight } else { IconName::ChevronDown };

        let header = h_stack(4.).justify_between().h(px(32.)).pl(px(10.)).pr(px(8.))
            .child(
                h_stack(5.).id("wf-host-toggle").flex_1().min_w_0().cursor_pointer()
                    .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| { this.host_collapsed = !this.host_collapsed; cx.notify(); }))
                    .child(colored_icon(chevron, 11., theme.fg_faint.to_hsla()))
                    .child(section_label(theme, "WORKFLOWS"))
                    .when(attention > 0, |el| el.child(PillBadge::new(theme, format!("{attention} needs you"), Tone::Warn)))
                    .when(attention == 0 && active > 0, |el| el.child(PillBadge::new(theme, active.to_string(), Tone::Accent))),
            )
            .child(icon_btn(theme, "wf-host-templates", IconName::LayoutDashboard).tooltip("Workflow templates").on_click(
                cx.listener(|this, _: &ClickEvent, _w, cx| {
                    this.switch_tab(WorkspaceTab::Templates, cx);
                    cx.emit(WorkflowsViewEvent::ShowWorkspace);
                }),
            ))
            .child(icon_btn(theme, "wf-host-new-run", IconName::Plus).tooltip("Run a workflow").on_click(
                cx.listener(|this, _: &ClickEvent, w, cx| {
                    cx.emit(WorkflowsViewEvent::ShowWorkspace);
                    this.open_launch(None, w, cx);
                }),
            ));

        let section = v_stack(0.).id("wf-host-section").flex_none().border_b_1().border_color(theme.rule.to_hsla()).child(header);
        if self.host_collapsed || self.state.snapshot.runs.is_empty() {
            return section.into_any_element();
        }

        let now = mt_plugin_workflows::store::now_ms();
        let mut list = v_stack(1.).px(px(6.)).pb(px(6.));
        for run in self.state.sorted_runs().into_iter().take(6) {
            let selected = active_surface && self.state.tab == WorkspaceTab::Runs && self.state.selected_run_id.as_deref() == Some(run.id.as_str());
            let tone = run_status_tone(run.status);
            let run_id = run.id.clone();
            let meta = format!("{} · {}", run.template_name, format_relative_time(run.updated_at, now));
            list = list.child(
                h_stack(7.)
                    .id(ElementId::Name(SharedString::from(format!("wf-host-run-{}", run.id))))
                    .px(px(7.)).py(px(5.)).rounded(px(5.)).cursor_pointer()
                    .when(selected, |d| d.bg(theme.session_active.to_hsla()))
                    .when(!selected, |d| d.hover(|s| s.bg(theme.row_hover.to_hsla())))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                        this.state.set_tab(WorkspaceTab::Runs);
                        this.select_run(&run_id, cx);
                        cx.emit(WorkflowsViewEvent::ShowWorkspace);
                    }))
                    .child(StatusDot::new(tone_color(&theme, tone).to_hsla()).size(7.))
                    .child(
                        v_stack(1.).flex_1().min_w_0()
                            .child(EllipsisLine::new(run.title, 12., theme.fg.to_hsla()))
                            .child(EllipsisLine::new(meta, 10., theme.fg_faint.to_hsla())),
                    )
                    .child(PillBadge::new(theme, run_pill_label(run.status, true), tone)),
            );
        }
        section.child(list).into_any_element()
    }
}
