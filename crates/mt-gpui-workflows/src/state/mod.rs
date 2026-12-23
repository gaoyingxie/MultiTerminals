//! GPU-free state, selection, snapshot synchronization and outcome application for Workflows.

mod forms;
mod gating;

pub use self::forms::*;
pub use self::gating::*;

use std::collections::HashSet;

use mt_host::host_spi::HostProjectSummary;
use mt_plugin_workflows::types::{
    WorkflowRun, WorkflowSnapshot, WorkflowStepRun, WorkflowStepSpec, WorkflowTemplate,
    WorkflowWorktreeDiff,
};
use serde_json::Value;

use crate::actions::{ActionData, ActionOutcome, WorkflowsAction};
use crate::events::{StepChatRequest, WorkflowsHostUpdate, WorkflowsViewEvent};
use crate::model::{
    extract_step_transcript, is_run_active, needs_owner_attention, pick_default_step_id,
    sort_workflow_runs, StepTranscriptLine,
};

pub fn empty_snapshot() -> WorkflowSnapshot {
    WorkflowSnapshot { templates: Vec::new(), runs: Vec::new() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceTab { Runs, Templates }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectorTab { Step, Artifacts, Worktree }

/// Pure inputs fed into [`WorkflowCanvas`](crate::view::WorkflowCanvas).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CanvasModel {
    pub steps: Vec<WorkflowStepSpec>,
    pub step_runs: Option<Vec<WorkflowStepRun>>,
    pub selected_step_id: Option<String>,
    pub compact: bool,
}

pub(crate) fn non_empty(raw: &str) -> Option<String> {
    let t = raw.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn format_conflicts(conflicts: &[String]) -> String {
    if conflicts.is_empty() { String::new() } else { format!(" Conflicts: {}", conflicts.join(", ")) }
}

pub type WorkflowArtifactEntryState = mt_plugin_workflows::types::WorkflowArtifactEntry;

pub struct WorkflowsUiState {
    pub snapshot: WorkflowSnapshot,
    pub projects: Vec<HostProjectSummary>,
    pub models: Option<Value>,
    pub tab: WorkspaceTab,
    pub selected_run_id: Option<String>,
    pub selected_template_id: Option<String>,
    pub selected_step_id: Option<String>,
    pub template_draft: Option<WorkflowTemplate>,
    pub template_is_new: bool,
    pub template_dirty: bool,
    pub template_error: Option<String>,
    pub template_status: Option<String>,
    pub inspector_tab: InspectorTab,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub loading: usize,
    pub editor_revision: u64,
    pub artifacts: Vec<WorkflowArtifactEntryState>,
    pub artifacts_run_id: Option<String>,
    pub selected_artifact_key: Option<String>,
    pub artifact_content: Option<String>,
    pub artifact_draft: String,
    pub artifact_dirty: bool,
    pub artifact_status: Option<String>,
    pub artifact_edited: bool,
    pub artifact_preview_mode: bool,
    pub summary_raw_mode: bool,
    pub worktree_diff: Option<WorkflowWorktreeDiff>,
    pub worktree_diff_key: Option<(String, String)>,
    pub worktree_status: Option<String>,
    pub worktree_error: Option<String>,
    pub launch_open: bool,
    pub launch: LaunchForm,
    pub launch_revision: u64,
    pub gate_note: String,
    pub gate_skips: Vec<String>,
    pub signoff_note: String,
    pub signoff_bounce_target: Option<String>,
    pub bounce_open: bool,
    pub bounce_reason: String,
    pub bounce_resume_existing: bool,
    pub resumed_steps: HashSet<String>,
}

impl WorkflowsUiState {
    pub fn new(snapshot: WorkflowSnapshot, projects: Vec<HostProjectSummary>) -> Self {
        let mut state = Self {
            snapshot, projects, models: None, tab: WorkspaceTab::Runs,
            selected_run_id: None, selected_template_id: None, selected_step_id: None,
            template_draft: None, template_is_new: false, template_dirty: false,
            template_error: None, template_status: None, inspector_tab: InspectorTab::Step,
            error: None, notice: None, loading: 0, editor_revision: 0,
            artifacts: Vec::new(), artifacts_run_id: None, selected_artifact_key: None,
            artifact_content: None, artifact_draft: String::new(), artifact_dirty: false,
            artifact_status: None, artifact_edited: false, artifact_preview_mode: true,
            summary_raw_mode: false, worktree_diff: None, worktree_diff_key: None,
            worktree_status: None, worktree_error: None, launch_open: false,
            launch: LaunchForm::default(), launch_revision: 0, gate_note: String::new(),
            gate_skips: Vec::new(), signoff_note: String::new(), signoff_bounce_target: None,
            bounce_open: false, bounce_reason: String::new(), bounce_resume_existing: true,
            resumed_steps: HashSet::new(),
        };
        state.select_first_run();
        state
    }

    pub(crate) fn bump_editor(&mut self) { self.editor_revision = self.editor_revision.wrapping_add(1); }
    pub(crate) fn bump_launch(&mut self) { self.launch_revision = self.launch_revision.wrapping_add(1); }

    pub(crate) fn mark_template_dirty(&mut self, clear_error: bool) {
        self.template_dirty = true;
        if clear_error { self.template_error = None; }
        self.template_status = None;
        self.bump_editor();
    }

    fn select_first_run(&mut self) {
        if let Some(id) = self.sorted_runs().first().map(|r| r.id.clone()) { self.select_run(&id); }
    }

    fn select_first_template(&mut self) -> bool {
        if let Some(id) = self.snapshot.templates.first().map(|t| t.id.clone()) {
            self.select_template(&id)
        } else {
            false
        }
    }

    fn clear_artifact_selection(&mut self) {
        self.selected_artifact_key = None;
        self.artifact_content = None;
        self.artifact_draft.clear();
        self.artifact_dirty = false;
    }

    fn clear_step_interactions(&mut self) {
        self.inspector_tab = InspectorTab::Step;
        self.bounce_open = false;
        self.bounce_reason.clear();
        self.bounce_resume_existing = true;
        self.gate_note.clear();
        self.gate_skips.clear();
        self.signoff_note.clear();
        self.signoff_bounce_target = None;
        self.worktree_diff = None;
        self.worktree_diff_key = None;
        self.worktree_status = None;
        self.worktree_error = None;
    }

    pub(crate) fn selected_run_step(&self) -> Option<(&WorkflowRun, &WorkflowStepSpec, &WorkflowStepRun)> {
        Some((self.selected_run()?, self.selected_spec()?, self.selected_step_run()?))
    }

    pub(crate) fn selected_artifact_parts(&self) -> Option<(String, String, String)> {
        let (step_id, name) = Self::split_artifact_key(self.selected_artifact_key.as_deref()?)?;
        Some((self.selected_run()?.id.clone(), step_id.into(), name.into()))
    }

    pub fn sorted_runs(&self) -> Vec<WorkflowRun> { sort_workflow_runs(&self.snapshot.runs) }
    pub fn active_run_count(&self) -> usize { self.snapshot.runs.iter().filter(|r| is_run_active(r.status)).count() }
    pub fn attention_run_count(&self) -> usize { self.snapshot.runs.iter().filter(|r| needs_owner_attention(r)).count() }
    pub fn selected_run(&self) -> Option<&WorkflowRun> { self.snapshot.runs.iter().find(|r| Some(r.id.as_str()) == self.selected_run_id.as_deref()) }
    pub fn selected_template(&self) -> Option<&WorkflowTemplate> { self.template_draft.as_ref() }
    pub fn selected_template_snapshot(&self) -> Option<&WorkflowTemplate> {
        self.snapshot.templates.iter().find(|t| Some(t.id.as_str()) == self.selected_template_id.as_deref())
    }

    pub fn selected_spec(&self) -> Option<&WorkflowStepSpec> {
        let sid = self.selected_step_id.as_deref()?;
        let steps = match self.tab {
            WorkspaceTab::Runs => &self.selected_run()?.steps_spec,
            WorkspaceTab::Templates => &self.template_draft.as_ref()?.steps,
        };
        steps.iter().find(|s| s.id == sid)
    }

    pub fn selected_step_run(&self) -> Option<&WorkflowStepRun> {
        let sid = self.selected_step_id.as_deref()?;
        self.selected_run()?.step_runs.iter().find(|s| s.step_id == sid)
    }

    pub fn set_tab(&mut self, tab: WorkspaceTab) {
        self.tab = tab;
        match tab {
            WorkspaceTab::Runs if self.selected_run_id.is_none() => self.select_first_run(),
            WorkspaceTab::Templates if self.template_draft.is_none() => { self.select_first_template(); }
            _ => {}
        }
    }

    pub fn select_run(&mut self, run_id: &str) -> bool {
        let Some(run) = self.snapshot.runs.iter().find(|r| r.id == run_id).cloned() else { return false };
        self.tab = WorkspaceTab::Runs;
        self.selected_run_id = Some(run.id.clone());
        self.selected_step_id = pick_default_step_id(&run);
        self.clear_step_interactions();
        self.clear_artifact_selection();
        self.artifact_status = None;
        if self.artifacts_run_id.as_deref() != Some(run.id.as_str()) {
            self.artifacts.clear();
            self.artifacts_run_id = None;
        }
        true
    }

    pub fn open_run(&mut self, run_id: &str, step_id: Option<&str>) -> bool {
        if !self.select_run(run_id) { return false; }
        if let Some(sid) = step_id.map(str::trim).filter(|s| !s.is_empty()) {
            if self.selected_run().is_some_and(|r| r.steps_spec.iter().any(|s| s.id == sid)) {
                self.selected_step_id = Some(sid.into());
                self.clear_step_interactions();
            }
        }
        true
    }

    pub fn select_template(&mut self, template_id: &str) -> bool {
        let Some(tpl) = self.snapshot.templates.iter().find(|t| t.id == template_id).cloned() else { return false };
        self.tab = WorkspaceTab::Templates;
        self.selected_template_id = Some(tpl.id.clone());
        self.selected_step_id = tpl.steps.first().map(|s| s.id.clone());
        self.template_draft = Some(tpl);
        self.template_is_new = false;
        self.template_dirty = false;
        self.template_error = None;
        self.template_status = None;
        self.clear_step_interactions();
        self.bump_editor();
        true
    }

    pub fn set_summary_raw_mode(&mut self, raw: bool) -> bool {
        let changed = self.summary_raw_mode != raw;
        self.summary_raw_mode = raw;
        changed
    }

    pub fn toggle_summary_raw_mode(&mut self) -> bool { self.summary_raw_mode = !self.summary_raw_mode; true }

    pub fn set_artifact_preview_mode(&mut self, preview: bool) -> bool {
        let changed = self.artifact_preview_mode != preview;
        self.artifact_preview_mode = preview;
        changed
    }

    pub fn artifact_preview_active(&self) -> bool {
        let is_md = self.selected_artifact_key.as_deref().is_some_and(|k| {
            let l = k.rsplit('/').next().unwrap_or(k).to_ascii_lowercase();
            l.ends_with(".md") || l.ends_with(".markdown")
        });
        is_md && self.artifact_preview_mode && !self.artifact_dirty
    }

    pub fn new_template(&mut self, now: u64) {
        let draft = default_custom_template(now);
        self.tab = WorkspaceTab::Templates;
        self.selected_template_id = None;
        self.selected_step_id = draft.steps.first().map(|s| s.id.clone());
        self.template_draft = Some(draft);
        self.template_is_new = true;
        self.template_dirty = true;
        self.template_error = None;
        self.template_status = None;
        self.clear_step_interactions();
        self.bump_editor();
    }

    pub fn select_step(&mut self, step_id: &str) -> bool {
        let exists = match self.tab {
            WorkspaceTab::Runs => self.selected_run().is_some_and(|r| r.steps_spec.iter().any(|s| s.id == step_id)),
            WorkspaceTab::Templates => self.template_draft.as_ref().is_some_and(|t| t.steps.iter().any(|s| s.id == step_id)),
        };
        if !exists { return false; }
        if self.selected_step_id.as_deref() != Some(step_id) {
            self.selected_step_id = Some(step_id.into());
            self.bounce_open = false;
            self.bounce_reason.clear();
            self.signoff_bounce_target = None;
            if self.worktree_diff_key.as_ref().map(|(_, s)| s.as_str()) != Some(step_id) {
                self.worktree_diff = None;
                self.worktree_diff_key = None;
            }
            self.bump_editor();
        }
        true
    }

    fn ensure_run_step_selected(&mut self, run: &WorkflowRun) {
        if !self.selected_step_id.as_deref().is_some_and(|id| run.steps_spec.iter().any(|s| s.id == id)) {
            self.selected_step_id = pick_default_step_id(run);
        }
    }

    pub fn apply_snapshot(&mut self, snapshot: WorkflowSnapshot) {
        self.snapshot = snapshot;
        if self.tab == WorkspaceTab::Runs {
            let valid = self.selected_run_id.as_deref().is_some_and(|id| self.snapshot.runs.iter().any(|r| r.id == id));
            if !valid {
                self.selected_run_id = None;
                self.selected_step_id = None;
                self.select_first_run();
            } else if let Some(run) = self.selected_run().cloned() {
                self.ensure_run_step_selected(&run);
            }
        }
        if !self.template_dirty && !self.template_is_new {
            if let Some(id) = self.selected_template_id.clone() {
                match self.snapshot.templates.iter().find(|t| t.id == id) {
                    Some(tpl) => self.template_draft = Some(tpl.clone()),
                    None => {
                        self.selected_template_id = None;
                        self.template_draft = None;
                        if self.tab == WorkspaceTab::Templates { self.select_first_template(); }
                    }
                }
            } else if self.tab == WorkspaceTab::Templates && self.template_draft.is_none() {
                self.select_first_template();
            }
        }
    }

    pub fn selected_step_transcript(&self) -> Vec<StepTranscriptLine> {
        self.selected_step_run().map(extract_step_transcript).unwrap_or_default()
    }

    pub fn transcript_for_step(&self, run_id: &str, step_id: &str) -> Vec<StepTranscriptLine> {
        self.snapshot.runs.iter().find(|r| r.id == run_id)
            .and_then(|r| r.step_runs.iter().find(|sr| sr.step_id == step_id))
            .map(extract_step_transcript)
            .unwrap_or_default()
    }

    pub fn request_step_chat_request(&mut self, run: &WorkflowRun, spec: &WorkflowStepSpec, sr: &WorkflowStepRun) -> StepChatRequest {
        self.resumed_steps.insert(format!("{}:{}", run.id, spec.id));
        StepChatRequest::from_step(run, spec, sr)
    }

    pub fn request_step_chat(&mut self, run: &WorkflowRun, spec: &WorkflowStepSpec, sr: &WorkflowStepRun) -> WorkflowsViewEvent {
        self.request_step_chat_request(run, spec, sr).to_view_event()
    }

    pub fn apply_host_update(&mut self, update: WorkflowsHostUpdate) -> bool {
        match update {
            WorkflowsHostUpdate::Snapshot(s) => { self.apply_snapshot(s); true }
            WorkflowsHostUpdate::Run(r) => { self.upsert_run(*r); true }
            WorkflowsHostUpdate::StepChatLaunched { run_id, step_id, session_id, tab_id, .. } => {
                let Some(sr) = self.snapshot.runs.iter_mut().find(|r| r.id == run_id)
                    .and_then(|r| r.step_runs.iter_mut().find(|s| s.step_id == step_id)) else { return false };
                let mut applied = false;
                if let Some(sid) = session_id.filter(|s| sr.session_id.as_deref() != Some(s.as_str())) {
                    sr.session_id = Some(sid);
                    applied = true;
                }
                if let Some(tid) = tab_id.filter(|t| sr.active_tab_id.as_deref() != Some(t.as_str())) {
                    sr.active_tab_id = Some(tid);
                    applied = true;
                }
                self.resumed_steps.insert(format!("{run_id}:{step_id}"));
                if applied { self.notice = Some("Step chat launched".into()); }
                true
            }
            WorkflowsHostUpdate::Refresh => false,
        }
    }

    pub fn canvas_model(&self) -> CanvasModel {
        match self.tab {
            WorkspaceTab::Templates => CanvasModel {
                steps: self.template_draft.as_ref().map(|t| t.steps.clone()).unwrap_or_default(),
                step_runs: None, selected_step_id: self.selected_step_id.clone(), compact: false,
            },
            WorkspaceTab::Runs => self.selected_run().map(|run| CanvasModel {
                steps: run.steps_spec.clone(), step_runs: Some(run.step_runs.clone()),
                selected_step_id: self.selected_step_id.clone(), compact: false,
            }).unwrap_or_default(),
        }
    }

    // ------------------------------------------------------ Outcome handling

    fn upsert_run(&mut self, run: WorkflowRun) {
        if let Some(e) = self.snapshot.runs.iter_mut().find(|r| r.id == run.id) { *e = run; } else { self.snapshot.runs.push(run); }
    }

    fn upsert_template(&mut self, tpl: WorkflowTemplate) {
        if let Some(e) = self.snapshot.templates.iter_mut().find(|t| t.id == tpl.id) { *e = tpl; } else { self.snapshot.templates.push(tpl); }
    }

    pub fn apply_outcome(&mut self, outcome: ActionOutcome, _now: u64) -> Vec<WorkflowsAction> {
        self.loading = self.loading.saturating_sub(1);
        let action = outcome.action.clone();
        let mut followups = Vec::new();
        match outcome.result {
            Err(err) => match &action {
                WorkflowsAction::CreateTemplate(_) | WorkflowsAction::UpdateTemplate(_)
                | WorkflowsAction::DuplicateTemplate { .. } | WorkflowsAction::DeleteTemplate { .. } => self.template_error = Some(err),
                WorkflowsAction::ReadArtifact { .. } | WorkflowsAction::WriteArtifact { .. }
                | WorkflowsAction::DeleteArtifact { .. } | WorkflowsAction::ListArtifacts { .. } => {
                    self.artifact_status = Some(err.clone());
                    self.error = Some(err);
                }
                WorkflowsAction::WorktreeDiff { .. } | WorkflowsAction::WorktreeMerge { .. }
                | WorkflowsAction::WorktreeMergeAll { .. } | WorkflowsAction::WorktreeClean { .. }
                | WorkflowsAction::WorktreeCleanRun { .. } => {
                    self.worktree_error = Some(err.clone());
                    self.error = Some(err);
                }
                _ => self.error = Some(err),
            },
            Ok(data) => match data {
                ActionData::Snapshot(snapshot) => {
                    let prev = (self.selected_run_id.clone(), self.selected_step_id.clone());
                    self.apply_snapshot(snapshot);
                    if (self.selected_run_id.as_ref(), self.selected_step_id.as_ref()) != (prev.0.as_ref(), prev.1.as_ref()) {
                        if let Some(run_id) = self.selected_run_id.clone() {
                            followups.push(WorkflowsAction::ListArtifacts { run_id });
                        }
                    }
                }
                ActionData::Models(value) => self.models = Some(value),
                ActionData::Template(tpl) => {
                    let id = tpl.id.clone();
                    self.upsert_template(tpl);
                    self.select_template(&id);
                    self.template_status = Some("Saved".into());
                }
                ActionData::TemplateDeleted(id) => {
                    self.snapshot.templates.retain(|t| t.id != id);
                    if self.selected_template_id.as_deref() == Some(id.as_str()) {
                        self.selected_template_id = None;
                        self.template_draft = None;
                        self.template_is_new = false;
                        self.template_dirty = false;
                        if !self.select_first_template() {
                            self.selected_step_id = None;
                            self.bump_editor();
                        }
                    }
                    self.template_status = Some("Template deleted".into());
                }
                ActionData::Run(run) => {
                    let was_start = matches!(action, WorkflowsAction::StartRun { .. });
                    let run_id = run.id.clone();
                    self.upsert_run(run);
                    if was_start || self.selected_run_id.is_none() {
                        self.select_run(&run_id);
                    } else if self.selected_run_id.as_deref() == Some(run_id.as_str()) {
                        if let Some(run) = self.selected_run().cloned() { self.ensure_run_step_selected(&run); }
                    }
                    match &action {
                        WorkflowsAction::BounceSteps { .. } | WorkflowsAction::RetryStep { .. }
                        | WorkflowsAction::GateDecide { .. } | WorkflowsAction::SignoffComplete { .. }
                        | WorkflowsAction::StopStep { .. } => {
                            self.bounce_open = false;
                            self.bounce_reason.clear();
                            self.gate_note.clear();
                            self.gate_skips.clear();
                            self.signoff_note.clear();
                        }
                        WorkflowsAction::WorktreeClean { .. } | WorkflowsAction::WorktreeCleanRun { .. } => {
                            self.worktree_status = Some("Worktree cleaned.".into());
                            self.worktree_error = None;
                            self.worktree_diff = None;
                            self.worktree_diff_key = None;
                        }
                        _ => {}
                    }
                    if was_start {
                        if let Some(run_id) = self.selected_run_id.clone() {
                            followups.push(WorkflowsAction::ListArtifacts { run_id });
                        }
                    }
                }
                ActionData::RunDeleted(id) => {
                    self.snapshot.runs.retain(|r| r.id != id);
                    if self.selected_run_id.as_deref() == Some(id.as_str()) {
                        self.selected_run_id = None;
                        self.selected_step_id = None;
                        self.artifacts.clear();
                        self.artifacts_run_id = None;
                        self.worktree_diff = None;
                        self.worktree_diff_key = None;
                        self.select_first_run();
                    }
                    self.notice = Some("Run deleted".into());
                }
                ActionData::Artifacts(list) => {
                    if let WorkflowsAction::ListArtifacts { run_id } = &action { self.artifacts_run_id = Some(run_id.clone()); }
                    self.artifacts = list;
                    if let Some(key) = self.selected_artifact_key.as_deref() {
                        if !self.artifact_key_exists(key) { self.clear_artifact_selection(); }
                    }
                    if self.selected_artifact_key.is_none() {
                        if let Some(first) = self.artifacts.first().cloned() {
                            self.selected_artifact_key = Some(Self::artifact_key(&first.step_id, &first.name));
                            if let Some(read) = self.read_artifact_action(&first.step_id, &first.name) { followups.push(read); }
                        }
                    }
                }
                ActionData::Artifact(content) => {
                    self.selected_artifact_key = Some(Self::artifact_key(&content.step_id, &content.name));
                    self.artifact_content = Some(content.content.clone());
                    self.artifact_draft = content.content;
                    self.artifact_dirty = false;
                    self.artifact_edited = false;
                    self.artifact_status = None;
                }
                ActionData::ArtifactDeleted { step_id, name } => {
                    let key = Self::artifact_key(&step_id, &name);
                    self.artifacts.retain(|a| Self::artifact_key(&a.step_id, &a.name) != key);
                    if self.selected_artifact_key.as_deref() == Some(key.as_str()) { self.clear_artifact_selection(); }
                    self.artifact_status = Some("Deleted".into());
                    if let WorkflowsAction::DeleteArtifact { run_id, .. } = &action {
                        followups.push(WorkflowsAction::ListArtifacts { run_id: run_id.clone() });
                    }
                }
                ActionData::WorktreeDiff(diff) => {
                    if let WorkflowsAction::WorktreeDiff { run_id, step_id } = &action {
                        self.worktree_diff_key = Some((run_id.clone(), step_id.clone()));
                    }
                    self.worktree_diff = Some(diff);
                    self.worktree_error = None;
                }
                ActionData::WorktreeMerge(result) => {
                    if result.merged {
                        self.worktree_status = Some(format!("Merged {} ({})", result.branch, result.strategy));
                        self.worktree_error = None;
                    } else {
                        self.worktree_error = Some(format!(
                            "Merge of {} failed: {}{}", result.branch, result.message, format_conflicts(&result.conflicts)
                        ));
                    }
                    followups.push(WorkflowsAction::Refresh);
                    if let WorkflowsAction::WorktreeMerge { run_id, step_id } = &action {
                        if self.selected_run_id.as_deref() == Some(run_id.as_str())
                            && self.selected_step_id.as_deref() == Some(step_id.as_str())
                        {
                            followups.push(WorkflowsAction::WorktreeDiff { run_id: run_id.clone(), step_id: step_id.clone() });
                        }
                    }
                }
                ActionData::WorktreeMergeAll(results) => {
                    if results.is_empty() {
                        self.worktree_status = Some("All worktrees are already merged or cleaned.".into());
                        self.worktree_error = None;
                    } else if let Some(f) = results.iter().find(|r| !r.merged) {
                        self.worktree_error = Some(format!(
                            "Stopped at {} ({}): {}{}", f.step_id, f.branch, f.message, format_conflicts(&f.conflicts)
                        ));
                    } else {
                        let ok = results.iter().filter(|r| r.merged).count();
                        self.worktree_status = Some(format!("Merged {ok} worktree{}.", if ok == 1 { "" } else { "s" }));
                        self.worktree_error = None;
                    }
                    followups.push(WorkflowsAction::Refresh);
                }
                ActionData::Ok => {}
            },
        }
        followups
    }

    fn artifact_key_exists(&self, key: &str) -> bool {
        self.artifacts.iter().any(|a| Self::artifact_key(&a.step_id, &a.name) == key)
    }
}
