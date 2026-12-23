//! `WorkflowCanvas`: a GPUI entity that renders the Workflows DAG flowchart
//! with pan / wheel-zoom / fit controls and emits [`WorkflowCanvasEvent`] on
//! node selection. Embeddable in `mt-gpui-app` later; no Tauri, daemon or
//! filesystem access.

use std::collections::HashMap;

use gpui::prelude::*;
use gpui::{
    div, px, Bounds, ClickEvent, Context, CursorStyle, EventEmitter, FocusHandle, Focusable,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render,
    ScrollDelta, ScrollEvent, Window,
};
use gpui_component::Sizable;
use mt_gpui_theme::GraphiteTheme;
use mt_plugin_workflows::types::{WorkflowRun, WorkflowStepRun, WorkflowStepSpec};

use crate::element::{PaintSnapshot, WorkflowCanvasElement};
use crate::flowchart::{compute_flowchart_layout, FlowchartLayout};
use crate::model::format_step_tooltip;
use crate::viewport::WorkflowViewport;

/// Events emitted by [`WorkflowCanvas`] for the host to react to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkflowCanvasEvent {
    /// The user clicked a node (and did not pan the canvas).
    NodeSelected(String),
    /// The user asked to expand the flowchart into a full-size lightbox.
    ExpandRequested,
    /// The user asked to close the lightbox (Escape / close control).
    CloseRequested,
}

pub struct WorkflowCanvas {
    focus_handle: FocusHandle,
    theme: GraphiteTheme,
    steps: Vec<WorkflowStepSpec>,
    step_runs: Option<HashMap<String, WorkflowStepRun>>,
    layout: FlowchartLayout,
    compact: bool,
    selected_step_id: Option<String>,
    hovered_step_id: Option<String>,
    viewport: WorkflowViewport,
    show_toolbar: bool,
    allow_expand: bool,
    expanded_mode: bool,
    hover_pos: Option<(f32, f32)>,
    bounds: Option<Bounds<Pixels>>,
}

impl EventEmitter<WorkflowCanvasEvent> for WorkflowCanvas {}

