//! MultiTerminals' GPUI Workflows workspace: templates, runs, DAG canvas,
//! step inspector, artifacts and worktree controls.
//!
//! This crate has **zero Tauri dependencies** and never touches the daemon; the
//! shell supplies a [`WorkflowsBackend`] (the real [`EngineBackend`] over
//! `mt-plugin-workflows` or a mock) and embeds [`WorkflowsWorkspace`].
//!
//! Layers:
//!
//! - [`model`] / [`flowchart`] — pure ported helpers and DAG layout.
//! - [`viewport`] — headless pan/zoom state (0.5–2.2, Fit/100%).
//! - [`element`] / [`view`] — the custom-painted DAG canvas entity.
//! - [`backend`] — [`WorkflowsBackend`] trait, [`EngineBackend`] adapter and
//!   [`NoopStepHost`].
//! - [`actions`] — action enum + execution against the backend.
//! - [`state`] — GPU-free workspace state, gating and outcome application.
//! - [`bridge`] — worker-thread bridge so backend I/O never blocks GPUI.
//! - [`headless`] — fixture helpers for tests and the smoke example.

pub mod actions;
pub mod backend;
pub mod bridge;
pub mod element;
pub mod events;
pub mod flowchart;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod headless;
pub mod markdown;
pub mod model;
pub mod state;
#[cfg(test)]
mod state_effort_tests;
#[cfg(test)]
mod state_tests;
pub mod view;
pub mod viewport;
pub mod workspace;

pub use actions::{execute_action, ActionData, ActionOutcome, WorkflowsAction};
pub use backend::{EngineBackend, NoopStepHost, WorkflowsBackend};
pub use bridge::{WorkflowsBridge, WorkflowsPump};
pub use element::WorkflowCanvasElement;
pub use flowchart::{
    clamp_zoom, compute_flowchart_layout, parse_path, FlowchartBounceArc, FlowchartEdge,
    FlowchartLayout, FlowchartNodeLayout, FlowchartStageGroup, PathCmd, DRAG_THRESHOLD_PX,
    MAX_ZOOM, MIN_ZOOM,
};
pub use model::{
    artifact_key, compute_pipeline_columns, compute_run_totals, extract_step_transcript,
    flatten_models_for_agent, format_cost_usd, format_duration_ms, format_model_spec,
    format_step_model_line, format_step_tooltip, format_tokens_compact, is_run_active,
    needs_owner_attention, parse_model_spec, pick_default_step_id, run_status_label,
    sort_workflow_runs, step_status_label, DiscoveredModelOption, ModelSpec, RunTotals,
    StepTranscriptLine, WORKFLOW_AGENT_IDS, WORKFLOW_EFFORT_OPTIONS, WORKFLOW_PERMISSION_OPTIONS,
    workflow_effort_options_for_agent,
};
pub use state::{
    apply_override_to_spec, empty_snapshot, CanvasModel, InspectorTab, LaunchForm,
    StepFormValues, WorkflowsUiState, WorkspaceTab,
};
pub use view::{WorkflowCanvas, WorkflowCanvasEvent};
pub use viewport::{edge_state, DragState, EdgeState, WorkflowViewport};
pub use events::{
    parse_workflow_attention_event, parse_workflow_attention_key, workflow_attention_key,
    StepChatRequest, WorkflowsHostUpdate, WorkflowsViewEvent,
};
pub use workspace::WorkflowsWorkspace;
pub use mt_plugin_workflows::types as workflow_types;
