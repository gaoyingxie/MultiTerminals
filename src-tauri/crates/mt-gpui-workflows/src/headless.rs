//! Headless fixture helpers for tests, the smoke example and early shells.
//!
//! The fixture writes through the real `WorkflowEngine` / `WorkflowStore` on
//! disk, using [`NoopStepHost`] so no real agent session is launched.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use mt_host::host_spi::{HostProjectSummary, StepSessionHost, StepSessionObserver};
use mt_plugin_workflows::types::{
    WorkflowRunStatus, WorkflowStepKind, WorkflowStepSpec, WorkflowTemplate, WorkflowWorkspaceMode,
};
use serde_json::Map;

use crate::actions::{execute_action, WorkflowsAction};
use crate::backend::{EngineBackend, NoopStepHost, WorkflowsBackend};
use crate::state::{CanvasModel, LaunchForm, StepFormValues, WorkspaceTab, WorkflowsUiState};

static FIXTURE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Create a unique temp directory for a fixture.
pub fn temp_fixture_dir(label: &str) -> Result<PathBuf, String> {
    let seq = FIXTURE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "mt-gpui-workflows-{label}-{}-{seq}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create fixture dir: {e}"))?;
    Ok(dir)
}

/// A real engine backend over a temp directory plus a no-op agent host.
pub struct FixtureWorkspace {
    pub data_dir: PathBuf,
    pub project_dir: PathBuf,
    pub host: Arc<NoopStepHost>,
    pub engine_backend: Arc<EngineBackend>,
    pub backend: Arc<dyn WorkflowsBackend>,
    pub run_id: String,
}

impl FixtureWorkspace {
    pub fn cleanup(&self) {
        let _ = std::fs::remove_dir_all(&self.data_dir);
        let _ = std::fs::remove_dir_all(&self.project_dir);
    }
}

fn fixture_step(
    id: &str,
    title: &str,
    kind: WorkflowStepKind,
    deps: &[&str],
    prompt: &str,
) -> WorkflowStepSpec {
    WorkflowStepSpec {
        id: id.to_string(),
        title: title.to_string(),
        kind,
        deps: deps.iter().map(|s| (*s).to_string()).collect(),
        role_prompt: prompt.to_string(),
        agent: "pi".to_string(),
        provider: None,
        model: None,
        effort: if kind == WorkflowStepKind::Agent {
            Some("high".to_string())
        } else {
            None
        },
        permission: "default".to_string(),
        workspace_mode: if kind == WorkflowStepKind::Agent {
            WorkflowWorkspaceMode::ReadonlyArtifacts
        } else {
            WorkflowWorkspaceMode::Shared
        },
        input_artifacts: Vec::new(),
        output_artifacts: if id == "plan" {
            vec!["plan.md".to_string()]
        } else {
            Vec::new()
        },
        review_config: None,
        extra: Map::new(),
    }
}