impl WorkflowCanvas {
    /// Create an empty canvas. Auto-fit is on by default so the first
    /// `set_data` / `set_run` frames the workflow.
    pub fn new(theme: GraphiteTheme, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            theme,
            steps: Vec::new(),
            step_runs: None,
            layout: compute_flowchart_layout(&[], false),
            compact: false,
            selected_step_id: None,
            hovered_step_id: None,
            viewport: WorkflowViewport::new(true),
            show_toolbar: true,
            allow_expand: false,
            expanded_mode: false,
            hover_pos: None,
            bounds: None,
        }
    }

    pub fn layout(&self) -> &FlowchartLayout {
        &self.layout
    }

    pub fn viewport(&self) -> &WorkflowViewport {
        &self.viewport
    }

    pub fn zoom(&self) -> f32 {
        self.viewport.zoom
    }

    pub fn selected_step_id(&self) -> Option<&str> {
        self.selected_step_id.as_deref()
    }

    pub fn hovered_step_id(&self) -> Option<&str> {
        self.hovered_step_id.as_deref()
    }

    pub fn set_theme(&mut self, theme: GraphiteTheme, cx: &mut Context<Self>) {
        self.theme = theme;
        cx.notify();
    }

    /// Replace the step list and optional run state, recomputing the flowchart
    /// layout. `step_runs` being `Some(...)` switches node chrome from
    /// template preview (step numbers / kind tags) to run monitoring.
    pub fn set_data(
        &mut self,
        steps: Vec<WorkflowStepSpec>,
        step_runs: Option<Vec<WorkflowStepRun>>,
        cx: &mut Context<Self>,
    ) {
        self.steps = steps;
        self.step_runs = step_runs.map(|runs| {
            runs.into_iter()
                .map(|run| (run.step_id.clone(), run))
                .collect()
        });
        self.hovered_step_id = None;
        if let Some(selected) = &self.selected_step_id {
            if !self.steps.iter().any(|step| &step.id == selected) {
                self.selected_step_id = None;
            }
        }
        self.recompute_layout();
        cx.notify();
    }

    /// Convenience wrapper for a full workflow run snapshot.
    pub fn set_run(&mut self, run: &WorkflowRun, cx: &mut Context<Self>) {
        self.set_data(
            run.steps_spec.clone(),
            Some(run.step_runs.clone()),
            cx,
        );
    }

    /// Replace steps without run state (template preview).
    pub fn set_steps(&mut self, steps: Vec<WorkflowStepSpec>, cx: &mut Context<Self>) {
        self.set_data(steps, None, cx);
    }

    /// Replace only the run state for the current steps.
    pub fn set_step_runs(&mut self, runs: Vec<WorkflowStepRun>, cx: &mut Context<Self>) {
        self.step_runs = Some(
            runs.into_iter()
                .map(|run| (run.step_id.clone(), run))
                .collect(),
        );
        cx.notify();
    }

    pub fn set_compact(&mut self, compact: bool, cx: &mut Context<Self>) {
        if self.compact != compact {
            self.compact = compact;
            self.recompute_layout();
            cx.notify();
        }
    }

    pub fn set_auto_fit(&mut self, auto_fit: bool, cx: &mut Context<Self>) {
        self.viewport.auto_fit = auto_fit;
        if auto_fit && !self.viewport.user_overrode_zoom {
            self.viewport.fit();
        }
        cx.notify();
    }

    pub fn set_show_toolbar(&mut self, show: bool, cx: &mut Context<Self>) {
        self.show_toolbar = show;
        cx.notify();
    }

    /// Show the toolbar expand control (lightbox entry point).
    pub fn set_allow_expand(&mut self, allow: bool, cx: &mut Context<Self>) {
        if self.allow_expand != allow {
            self.allow_expand = allow;
            cx.notify();
        }
    }

    /// Mark this canvas as the lightbox copy so Escape closes it.
    pub fn set_expanded_mode(&mut self, expanded: bool, cx: &mut Context<Self>) {
        if self.expanded_mode != expanded {
            self.expanded_mode = expanded;
            cx.notify();
        }
    }
    pub fn set_selected_step(&mut self, step_id: Option<String>, cx: &mut Context<Self>) {
        if self.selected_step_id != step_id {
            self.selected_step_id = step_id;
            cx.notify();
        }
    }

    fn recompute_layout(&mut self) {
        self.layout = compute_flowchart_layout(&self.steps, self.compact);
        self.viewport.set_layout(&self.layout);
    }

    pub(crate) fn prepare_frame(&mut self, bounds: Bounds<Pixels>) {
        self.bounds = Some(bounds);
        let width = bounds.size.width.as_f32();
        let height = bounds.size.height.as_f32();
        if (width - self.viewport.viewport_width).abs() > 0.01
            || (height - self.viewport.viewport_height).abs() > 0.01
        {
            self.viewport.set_viewport_size(width, height);
        }
    }

    pub(crate) fn paint_snapshot(&self) -> PaintSnapshot {
        PaintSnapshot {
            layout: self.layout.clone(),
            step_runs: self.step_runs.clone(),
            selected_step_id: self.selected_step_id.clone(),
            hovered_step_id: self.hovered_step_id.clone(),
            zoom: self.viewport.zoom,
            pan_x: self.viewport.pan_x,
            pan_y: self.viewport.pan_y,
            theme: self.theme,
            compact: self.compact,
        }
    }

    fn relative_position(&self, position: Point<Pixels>) -> Option<(f32, f32)> {
        let bounds = self.bounds?;
        Some((
            (position.x - bounds.left()).as_f32(),
            (position.y - bounds.top()).as_f32(),
        ))
    }

    fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        if event.button != MouseButton::Left {
            return;
        }
        let Some(position) = self.relative_position(event.position) else {
            return;
        };
        if event.click_count == 2
            && self
                .viewport
                .node_at(&self.layout, position.0, position.1)
                .is_none()
        {
            if self.viewport.toggle_fit_100(position) {
                cx.notify();
            }
            return;
        }
        self.viewport.begin_drag(position.0, position.1);
    }

    fn handle_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(position) = self.relative_position(event.position) else {
            return;
        };
        if self.viewport.drag.is_some() {
            if event.pressed_button != Some(MouseButton::Left) {
                self.viewport.end_drag();
                return;
            }
            if self.viewport.drag_to(position.0, position.1) {
                cx.notify();
            }
            return;
        }
        if self.hover_pos != Some(position) {
            self.hover_pos = Some(position);
            cx.notify();
        }
        let hovered = self
            .viewport
            .node_at(&self.layout, position.0, position.1)
            .map(|idx| self.layout.nodes[idx].step.id.clone());
        if hovered != self.hovered_step_id {
            self.hovered_step_id = hovered;
            cx.notify();
        }
    }

    fn handle_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left {
            return;
        }
        let was_drag = self.viewport.end_drag();
        if was_drag {
            return;
        }
        let Some(position) = self.relative_position(event.position) else {
            return;
        };
        let Some(idx) = self
            .viewport
            .node_at(&self.layout, position.0, position.1)
        else {
            return;
        };
        let step_id = self.layout.nodes[idx].step.id.clone();
        self.selected_step_id = Some(step_id.clone());
        cx.notify();
        cx.emit(WorkflowCanvasEvent::NodeSelected(step_id));
    }

    fn handle_mouse_up_out(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.viewport.end_drag() {
            cx.notify();
        }
    }

    fn handle_scroll(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (delta_y, is_lines) = match &event.delta {
            ScrollDelta::Lines(delta) => (delta.y, true),
            ScrollDelta::Pixels(delta) => (delta.y.as_f32(), false),
        };
        let Some(position) = self.relative_position(event.position) else {
            cx.stop_propagation();
            return;
        };
        if self.viewport.zoom_by_wheel(delta_y, is_lines, position) {
            cx.notify();
        }
        cx.stop_propagation();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.to_ascii_lowercase();
        if self.expanded_mode && key == "escape" {
            cx.stop_propagation();
            cx.emit(WorkflowCanvasEvent::CloseRequested);
            cx.notify();
            return;
        }
        let changed = match key.as_str() {
            "+" | "=" => self.viewport.zoom_in(),
            "-" | "_" => self.viewport.zoom_out(),
            "0" => self.viewport.reset_100(),
            "f" => {
                self.viewport.fit();
                true
            }
            _ => false,
        };
        if changed {
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn render_toolbar(
        &self,
        theme: GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pct = format!("{}%", (self.viewport.zoom * 100.0).round() as i32);
        let mut bar = div()
            .id("wf-toolbar")
            .absolute()
            .top(px(10.))
            .right(px(10.))
            .flex()
            .items_center()
            .gap(px(1.))
            .p(px(3.))
            .rounded(px(6.))
            .bg(theme.surface.to_hsla())
            .border_1()
            .border_color(theme.rule.to_hsla())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(tool_button("wf-zoom-out", "−", false, theme, cx, |this| {
                this.viewport.zoom_out();
            }))
            .child(tool_button(
                "wf-zoom-pct",
                pct,
                self.viewport.user_overrode_zoom,
                theme,
                cx,
                |this| {
                    this.viewport.reset_100();
                },
            ))
            .child(tool_button("wf-zoom-in", "+", false, theme, cx, |this| {
                this.viewport.zoom_in();
            }))
            .child(
                div()
                    .w(px(1.))
                    .h(px(14.))
                    .mx(px(2.))
                    .flex_none()
                    .bg(theme.rule.to_hsla()),
            )
            .child(tool_button("wf-zoom-fit", "Fit", false, theme, cx, |this| {
                this.viewport.fit();
            }))
            .child(tool_button("wf-zoom-100", "100%", false, theme, cx, |this| {
                this.viewport.reset_100();
            }));
        if self.allow_expand {
            bar = bar.child(
                div()
                    .id("wf-zoom-expand")
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(4.))
                    .h(px(26.))
                    .px(px(7.))
                    .rounded(px(4.))
                    .cursor(CursorStyle::PointingHand)
                    .text_size(px(11.5))
                    .text_color(theme.fg_dim.to_hsla())
                    .hover(|style| {
                        style
                            .bg(theme.row_hover.to_hsla())
                            .text_color(theme.fg.to_hsla())
                    })
                    .child(
                        gpui_component::Icon::new(gpui_component::IconName::Maximize)
                            .with_size(px(12.))
                            .text_color(theme.fg_dim.to_hsla()),
                    )
                    .child("Expand")
                    .on_click(cx.listener(|_this, _: &ClickEvent, _window, cx| {
                        cx.emit(WorkflowCanvasEvent::ExpandRequested);
                        cx.notify();
                    })),
            );
        }
        bar
    }
}

