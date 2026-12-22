//! Per-agent workflow effort/override validation tests (moved out of state.rs
//! to keep that module within its file-size budget).

use mt_plugin_workflows::types::{
    WorkflowSnapshot, WorkflowStepOverride, WorkflowStepSpec, WorkflowTemplate,
};

use crate::model::{cycle_step_agent, cycle_step_effort};
use crate::state::{default_custom_template, WorkflowsUiState};

fn state_with_template() -> (WorkflowsUiState, WorkflowStepSpec) {
    let mut tpl: WorkflowTemplate = default_custom_template(1);
    tpl.id = "tpl_effort".into();
    let step = tpl.steps[0].clone();
    let snapshot = WorkflowSnapshot {
        templates: vec![tpl],
        runs: Vec::new(),
    };
    let mut state = WorkflowsUiState::new(snapshot, vec![]);
    state.open_launch(Some("tpl_effort"), 0);
    (state, step)
}

#[test]
fn cycle_step_agent_clears_effort_unsupported_by_new_agent() {
    let mut step = default_custom_template(1).steps[0].clone();
    step.effort = Some("off".into());
    assert_eq!(cycle_step_agent(&mut step), "claude");
    assert_eq!(step.effort, None);
    step.effort = Some("max".into());
    assert_eq!(cycle_step_agent(&mut step), "codex");
    assert_eq!(step.effort, None);
    step.effort = Some("xhigh".into());
    assert_eq!(cycle_step_agent(&mut step), "pi");
    assert_eq!(step.effort.as_deref(), Some("xhigh"));
}

#[test]
fn cycle_step_effort_uses_agent_ladder() {
    let mut step = default_custom_template(1).steps[0].clone(); // pi, high
    assert_eq!(cycle_step_effort(&mut step).as_deref(), Some("xhigh"));
    assert_eq!(cycle_step_effort(&mut step).as_deref(), Some("max"));
    assert_eq!(cycle_step_effort(&mut step), None);
    assert_eq!(cycle_step_effort(&mut step).as_deref(), Some("off"));
    assert_eq!(cycle_step_effort(&mut step).as_deref(), Some("minimal"));
    assert_eq!(cycle_step_effort(&mut step).as_deref(), Some("low"));
}

#[test]
fn launch_overrides_validate_per_agent_effort_and_permission() {
    let (mut state, step) = state_with_template();
    assert!(state.set_launch_override_agent(&step.id, "codex"));
    assert!(!state.set_launch_override_effort(&step.id, Some("max")));
    assert!(state.set_launch_override_effort(&step.id, Some("xhigh")));
    state.launch.overrides[0].effort = Some("max".into());
    assert!(state.validate_launch_overrides().is_err());
    state.launch.overrides[0].effort = None;
    state.launch.overrides[0].permission = Some("admin".into());
    assert!(state.validate_launch_overrides().is_err());
    state.launch.overrides[0].permission = None;
    state.launch.overrides[0].agent = Some("claude".into());
    state.launch.overrides[0].effort = Some("xhigh".into());
    assert!(state.validate_launch_overrides().is_ok());

    // Applying a permission override updates the merged step.
    let mut merged = step.clone();
    crate::state::apply_override_to_spec(
        &mut merged,
        &WorkflowStepOverride {
            step_id: step.id.clone(),
            agent: None,
            provider: None,
            model: None,
            effort: None,
            permission: Some("full".into()),
            skipped: false,
        },
    );
    assert_eq!(merged.permission, "full");
}
