//! `WorkflowsWorkspace`: the embeddable GPUI Workflows panel built on [`mt_gpui_ui`].

mod chrome;
mod decisions;
mod inspector;
mod modals;
mod run_view;
mod sidebar;
mod templates;

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, App, ClickEvent, Context, ElementId, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Render,
    SharedString, Subscription, Window,
};
use mt_gpui_theme::gpui_compat::{
    new_input_state, new_textarea_state, ComponentIconName as IconName, InputEvent, InputState,
    TextAreaSpec, TextareaState,
};
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::Button;
use mt_plugin_workflows::types::WorkflowStepKind;

use crate::actions::{ActionOutcome, WorkflowsAction};
use crate::backend::WorkflowsBackend;
use crate::bridge::WorkflowsBridge;
use crate::events::{StepChatRequest, WorkflowsHostUpdate, WorkflowsViewEvent};
use crate::model::format_model_spec;
use crate::state::{empty_snapshot, InspectorTab, StepFormValues, WorkflowsUiState, WorkspaceTab};
use crate::view::{WorkflowCanvas, WorkflowCanvasEvent};

use self::chrome::{btn, compute_responsive_layout, icon_px, DEFAULT_INSPECTOR_WIDTH, MIN_INSPECTOR_WIDTH};

pub(super) struct Inputs {
    pub(super) tpl_name: Entity<InputState>,
    pub(super) tpl_description: Entity<InputState>,
    pub(super) step_id: Entity<InputState>,
    pub(super) step_title: Entity<InputState>,
    pub(super) step_prompt: Entity<TextareaState>,
    pub(super) step_provider: Entity<InputState>,
    pub(super) step_model: Entity<InputState>,
    pub(super) step_deps: Entity<InputState>,
    pub(super) step_in_artifacts: Entity<InputState>,
    pub(super) step_out_artifacts: Entity<InputState>,
    pub(super) step_review_targets: Entity<InputState>,
    pub(super) step_max_bounces: Entity<InputState>,
    pub(super) launch_title: Entity<InputState>,
    pub(super) launch_brief: Entity<TextareaState>,
    pub(super) gate_note: Entity<TextareaState>,
    pub(super) signoff_note: Entity<TextareaState>,
    pub(super) bounce_reason: Entity<TextareaState>,
    pub(super) artifact_editor: Entity<TextareaState>,
}

/// The embeddable Workflows panel entity.
pub struct WorkflowsWorkspace {
    pub(super) state: WorkflowsUiState,
    pub(super) theme: GraphiteTheme,
    backend: Arc<dyn WorkflowsBackend>,
    bridge: WorkflowsBridge,
    pub(super) canvas: Entity<WorkflowCanvas>,
    pub(super) lightbox_canvas: Entity<WorkflowCanvas>,
    pub(super) launch_canvas: Entity<WorkflowCanvas>,
    pub(super) launch_model_inputs: HashMap<String, Entity<InputState>>,
    pub(super) flow_lightbox_open: bool,
    inspector_width: f32,
    pub(super) inspector_visible: bool,
    pub(super) inspector_narrow_open: bool,
    resizer_drag: Option<(f32, f32)>,
    focus_handle: FocusHandle,
    pub(super) inputs: Inputs,
    synced_editor_revision: Option<u64>,
    pub(super) synced_launch_revision: Option<u64>,
    pending_artifact_sync: bool,
    open_step_chat_requests: Vec<StepChatRequest>,
    _subscriptions: Vec<Subscription>,
    host_sidebar_width: f32,
    pub(super) host_collapsed: bool,
}

impl EventEmitter<WorkflowsViewEvent> for WorkflowsWorkspace {}