fn tool_button(
    id: &'static str,
    label: impl Into<String>,
    active: bool,
    theme: GraphiteTheme,
    cx: &mut Context<WorkflowCanvas>,
    on_click: impl Fn(&mut WorkflowCanvas) + 'static,
) -> impl IntoElement {
    let fg = if active {
        theme.accent
    } else {
        theme.fg_dim
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .h(px(26.))
        .min_w(px(26.))
        .px(px(7.))
        .rounded(px(4.))
        .border_1()
        .border_color(if active {
            theme.accent_ring.to_hsla()
        } else {
            gpui::transparent_black()
        })
        .when(active, |d| d.bg(theme.accent_wash.to_hsla()))
        .cursor(CursorStyle::PointingHand)
        .text_size(px(11.5))
        .text_color(fg.to_hsla())
        .hover(move |style| {
            style
                .bg(theme.row_hover.to_hsla())
                .text_color(theme.fg.to_hsla())
        })
        .child(label.into())
        .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
            on_click(this);
            cx.notify();
        }))
}

impl Focusable for WorkflowCanvas {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for WorkflowCanvas {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let entity = cx.entity();
        let root = div()
            .size_full()
            .relative()
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .bg(theme.canvas.to_hsla())
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::handle_mouse_up_out))
            .on_scroll(cx.listener(Self::handle_scroll));

        if self.layout.nodes.is_empty() {
            return root.child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(theme.type_scale.body))
                    .text_color(theme.fg_faint.to_hsla())
                    .child("Add steps to visualize the workflow pipeline."),
            );
        }

        let mut root = root.child(WorkflowCanvasElement::new(entity));
        if self.show_toolbar {
            root = root.child(self.render_toolbar(theme, cx));
        }
        root = root.child(
            div()
                .absolute()
                .left(px(10.))
                .bottom(px(8.))
                .text_size(px(theme.type_scale.micro))
                .text_color(theme.fg_faint.to_hsla())
                .child("Scroll to zoom · Drag to pan · Double-click to toggle 100%"),
        );
        if let Some(step_id) = self.hovered_step_id.clone() {
            if let Some(step) = self.steps.iter().find(|s| s.id == step_id) {
                let sr = self
                    .step_runs
                    .as_ref()
                    .and_then(|runs| runs.get(&step_id));
                let lines: Vec<String> = format_step_tooltip(step, sr)
                    .lines()
                    .map(str::to_string)
                    .collect();
                let (mx, my) = self.hover_pos.unwrap_or((14.0, 14.0));
                let max_w = self
                    .bounds
                    .map(|b| b.size.width.as_f32())
                    .unwrap_or(800.0);
                let max_h = self
                    .bounds
                    .map(|b| b.size.height.as_f32())
                    .unwrap_or(600.0);
                let left = mx.min((max_w - 320.0).max(4.0));
                let top = my.min((max_h - 160.0).max(4.0));
                let mut tip = div()
                    .id("wf-node-tooltip")
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .max_w(px(310.))
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .p(px(7.))
                    .rounded(px(theme.metrics.radius))
                    .bg(theme.surface.to_hsla())
                    .border_1()
                    .border_color(theme.rule_strong.to_hsla());
                for line in lines {
                    tip = tip.child(
                        div()
                            .text_size(px(theme.type_scale.micro))
                            .text_color(theme.fg.to_hsla())
                            .child(line),
                    );
                }
                root = root.child(tip);
            }
        }
        root
    }
}