/// Build a real fixture: seed template, start a run, complete `plan` so the
/// run pauses at the human `gate`, and write a `plan.md` artifact.
pub fn build_fixture(label: &str) -> Result<FixtureWorkspace, String> {
    let data_dir = temp_fixture_dir(&format!("{label}-data"))?;
    let project_dir = std::env::temp_dir().join(format!(
        "mt-gpui-workflows-{label}-project-{}",
        FIXTURE_SEQ.load(Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&project_dir);
    std::fs::create_dir_all(&project_dir).map_err(|e| format!("create project dir: {e}"))?;
    let project_path = project_dir.to_string_lossy().replace('\\', "/");

    let host = Arc::new(NoopStepHost::new(vec![HostProjectSummary {
        id: "proj_smoke".to_string(),
        name: "Smoke Repo".to_string(),
        path: project_path.clone(),
    }]));
    let engine_backend = Arc::new(EngineBackend::new(
        &data_dir,
        host.clone() as Arc<dyn StepSessionHost>,
        false,
    ));
    let backend: Arc<dyn WorkflowsBackend> = engine_backend.clone();

    let template = WorkflowTemplate {
        id: "tpl_smoke_pipeline".to_string(),
        name: "Smoke Pipeline".to_string(),
        description: "Headless fixture: plan -> gate -> sign-off.".to_string(),
        builtin: false,
        steps: vec![
            fixture_step(
                "plan",
                "Planning Agent",
                WorkflowStepKind::Agent,
                &[],
                "Write plan.md",
            ),
            fixture_step(
                "gate",
                "Confirm Plan",
                WorkflowStepKind::Gate,
                &["plan"],
                "Approve the plan",
            ),
            fixture_step(
                "signoff",
                "Human Sign-off",
                WorkflowStepKind::Signoff,
                &["gate"],
                "Sign off the run",
            ),
        ],
        created_at: 1,
        updated_at: 1,
        extra: Map::new(),
    };
    backend.create_template(template)?;

    let run = backend.start_run(
        "tpl_smoke_pipeline",
        "proj_smoke",
        Some("Smoke Run".to_string()),
        "Verify the workflow pipeline".to_string(),
        Vec::new(),
    )?;

    // Finish the no-op planning step so the run reaches the human gate.
    let plan_tab = run
        .step_runs
        .iter()
        .find(|s| s.step_id == "plan")
        .and_then(|s| s.active_tab_id.clone());
    if let Some(tab_id) = plan_tab {
        let engine = engine_backend.engine();
        let observer: &dyn StepSessionObserver = engine.as_ref();
        observer.on_step_turn_end(&tab_id, "Plan complete.", false, false);
    }

    engine_backend
        .write_artifact(&run.id, "plan", "plan.md", "# Smoke plan\n")?;

    Ok(FixtureWorkspace {
        data_dir,
        project_dir,
        host,
        engine_backend,
        backend,
        run_id: run.id,
    })
}

/// Output of the headless smoke run (printed by the example and asserted in tests).
#[derive(Debug, Clone, PartialEq)]
pub struct SmokeReport {
    pub builtin_templates: usize,
    pub total_templates: usize,
    pub template_preview_steps: usize,
    pub template_preview_has_runs: bool,
    pub run_id: String,
    pub run_status: WorkflowRunStatus,
    pub canvas_steps: usize,
    pub canvas_step_runs: usize,
    pub selected_step_id: Option<String>,
    pub selected_kind: Option<String>,
    pub layout_nodes: usize,
    pub layout_edges: usize,
    pub flow_width: f64,
    pub flow_height: f64,
    pub gate_ready: bool,
    pub artifacts: usize,
    pub artifact_preview: String,
}

/// Drive the state/action/canvas mapping pipeline against a fixture without GPU.
pub fn run_smoke_on(fx: &FixtureWorkspace) -> Result<SmokeReport, String> {
    let snapshot = fx.backend.snapshot()?;
    let builtin_templates = snapshot.templates.iter().filter(|t| t.builtin).count();
    let total_templates = snapshot.templates.len();
    let projects = fx.backend.projects();
    let mut state = WorkflowsUiState::new(snapshot, projects);

    // 1) Templates -> preview canvas.
    state.set_tab(WorkspaceTab::Templates);
    if !state.select_template("tpl_smoke_pipeline") {
        return Err("fixture template missing from snapshot".to_string());
    }
    let preview_model: CanvasModel = state.canvas_model();
    let template_preview_steps = preview_model.steps.len();
    let template_preview_has_runs = preview_model.step_runs.is_some();
    if !state.select_step("gate") {
        return Err("canvas selection of 'gate' failed in template preview".to_string());
    }
    let selected = state.selected_spec().cloned().ok_or("no selected spec")?;
    let form = StepFormValues::from_step(&selected);
    if form.id != "gate" || form.deps != "plan" {
        return Err("step form mapping mismatch for gate".to_string());
    }

    // 2) Launch the run through the same LaunchForm path as the modal.
    let mut form = LaunchForm::new("tpl_smoke_pipeline", &state.projects);
    form.title = "Smoke Run 2".to_string();
    form.brief = "Headless smoke brief".to_string();
    let action = form.into_action()?;
    let outcome = execute_action(fx.backend.as_ref(), &action);
    let followups = state.apply_outcome(outcome, 0);
    for followup in followups {
        let outcome = execute_action(fx.backend.as_ref(), &followup);
        let more = state.apply_outcome(outcome, 0);
        for extra in more {
            let outcome = execute_action(fx.backend.as_ref(), &extra);
            state.apply_outcome(outcome, 0);
        }
    }
    if state.selected_run_id.is_none() {
        state.select_run(&fx.run_id);
    }

    // 3) Refresh from the snapshot (gate-waiting fixture run), map to canvas.
    let outcome = execute_action(fx.backend.as_ref(), &WorkflowsAction::Refresh);
    let _ = state.apply_outcome(outcome, 0);
    let run = state
        .snapshot
        .runs
        .iter()
        .find(|r| r.id == fx.run_id)
        .cloned()
        .ok_or("fixture run missing after refresh")?;
    if state.selected_run_id.as_deref() != Some(fx.run_id.as_str()) {
        state.select_run(&fx.run_id);
    }

    // 4) Canvas selection updates the step inspector.
    if !state.select_step("gate") {
        return Err("canvas selection of 'gate' failed in run view".to_string());
    }
    let model = state.canvas_model();
    let selected_spec = state.selected_spec().cloned().ok_or("no run step selected")?;
    let layout = crate::flowchart::compute_flowchart_layout(&model.steps, model.compact);

    // 5) Artifacts list -> auto-read.
    let outcome = execute_action(
        fx.backend.as_ref(),
        &WorkflowsAction::ListArtifacts {
            run_id: fx.run_id.clone(),
        },
    );
    let followups = state.apply_outcome(outcome, 0);
    for followup in followups {
        let outcome = execute_action(fx.backend.as_ref(), &followup);
        state.apply_outcome(outcome, 0);
    }

    let gate_ready = state.gate_approve_action().is_some();
    Ok(SmokeReport {
        builtin_templates,
        total_templates,
        template_preview_steps,
        template_preview_has_runs,
        run_id: run.id,
        run_status: run.status,
        canvas_steps: model.steps.len(),
        canvas_step_runs: model.step_runs.as_ref().map(|r| r.len()).unwrap_or(0),
        selected_step_id: state.selected_step_id.clone(),
        selected_kind: Some(crate::state::step_kind_label(selected_spec.kind).to_string()),
        layout_nodes: layout.nodes.len(),
        layout_edges: layout.edges.len(),
        flow_width: layout.width,
        flow_height: layout.height,
        gate_ready,
        artifacts: state.artifacts.len(),
        artifact_preview: state.artifact_draft.clone(),
    })
}

/// Build a fixture, run the smoke pipeline, clean up, and return the report.
pub fn run_headless_smoke() -> Result<SmokeReport, String> {
    let fx = build_fixture("smoke")?;
    let result = run_smoke_on(&fx);
    fx.cleanup();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::empty_snapshot;

    #[test]
    fn headless_fixture_runs_templates_to_canvas_selection() {
        let fx = build_fixture("smoke-test").expect("build fixture");
        let report = run_smoke_on(&fx).expect("run smoke");
        assert!(report.builtin_templates >= 3);
        assert!(report.total_templates >= 4);
        assert_eq!(report.template_preview_steps, 3);
        assert!(!report.template_preview_has_runs);
        assert_eq!(report.run_status, WorkflowRunStatus::WaitingGate);
        assert_eq!(report.canvas_steps, 3);
        assert_eq!(report.canvas_step_runs, 3);
        assert_eq!(report.selected_step_id.as_deref(), Some("gate"));
        assert_eq!(report.selected_kind.as_deref(), Some("gate"));
        assert_eq!(report.layout_nodes, 3);
        assert_eq!(report.layout_edges, 2);
        assert!(report.flow_width > 0.0 && report.flow_height > 0.0);
        assert!(report.gate_ready);
        assert_eq!(report.artifacts, 1);
        assert!(report.artifact_preview.contains("# Smoke plan"));
        fx.cleanup();
    }

    #[test]
    fn fixture_host_never_launches_real_sessions() {
        let fx = build_fixture("no-real").expect("build fixture");
        let snapshot = fx.backend.snapshot().unwrap();
        let run = snapshot.runs.iter().find(|r| r.id == fx.run_id).unwrap();
        // The plan step has an active tab id assigned by the engine, but the
        // no-op host did not spawn anything; the run is paused at the gate.
        assert_eq!(run.status, WorkflowRunStatus::WaitingGate);
        assert_eq!(fx.host.list_projects().len(), 1);
        fx.cleanup();
    }

    #[test]
    fn empty_state_canvas_defaults() {
        let state = WorkflowsUiState::new(empty_snapshot(), Vec::new());
        let model = state.canvas_model();
        assert!(model.steps.is_empty());
        assert!(model.step_runs.is_none());
        assert_eq!(model, CanvasModel::default());
    }
}