impl WorkflowsWorkspace {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        backend: Arc<dyn WorkflowsBackend>,
        theme: GraphiteTheme,
    ) -> Self {
        let mk_canvas = |cx: &mut Context<Self>, cfg: fn(&mut WorkflowCanvas, &mut Context<WorkflowCanvas>)| {
            cx.new(|cx| { let mut c = WorkflowCanvas::new(theme, cx); cfg(&mut c, cx); c })
        };
        let canvas = mk_canvas(cx, |c, cx| c.set_allow_expand(true, cx));
        let lightbox_canvas = mk_canvas(cx, |c, cx| {
            c.set_show_toolbar(true, cx);
            c.set_compact(false, cx);
            c.set_auto_fit(false, cx);
            c.set_expanded_mode(true, cx);
        });
        let launch_canvas = mk_canvas(cx, |c, cx| {
            c.set_compact(true, cx);
            c.set_auto_fit(false, cx);
            c.set_allow_expand(true, cx);
        });

        let sub_main = cx.subscribe(&canvas, |this: &mut Self, _, ev: &WorkflowCanvasEvent, cx| match ev {
            WorkflowCanvasEvent::NodeSelected(id) => this.handle_canvas_node_selected(id, false, cx),
            WorkflowCanvasEvent::ExpandRequested => { this.flow_lightbox_open = true; this.sync_canvas(cx); cx.notify(); }
            WorkflowCanvasEvent::CloseRequested => { this.flow_lightbox_open = false; cx.notify(); }
        });
        let sub_lb = cx.subscribe(&lightbox_canvas, |this: &mut Self, _, ev: &WorkflowCanvasEvent, cx| match ev {
            WorkflowCanvasEvent::NodeSelected(id) => this.handle_canvas_node_selected(id, true, cx),
            WorkflowCanvasEvent::CloseRequested => { this.flow_lightbox_open = false; cx.notify(); }
            WorkflowCanvasEvent::ExpandRequested => {}
        });
        let sub_launch = cx.subscribe(&launch_canvas, |_this: &mut Self, _, _: &WorkflowCanvasEvent, _| {});

        let inp = |ph: &'static str, w: &mut Window, cx: &mut Context<'_, Self>| cx.new(|cx| new_input_state(w, cx, ph));
        let area = |ph: &'static str, w: &mut Window, cx: &mut Context<'_, Self>| {
            cx.new(|cx| new_textarea_state(w, cx, TextAreaSpec::new(ph).auto_grow(1, 8)))
        };
        let inputs = Inputs {
            tpl_name: inp("Template name", window, cx),
            tpl_description: inp("Description", window, cx),
            step_id: inp("step_id", window, cx),
            step_title: inp("Step title", window, cx),
            step_prompt: area("Role prompt or human checklist…", window, cx),
            step_provider: inp("Provider (e.g. anthropic)", window, cx),
            step_model: inp("default (or provider/model)", window, cx),
            step_deps: inp("Comma-separated step IDs", window, cx),
            step_in_artifacts: inp("planner/plan.md, ...", window, cx),
            step_out_artifacts: inp("summary.md, ...", window, cx),
            step_review_targets: inp("backend, frontend, ...", window, cx),
            step_max_bounces: inp("2", window, cx),
            launch_title: inp("Run title (optional)", window, cx),
            launch_brief: area("Describe the feature, bug, acceptance criteria, and constraints…", window, cx),
            gate_note: area("Optional approval note, or revision feedback…", window, cx),
            signoff_note: area("Optional sign-off note, or feedback when bouncing a step…", window, cx),
            bounce_reason: area("Revision instructions for this step…", window, cx),
            artifact_editor: area("Artifact contents…", window, cx),
        };
        let sub_art = cx.subscribe(&inputs.artifact_editor, |this: &mut Self, e, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.state.artifact_draft = e.read(cx).value().to_string();
                this.state.artifact_dirty = true;
                this.state.artifact_status = Some("Unsaved".into());
                cx.notify();
            }
        });

        let bridge = WorkflowsBridge::new();
        let pump = bridge.pump();
        cx.spawn(async move |this, cx| {
            while let Ok(outcome) = pump.recv_async().await {
                if this.update(cx, |v, cx| v.handle_outcome(outcome, cx)).is_err() { break; }
            }
        })
        .detach();

        let mut state = WorkflowsUiState::new(empty_snapshot(), backend.projects());
        state.loading = 2;
        if !bridge.spawn_action(Arc::clone(&backend), WorkflowsAction::Refresh) {
            state.loading = state.loading.saturating_sub(1);
            state.error = Some("Background action worker could not start".into());
        }
        if !bridge.spawn_action(Arc::clone(&backend), WorkflowsAction::LoadModels) {
            state.loading = state.loading.saturating_sub(1);
        }

        Self {
            state, theme, backend, bridge, canvas, lightbox_canvas, launch_canvas,
            launch_model_inputs: HashMap::new(), flow_lightbox_open: false,
            inspector_width: DEFAULT_INSPECTOR_WIDTH, inspector_visible: true,
            inspector_narrow_open: false, resizer_drag: None,
            focus_handle: cx.focus_handle(), inputs, synced_editor_revision: None,
            synced_launch_revision: None, pending_artifact_sync: false,
            open_step_chat_requests: Vec::new(),
            host_sidebar_width: 0.0, host_collapsed: false,
            _subscriptions: vec![sub_main, sub_lb, sub_launch, sub_art],
        }
    }

    pub fn state(&self) -> &WorkflowsUiState { &self.state }
    pub fn canvas(&self) -> &Entity<WorkflowCanvas> { &self.canvas }

    pub fn set_theme(&mut self, theme: GraphiteTheme, cx: &mut Context<Self>) {
        self.theme = theme;
        for c in [&self.canvas, &self.lightbox_canvas, &self.launch_canvas] {
            c.update(cx, |canvas, cx| canvas.set_theme(theme, cx));
        }
        cx.notify();
    }

    pub fn set_backend(&mut self, backend: Arc<dyn WorkflowsBackend>, cx: &mut Context<Self>) {
        self.backend = backend;
        self.refresh(cx);
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.state.projects = self.backend.projects();
        self.dispatch(WorkflowsAction::Refresh, cx);
        self.dispatch(WorkflowsAction::LoadModels, cx);
    }

    pub fn open_run(&mut self, run_id: &str, step_id: Option<&str>, cx: &mut Context<Self>) -> bool {
        if self.state.open_run(run_id, step_id) {
            self.sync_canvas(cx);
            if let Some(a) = self.state.list_artifacts_action() { self.dispatch(a, cx); }
            cx.notify();
            true
        } else {
            self.dispatch(WorkflowsAction::Refresh, cx);
            false
        }
    }

    pub fn open_launch_for_project(&mut self, project_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.prepare_launch(window, cx, |s| s.open_launch_for_project(project_id, 0), false);
    }

    pub fn apply_external_events(&mut self, events: Vec<WorkflowsHostUpdate>, cx: &mut Context<Self>) {
        let mut refresh = false;
        for event in events {
            match event {
                WorkflowsHostUpdate::Refresh => refresh = true,
                other => { self.state.apply_host_update(other); }
            }
        }
        if refresh { self.dispatch(WorkflowsAction::Refresh, cx); }
        self.sync_canvas(cx);
        cx.notify();
    }

    pub fn take_open_step_chat_requests(&mut self) -> Vec<StepChatRequest> { std::mem::take(&mut self.open_step_chat_requests) }
    pub fn pending_open_step_chat_count(&self) -> usize { self.open_step_chat_requests.len() }

    pub fn request_step_chat(&mut self, run_id: &str, step_id: &str, cx: &mut Context<Self>) -> Option<StepChatRequest> {
        let run = self.state.snapshot.runs.iter().find(|r| r.id == run_id)?.clone();
        let spec = run.steps_spec.iter().find(|s| s.id == step_id)?.clone();
        let sr = run.step_runs.iter().find(|s| s.step_id == step_id)?.clone();
        let req = self.state.request_step_chat_request(&run, &spec, &sr);
        cx.emit(req.to_view_event());
        self.open_step_chat_requests.push(req.clone());
        self.state.notice = Some("Step chat open requested".into());
        cx.notify();
        Some(req)
    }

    pub fn request_selected_step_chat(&mut self, cx: &mut Context<Self>) -> Option<StepChatRequest> {
        let (run_id, step_id) = (self.state.selected_run_id.clone()?, self.state.selected_step_id.clone()?);
        self.request_step_chat(&run_id, &step_id, cx)
    }

    pub fn close_any_overlay(&mut self) -> bool { self.state.close_any_overlay(&mut self.flow_lightbox_open) }

    pub fn set_host_sidebar_width(&mut self, host_sidebar_width: f32, cx: &mut Context<Self>) {
        self.host_sidebar_width = host_sidebar_width.max(0.0);
        cx.notify();
    }

    // --------------------------------------------------- internal helpers

    pub(super) fn action_btn(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        cx: &mut Context<Self>,
        build: impl Fn(&WorkflowsUiState) -> Option<WorkflowsAction> + 'static,
    ) -> Button {
        btn(self.theme, id, label).on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
            if let Some(a) = build(&this.state) { this.dispatch(a, cx); }
        }))
    }

    pub(super) fn open_transcript_btn(&self, id: &'static str, run_id: String, step_id: String, cx: &mut Context<Self>) -> Button {
        btn(self.theme, id, "Open / Resume Transcript").ghost().icon(icon_px(IconName::FileText, 12.5))
            .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| { this.request_step_chat(&run_id, &step_id, cx); }))
    }

    pub(super) fn path_btn(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        path: String,
        reveal: bool,
        icon: Option<IconName>,
        cx: &mut Context<Self>,
    ) -> Button {
        let b = btn(self.theme, id, label).ghost().on_click(cx.listener(move |_this, _: &ClickEvent, _w, cx| {
            let ev = if reveal { WorkflowsViewEvent::RevealPath(path.clone()) } else { WorkflowsViewEvent::OpenPath(path.clone()) };
            cx.emit(ev);
        }));
        match icon { Some(ic) => b.icon(icon_px(ic, 12.5)), None => b }
    }

    pub(super) fn switch_tab(&mut self, tab: WorkspaceTab, cx: &mut Context<Self>) {
        self.state.set_tab(tab);
        self.sync_canvas(cx);
        cx.notify();
    }

    pub(super) fn switch_inspector_tab(&mut self, tab: InspectorTab, cx: &mut Context<Self>) {
        let actions = self.state.select_inspector_tab(tab);
        self.dispatch_all(actions, cx);
        cx.notify();
    }

    fn handle_canvas_node_selected(&mut self, step_id: &str, close_lightbox: bool, cx: &mut Context<Self>) {
        self.inspector_narrow_open = true;
        if self.state.select_step(step_id) {
            if close_lightbox { self.flow_lightbox_open = false; }
            self.sync_canvas(cx);
            if self.state.inspector_tab == InspectorTab::Worktree {
                if let Some(a) = self.state.worktree_diff_action() { self.dispatch(a, cx); }
            }
            cx.notify();
        }
    }

    pub(super) fn open_path_callback(&self, cx: &Context<Self>) -> Rc<impl Fn(&str, &mut Window, &mut App) + 'static> {
        let weak = cx.entity().downgrade();
        Rc::new(move |href: &str, _w: &mut Window, app: &mut App| {
            if let Some(view) = weak.upgrade() {
                let href = href.to_string();
                view.update(app, |_this, cx| cx.emit(WorkflowsViewEvent::OpenPath(href)));
            }
        })
    }

    pub(super) fn dispatch(&mut self, action: WorkflowsAction, cx: &mut Context<Self>) {
        self.state.loading += 1;
        if !self.bridge.spawn_action(Arc::clone(&self.backend), action) {
            self.state.loading = self.state.loading.saturating_sub(1);
            self.state.error = Some("Background action worker is closed".into());
        }
        cx.notify();
    }

    pub(super) fn dispatch_all(&mut self, actions: Vec<WorkflowsAction>, cx: &mut Context<Self>) {
        for action in actions { self.dispatch(action, cx); }
    }

    pub(super) fn sync_canvas(&mut self, cx: &mut Context<Self>) {
        let model = self.state.canvas_model();
        for c in [&self.canvas, &self.lightbox_canvas] {
            c.update(cx, |canvas, cx| {
                match &model.step_runs {
                    Some(runs) => canvas.set_data(model.steps.clone(), Some(runs.clone()), cx),
                    None => canvas.set_steps(model.steps.clone(), cx),
                }
                canvas.set_selected_step(model.selected_step_id.clone(), cx);
            });
        }
        let preview = self.state.launch_preview_steps();
        self.launch_canvas.update(cx, |canvas, cx| {
            canvas.set_steps(preview, cx);
            canvas.set_selected_step(None, cx);
        });
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, _w: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key.eq_ignore_ascii_case("escape") && self.close_any_overlay() {
            cx.stop_propagation();
            cx.notify();
        }
    }

    pub(super) fn handle_resizer_mouse_down(&mut self, event: &MouseDownEvent, _w: &mut Window, cx: &mut Context<Self>) {
        if event.click_count == 2 {
            self.inspector_width = DEFAULT_INSPECTOR_WIDTH;
            self.resizer_drag = None;
        } else {
            self.resizer_drag = Some((event.position.x.as_f32(), self.inspector_width));
        }
        cx.notify();
    }

    fn handle_root_mouse_move(&mut self, event: &MouseMoveEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let Some((start_x, start_w)) = self.resizer_drag else { return };
        if event.pressed_button != Some(MouseButton::Left) { self.resizer_drag = None; }
        else { self.inspector_width = (start_w - (event.position.x.as_f32() - start_x)).clamp(MIN_INSPECTOR_WIDTH, 640.0); }
        cx.notify();
    }

    fn handle_root_mouse_up(&mut self, _e: &MouseUpEvent, _w: &mut Window, cx: &mut Context<Self>) {
        if self.resizer_drag.take().is_some() { cx.notify(); }
    }

    fn handle_outcome(&mut self, outcome: ActionOutcome, cx: &mut Context<Self>) {
        let art = matches!(
            outcome.action,
            WorkflowsAction::ListArtifacts { .. } | WorkflowsAction::ReadArtifact { .. }
                | WorkflowsAction::WriteArtifact { .. } | WorkflowsAction::DeleteArtifact { .. }
        );
        let followups = self.state.apply_outcome(outcome, 0);
        if art { self.pending_artifact_sync = true; }
        self.sync_canvas(cx);
        self.dispatch_all(followups, cx);
        cx.notify();
    }

    fn set_input(&self, entity: &Entity<InputState>, value: String, w: &mut Window, cx: &mut Context<Self>) {
        entity.update(cx, |s, cx| s.set_value(value, w, cx));
    }

    fn set_area(&self, entity: &Entity<TextareaState>, value: String, w: &mut Window, cx: &mut Context<Self>) {
        entity.update(cx, |s, cx| s.set_value(value, w, cx));
    }

    pub(super) fn clear_area(&self, entity: &Entity<TextareaState>, w: &mut Window, cx: &mut Context<Self>) {
        self.set_area(entity, String::new(), w, cx);
    }

    fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.synced_editor_revision != Some(self.state.editor_revision) {
            self.synced_editor_revision = Some(self.state.editor_revision);
            let (name, desc) = self.state.template_draft.as_ref().map(|t| (t.name.clone(), t.description.clone())).unwrap_or_default();
            self.set_input(&self.inputs.tpl_name, name, window, cx);
            self.set_input(&self.inputs.tpl_description, desc, window, cx);
            let form = self.state.selected_spec().map(StepFormValues::from_step);
            let get = |f: fn(&StepFormValues) -> &str| form.as_ref().map(|v| f(v).to_string()).unwrap_or_default();
            for (entity, val) in [
                (&self.inputs.step_id, get(|v| &v.id)),
                (&self.inputs.step_title, get(|v| &v.title)),
                (&self.inputs.step_provider, get(|v| &v.provider)),
                (&self.inputs.step_model, get(|v| &v.model)),
                (&self.inputs.step_deps, get(|v| &v.deps)),
                (&self.inputs.step_in_artifacts, get(|v| &v.input_artifacts)),
                (&self.inputs.step_out_artifacts, get(|v| &v.output_artifacts)),
                (&self.inputs.step_review_targets, get(|v| &v.review_targets)),
                (&self.inputs.step_max_bounces, get(|v| &v.max_bounces)),
            ] {
                self.set_input(entity, val, window, cx);
            }
            self.set_area(&self.inputs.step_prompt, form.map(|f| f.prompt).unwrap_or_default(), window, cx);
        }
        if self.pending_artifact_sync {
            self.pending_artifact_sync = false;
            self.set_area(&self.inputs.artifact_editor, self.state.artifact_draft.clone(), window, cx);
        }
        if self.synced_launch_revision != Some(self.state.launch_revision) {
            self.synced_launch_revision = Some(self.state.launch_revision);
            for step in self.state.launch_preview_steps().iter().filter(|s| s.kind == WorkflowStepKind::Agent) {
                if let Some(input) = self.launch_model_inputs.get(&step.id).cloned() {
                    self.set_input(&input, format_model_spec(step.provider.as_deref(), step.model.as_deref()), window, cx);
                }
            }
        }
    }

    pub(super) fn apply_template_edits(&mut self, cx: &mut Context<Self>) {
        let rd = |e: &Entity<InputState>, cx: &Context<Self>| e.read(cx).value().to_string();
        let (name, desc) = (rd(&self.inputs.tpl_name, cx), rd(&self.inputs.tpl_description, cx));
        self.state.update_template_meta(&name, &desc);
        if self.state.tab != WorkspaceTab::Templates || self.state.selected_spec().is_none() { return; }
        let form = StepFormValues {
            id: rd(&self.inputs.step_id, cx),
            title: rd(&self.inputs.step_title, cx),
            prompt: self.inputs.step_prompt.read(cx).value().to_string(),
            provider: rd(&self.inputs.step_provider, cx),
            model: rd(&self.inputs.step_model, cx),
            deps: rd(&self.inputs.step_deps, cx),
            input_artifacts: rd(&self.inputs.step_in_artifacts, cx),
            output_artifacts: rd(&self.inputs.step_out_artifacts, cx),
            review_targets: rd(&self.inputs.step_review_targets, cx),
            max_bounces: rd(&self.inputs.step_max_bounces, cx),
        };
        self.state.apply_selected_step_form(&form);
    }

    pub(super) fn capture_launch(&mut self, cx: &mut Context<Self>) {
        self.state.launch.title = self.inputs.launch_title.read(cx).value().to_string();
        self.state.launch.brief = self.inputs.launch_brief.read(cx).value().to_string();
        let updates: Vec<(String, String)> = self.state.launch_preview_steps().into_iter()
            .filter(|s| s.kind == WorkflowStepKind::Agent)
            .filter_map(|step| {
                let raw = self.launch_model_inputs.get(&step.id)?.read(cx).value().to_string();
                let eff = format_model_spec(step.provider.as_deref(), step.model.as_deref());
                (raw.trim() != eff.trim()).then_some((step.id, raw))
            })
            .collect();
        for (id, raw) in updates { self.state.set_launch_override_model(&id, &raw); }
    }

    pub(super) fn sync_launch_override_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let preview = self.state.launch_preview_steps();
        let ids: Vec<String> = preview.iter().filter(|s| s.kind == WorkflowStepKind::Agent).map(|s| s.id.clone()).collect();
        self.launch_model_inputs.retain(|id, _| ids.contains(id));
        for step in preview.iter().filter(|s| s.kind == WorkflowStepKind::Agent) {
            let val = format_model_spec(step.provider.as_deref(), step.model.as_deref());
            if let Some(input) = self.launch_model_inputs.get(&step.id).cloned() {
                self.set_input(&input, val, window, cx);
            } else {
                let input = cx.new(|cx| new_input_state(window, cx, "default (or provider/model)"));
                input.update(cx, |s, cx| s.set_value(val, window, cx));
                self.launch_model_inputs.insert(step.id.clone(), input);
            }
        }
    }

    fn prepare_launch(&mut self, window: &mut Window, cx: &mut Context<Self>, open: impl FnOnce(&mut WorkflowsUiState), focus: bool) {
        self.state.projects = self.backend.projects();
        self.set_input(&self.inputs.launch_title, String::new(), window, cx);
        self.clear_area(&self.inputs.launch_brief, window, cx);
        self.state.error = None;
        open(&mut self.state);
        if focus { window.focus(&self.focus_handle, cx); }
        self.sync_launch_override_inputs(window, cx);
        self.synced_launch_revision = Some(self.state.launch_revision);
        self.sync_canvas(cx);
        cx.notify();
    }

    pub(super) fn open_launch(&mut self, template_id: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        self.prepare_launch(window, cx, |s| s.open_launch(template_id, 0), true);
    }

    pub(super) fn select_run(&mut self, run_id: &str, cx: &mut Context<Self>) {
        if self.state.select_run(run_id) {
            self.sync_canvas(cx);
            if let Some(a) = self.state.list_artifacts_action() { self.dispatch(a, cx); }
            cx.notify();
        }
    }

    pub(super) fn select_template(&mut self, template_id: &str, cx: &mut Context<Self>) {
        if self.state.select_template(template_id) { self.sync_canvas(cx); cx.notify(); }
    }
}

impl Focusable for WorkflowsWorkspace {
    fn focus_handle(&self, _cx: &App) -> FocusHandle { self.focus_handle.clone() }
}

impl Render for WorkflowsWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_inputs(window, cx);
        let theme = self.theme;
        let host_w = self.host_sidebar_width;
        let win_w = (window.viewport_size().width.as_f32() - host_w).max(320.0) + host_w;
        let layout = compute_responsive_layout(win_w, self.inspector_visible, self.inspector_width, self.inspector_narrow_open);
        let main = self.render_main(layout, cx);
        let modal = self.state.launch_open.then(|| self.render_launch_modal(cx));
        let lightbox = self.flow_lightbox_open.then(|| self.render_flow_lightbox(cx));

        div()
            .relative().size_full().flex().flex_row().track_focus(&self.focus_handle)
            .bg(theme.canvas.to_hsla()).text_color(theme.fg.to_hsla())
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_move(cx.listener(Self::handle_root_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_root_mouse_up))
            .child(main)
            .when_some(modal, |el, m| el.child(m))
            .when_some(lightbox, |el, l| el.child(l))
    }
}
