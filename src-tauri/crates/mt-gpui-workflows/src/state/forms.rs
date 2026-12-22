//! Template/step editing forms, launch form validation (`ValidateForm` / `FormState`)
//! and override mutations for [`WorkflowsUiState`].

use mt_gpui_ui::form::{FormState, ValidateForm, ValidationErrors};
use mt_host::host_spi::HostProjectSummary;
use mt_plugin_workflows::templates::validate_template;
use mt_plugin_workflows::types::{
    WorkflowBounceMode, WorkflowReviewConfig, WorkflowStepKind, WorkflowStepOverride,
    WorkflowStepSpec, WorkflowTemplate, WorkflowWorkspaceMode,
};
use serde_json::Map;

use crate::actions::WorkflowsAction;
pub use crate::model::{apply_override_to_spec, cycle_step_agent, cycle_step_effort};

use super::{non_empty, WorkflowsUiState};

#[derive(Debug, Clone, PartialEq)]
pub struct StepFormValues {
    pub id: String,
    pub title: String,
    pub prompt: String,
    pub provider: String,
    pub model: String,
    pub deps: String,
    pub input_artifacts: String,
    pub output_artifacts: String,
    pub review_targets: String,
    pub max_bounces: String,
}

impl StepFormValues {
    pub fn from_step(step: &WorkflowStepSpec) -> Self {
        let rev = step.review_config.as_ref();
        Self {
            id: step.id.clone(),
            title: step.title.clone(),
            prompt: step.role_prompt.clone(),
            provider: step.provider.clone().unwrap_or_default(),
            model: step.model.as_deref().unwrap_or("").trim().to_string(),
            deps: step.deps.join(", "),
            input_artifacts: step.input_artifacts.join(", "),
            output_artifacts: step.output_artifacts.join(", "),
            review_targets: rev.map(|r| r.bounce_targets.join(", ")).unwrap_or_default(),
            max_bounces: rev.map(|r| r.max_bounces.to_string()).unwrap_or_else(|| "2".into()),
        }
    }
}

impl ValidateForm for StepFormValues {
    fn validate(&self, errors: &mut ValidationErrors) {
        errors.require_non_empty("id", &self.id, "Step ID is required.");
        errors.require_non_empty("title", &self.title, "Step title is required.");
    }
}

pub fn format_step_model_input(step: &WorkflowStepSpec) -> String {
    crate::model::format_model_spec(step.provider.as_deref(), step.model.as_deref())
}

pub fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect()
}

pub fn parse_max_bounces(raw: &str) -> u32 {
    raw.trim().parse::<u32>().unwrap_or(1).clamp(1, 10)
}

// -------------------------------------------------------- Template helpers

fn make_agent_step(
    id: &str,
    title: &str,
    deps: &[&str],
    prompt: &str,
    effort: Option<&str>,
    permission: &str,
    workspace_mode: WorkflowWorkspaceMode,
    inputs: &[&str],
    outputs: &[&str],
    review_config: Option<WorkflowReviewConfig>,
) -> WorkflowStepSpec {
    let vec_s = |xs: &[&str]| xs.iter().map(|s| (*s).into()).collect();
    WorkflowStepSpec {
        id: id.into(), title: title.into(), kind: WorkflowStepKind::Agent,
        deps: vec_s(deps), role_prompt: prompt.into(), agent: "pi".into(),
        provider: None, model: None, effort: effort.map(ToString::to_string),
        permission: permission.into(), workspace_mode,
        input_artifacts: vec_s(inputs), output_artifacts: vec_s(outputs),
        review_config, extra: Map::new(),
    }
}

pub fn default_custom_template(now: u64) -> WorkflowTemplate {
    use WorkflowWorkspaceMode as Wm;
    WorkflowTemplate {
        id: String::new(),
        name: "Custom Workflow".into(),
        description: "Custom multi-agent pipeline.".into(),
        builtin: false,
        steps: vec![
            make_agent_step(
                "planner", "Planner", &[],
                "Analyze the task brief and write a clear implementation plan.",
                Some("high"), "default", Wm::ReadonlyArtifacts, &[], &["plan.md"], None,
            ),
            make_agent_step(
                "executor", "Executor", &["planner"],
                "Implement the plan in planner/plan.md and run verification.",
                None, "full", Wm::Shared, &["planner/plan.md"], &["summary.md"], None,
            ),
            make_agent_step(
                "reviewer", "Reviewer", &["executor"],
                "Review the implementation independently and write review.md.",
                Some("high"), "default", Wm::ReadonlyArtifacts,
                &["planner/plan.md", "executor/summary.md"], &["review.md", "verdict.json"],
                Some(WorkflowReviewConfig { bounce_targets: vec!["executor".into()], mode: WorkflowBounceMode::Manual, max_bounces: 2 }),
            ),
        ],
        created_at: now, updated_at: now, extra: Map::new(),
    }
}

pub fn default_new_step(existing_ids: &[String]) -> WorkflowStepSpec {
    let mut n = existing_ids.len() + 1;
    while existing_ids.iter().any(|id| id == &format!("step_{n}")) { n += 1; }
    let deps: Vec<&str> = existing_ids.last().map(|s| vec![s.as_str()]).unwrap_or_default();
    make_agent_step(
        &format!("step_{n}"), &format!("Step {n}"), &deps,
        "Describe this role and its expected output.",
        None, "full", WorkflowWorkspaceMode::Shared, &[], &[], None,
    )
}

pub fn add_step_to_draft(draft: &mut WorkflowTemplate) -> String {
    let existing: Vec<String> = draft.steps.iter().map(|s| s.id.clone()).collect();
    let step = default_new_step(&existing);
    let id = step.id.clone();
    draft.steps.push(step);
    id
}

pub fn remove_step_from_draft(draft: &mut WorkflowTemplate, index: usize) -> Option<String> {
    if draft.steps.len() <= 1 || index >= draft.steps.len() { return None; }
    let removed = draft.steps.remove(index);
    for step in &mut draft.steps {
        step.deps.retain(|d| d != &removed.id);
        if let Some(r) = step.review_config.as_mut() { r.bounce_targets.retain(|t| t != &removed.id); }
    }
    Some(removed.id)
}

pub fn move_step_in_draft(draft: &mut WorkflowTemplate, index: usize, delta: i32) -> bool {
    let target = index as i32 + delta;
    if target < 0 || target >= draft.steps.len() as i32 || index >= draft.steps.len() { return false; }
    draft.steps.swap(index, target as usize);
    true
}

pub fn rename_step_in_draft(draft: &mut WorkflowTemplate, index: usize, new_id: &str) -> bool {
    let Some(old) = draft.steps.get(index).map(|s| s.id.clone()) else { return false };
    let trimmed = new_id.trim();
    if trimmed.is_empty() || trimmed == old { return false; }
    let new = trimmed.to_string();
    draft.steps[index].id = new.clone();
    for step in &mut draft.steps {
        for dep in &mut step.deps { if dep == &old { *dep = new.clone(); } }
        if let Some(r) = step.review_config.as_mut() {
            for t in &mut r.bounce_targets { if t == &old { *t = new.clone(); } }
        }
    }
    true
}

pub fn apply_step_form(draft: &mut WorkflowTemplate, index: usize, form: &StepFormValues) -> bool {
    if index >= draft.steps.len() { return false; }
    let new_id = form.id.trim();
    if !new_id.is_empty() && new_id != draft.steps[index].id { rename_step_in_draft(draft, index, new_id); }
    let agent = draft.steps[index].agent.clone();
    let explicit = form.provider.trim();
    let (provider, model) = if explicit.is_empty() {
        let parsed = crate::model::parse_model_spec(&agent, &form.model);
        (parsed.provider, parsed.model)
    } else {
        let raw = form.model.trim();
        let stripped = raw.strip_prefix(&format!("{explicit}/")).unwrap_or(raw).trim();
        (Some(explicit.to_string()), non_empty(stripped))
    };
    let step = &mut draft.steps[index];
    step.title = form.title.trim().into();
    step.role_prompt = form.prompt.clone();
    step.provider = provider.filter(|p| !p.is_empty());
    step.model = model.filter(|m| !m.is_empty());
    step.deps = split_csv(&form.deps);
    step.input_artifacts = split_csv(&form.input_artifacts);
    step.output_artifacts = split_csv(&form.output_artifacts);
    if let Some(r) = step.review_config.as_mut() {
        r.bounce_targets = split_csv(&form.review_targets);
        r.max_bounces = parse_max_bounces(&form.max_bounces);
    }
    true
}

fn cycle_in<T: Copy + PartialEq>(options: &[T], current: T) -> T {
    options[options.iter().position(|o| *o == current).map(|p| (p + 1) % options.len()).unwrap_or(0)]
}

pub fn cycle_step_kind(step: &mut WorkflowStepSpec) -> WorkflowStepKind {
    let next = cycle_in(&[WorkflowStepKind::Agent, WorkflowStepKind::Gate, WorkflowStepKind::Signoff], step.kind);
    step.kind = next;
    if next == WorkflowStepKind::Agent && step.agent.trim().is_empty() { step.agent = "pi".into(); }
    next
}

pub fn cycle_step_permission(step: &mut WorkflowStepSpec) -> String {
    let cur = if step.permission.is_empty() { "default" } else { step.permission.as_str() };
    let next = cycle_in(&crate::model::WORKFLOW_PERMISSION_OPTIONS, cur).to_string();
    step.permission = next.clone();
    next
}

pub fn cycle_step_workspace_mode(step: &mut WorkflowStepSpec) -> WorkflowWorkspaceMode {
    let next = cycle_in(
        &[WorkflowWorkspaceMode::Shared, WorkflowWorkspaceMode::Worktree, WorkflowWorkspaceMode::ReadonlyArtifacts],
        step.workspace_mode,
    );
    step.workspace_mode = next;
    next
}

pub fn cycle_step_review_mode(step: &mut WorkflowStepSpec) -> Option<WorkflowBounceMode> {
    let (next, replace) = match &step.review_config {
        None => (
            Some(WorkflowBounceMode::Manual),
            Some(WorkflowReviewConfig { bounce_targets: Vec::new(), mode: WorkflowBounceMode::Manual, max_bounces: 2 }),
        ),
        Some(c) if c.mode == WorkflowBounceMode::Manual => (
            Some(WorkflowBounceMode::Auto),
            Some(WorkflowReviewConfig { bounce_targets: c.bounce_targets.clone(), mode: WorkflowBounceMode::Auto, max_bounces: c.max_bounces }),
        ),
        Some(_) => (None, None),
    };
    step.review_config = replace;
    next
}

// ------------------------------------------------------------ Launch form

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LaunchForm {
    pub template_id: String,
    pub project_id: String,
    pub title: String,
    pub brief: String,
    pub overrides: Vec<WorkflowStepOverride>,
}

impl ValidateForm for LaunchForm {
    fn validate(&self, errors: &mut ValidationErrors) {
        errors.require_non_empty("template_id", &self.template_id, "Choose a template first.");
        errors.require_non_empty("project_id", &self.project_id, "Choose a project first.");
        errors.require_non_empty("brief", &self.brief, "Enter a task brief so the workflow agents know what to build.");
    }
}

impl LaunchForm {
    pub fn new(template_id: &str, projects: &[HostProjectSummary]) -> Self {
        Self {
            template_id: template_id.into(),
            project_id: projects.first().map(|p| p.id.clone()).unwrap_or_default(),
            ..Self::default()
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let mut errors = ValidationErrors::new();
        ValidateForm::validate(self, &mut errors);
        for key in ["template_id", "project_id", "brief"] {
            if let Some(msg) = errors.get(key) { return Err(msg.to_string()); }
        }
        Ok(())
    }

    pub fn into_action(self) -> Result<WorkflowsAction, String> {
        self.validate()?;
        Ok(WorkflowsAction::StartRun {
            template_id: self.template_id,
            project_id: self.project_id,
            title: non_empty(&self.title),
            brief: self.brief.trim().into(),
            overrides: self.overrides,
        })
    }

    pub fn project_path<'a>(&self, projects: &'a [HostProjectSummary]) -> Option<&'a str> {
        projects.iter().find(|p| p.id == self.project_id).map(|p| p.path.as_str())
    }
}

// -------------------------------------------- Template & Launch on UiState

impl WorkflowsUiState {
    pub fn launch_form_state(&self) -> FormState<LaunchForm> { FormState::new(self.launch.clone()) }

    pub fn update_template_meta(&mut self, name: &str, description: &str) {
        let Some(draft) = self.template_draft.as_mut() else { return };
        if draft.name != name || draft.description != description {
            draft.name = name.into();
            draft.description = description.into();
            self.template_dirty = true;
            self.template_error = None;
            self.template_status = None;
        }
    }

    pub fn apply_selected_step_form(&mut self, form: &StepFormValues) -> bool {
        let Some(step_id) = self.selected_step_id.clone() else { return false };
        let Some(draft) = self.template_draft.as_mut() else { return false };
        let Some(index) = draft.steps.iter().position(|s| s.id == step_id) else { return false };
        if !apply_step_form(draft, index, form) { return false; }
        self.selected_step_id = Some(draft.steps[index].id.clone());
        self.mark_template_dirty(true);
        true
    }

    pub fn set_selected_step_model(&mut self, provider: Option<&str>, model: Option<&str>) -> bool {
        let provider = provider.map(str::trim).filter(|p| !p.is_empty());
        let model = model.map(str::trim).filter(|m| !m.is_empty());
        let Some(step) = self.selected_step_mut() else { return false };
        if step.provider.as_deref().map(str::trim) == provider && step.model.as_deref().map(str::trim) == model {
            return false;
        }
        step.provider = provider.map(str::to_string);
        step.model = model.map(str::to_string);
        self.mark_template_dirty(true);
        true
    }

    pub fn selected_discovered_models(&self, agent: Option<&str>) -> Vec<crate::model::DiscoveredModelOption> {
        let agent = agent.unwrap_or_else(|| self.selected_spec().map(|s| s.agent.as_str()).filter(|a| !a.is_empty()).unwrap_or("pi"));
        crate::model::flatten_models_for_agent(self.models.as_ref(), agent)
    }

    pub fn template_steps(&self) -> &[WorkflowStepSpec] {
        self.template_draft.as_ref().map(|t| t.steps.as_slice()).unwrap_or(&[])
    }

    pub fn add_step(&mut self) -> Option<String> {
        let id = add_step_to_draft(self.template_draft.as_mut()?);
        self.selected_step_id = Some(id.clone());
        self.mark_template_dirty(true);
        Some(id)
    }

    pub fn remove_step(&mut self, index: usize) -> Option<String> {
        let draft = self.template_draft.as_mut()?;
        let removed = remove_step_from_draft(draft, index)?;
        if self.selected_step_id.as_deref() == Some(removed.as_str()) {
            self.selected_step_id = draft.steps.get(index.min(draft.steps.len().saturating_sub(1))).map(|s| s.id.clone());
        }
        self.mark_template_dirty(true);
        Some(removed)
    }

    pub fn move_selected_step(&mut self, delta: i32) -> bool {
        let Some(step_id) = self.selected_step_id.clone() else { return false };
        let Some(draft) = self.template_draft.as_mut() else { return false };
        let Some(index) = draft.steps.iter().position(|s| s.id == step_id) else { return false };
        if move_step_in_draft(draft, index, delta) { self.mark_template_dirty(true); true } else { false }
    }

    fn selected_step_mut(&mut self) -> Option<&mut WorkflowStepSpec> {
        let step_id = self.selected_step_id.clone()?;
        self.template_draft.as_mut()?.steps.iter_mut().find(|s| s.id == step_id)
    }

    fn mutate_selected_step(&mut self, clear_error: bool, f: impl FnOnce(&mut WorkflowStepSpec)) -> bool {
        let Some(step) = self.selected_step_mut() else { return false };
        f(step);
        self.mark_template_dirty(clear_error);
        true
    }

    pub fn cycle_selected_step_kind(&mut self) -> bool { self.mutate_selected_step(true, |s| { cycle_step_kind(s); }) }
    pub fn cycle_selected_step_agent(&mut self) -> bool { self.mutate_selected_step(true, |s| { cycle_step_agent(s); }) }
    pub fn cycle_selected_step_effort(&mut self) -> bool { self.mutate_selected_step(false, |s| { cycle_step_effort(s); }) }
    pub fn cycle_selected_step_permission(&mut self) -> bool { self.mutate_selected_step(false, |s| { cycle_step_permission(s); }) }
    pub fn cycle_selected_step_workspace_mode(&mut self) -> bool { self.mutate_selected_step(false, |s| { cycle_step_workspace_mode(s); }) }
    pub fn cycle_selected_step_review_mode(&mut self) -> bool { self.mutate_selected_step(true, |s| { cycle_step_review_mode(s); }) }

    pub fn validate_draft(&self) -> Result<(), String> {
        validate_template(self.template_draft.as_ref().ok_or_else(|| "Select a template first.".to_string())?)
    }

    pub fn prepare_template_save(&mut self) -> Result<WorkflowsAction, String> {
        if let Err(err) = self.validate_draft() {
            self.template_error = Some(err.clone());
            self.template_status = None;
            return Err(err);
        }
        self.template_error = None;
        self.template_status = None;
        let mut draft = self.template_draft.clone().ok_or_else(|| "Select a template first.".to_string())?;
        if self.template_is_new {
            draft.id.clear();
            draft.builtin = false;
            Ok(WorkflowsAction::CreateTemplate(draft))
        } else {
            Ok(WorkflowsAction::UpdateTemplate(draft))
        }
    }

    pub fn duplicate_template_action(&self) -> Option<WorkflowsAction> {
        if self.template_is_new { return None; }
        let id = self.selected_template_id.clone()?;
        self.snapshot.templates.iter().find(|t| t.id == id)?;
        Some(WorkflowsAction::DuplicateTemplate { template_id: id, name: None })
    }

    pub fn can_delete_template(&self) -> bool {
        !self.template_is_new && self.selected_template_snapshot().is_some_and(|t| !t.builtin)
    }

    pub fn delete_template_action(&self) -> Option<WorkflowsAction> {
        self.can_delete_template().then(|| WorkflowsAction::DeleteTemplate {
            template_id: self.selected_template_id.clone().unwrap_or_default(),
        })
    }

    pub fn open_launch(&mut self, template_id: Option<&str>, _now: u64) {
        let tid = template_id.map(ToString::to_string)
            .or_else(|| self.selected_template_id.clone())
            .or_else(|| self.snapshot.templates.first().map(|t| t.id.clone()))
            .unwrap_or_default();
        self.launch = LaunchForm::new(&tid, &self.projects);
        self.launch_open = true;
        self.bump_launch();
    }

    pub fn open_launch_for_project(&mut self, project_id: &str, now: u64) {
        self.open_launch(None, now);
        if let Some(id) = non_empty(project_id) { self.launch.project_id = id; }
    }

    pub fn close_launch(&mut self) { self.launch_open = false; }

    pub fn close_any_overlay(&mut self, lightbox_open: &mut bool) -> bool {
        if *lightbox_open { *lightbox_open = false; return true; }
        if self.launch_open { self.close_launch(); return true; }
        false
    }

    pub fn select_launch_template(&mut self, template_id: &str) -> bool {
        if self.launch.template_id == template_id || !self.snapshot.templates.iter().any(|t| t.id == template_id) {
            return false;
        }
        self.launch.template_id = template_id.into();
        self.launch.overrides.clear();
        self.bump_launch();
        true
    }

    pub fn cycle_launch_template(&mut self, delta: i32) {
        if self.snapshot.templates.is_empty() { return; }
        let pos = self.snapshot.templates.iter().position(|t| t.id == self.launch.template_id).unwrap_or(0);
        let next = (pos as i32 + delta).rem_euclid(self.snapshot.templates.len() as i32) as usize;
        self.launch.template_id = self.snapshot.templates[next].id.clone();
        self.launch.overrides.clear();
        self.bump_launch();
    }

    pub fn cycle_launch_project(&mut self, delta: i32) {
        if self.projects.is_empty() { return; }
        let pos = self.projects.iter().position(|p| p.id == self.launch.project_id).unwrap_or(0);
        let next = (pos as i32 + delta).rem_euclid(self.projects.len() as i32) as usize;
        self.launch.project_id = self.projects[next].id.clone();
        self.bump_launch();
    }

    pub fn launch_template(&self) -> Option<&WorkflowTemplate> {
        self.snapshot.templates.iter().find(|t| t.id == self.launch.template_id)
    }

    pub fn launch_preview_steps(&self) -> Vec<WorkflowStepSpec> {
        let Some(tpl) = self.launch_template() else { return Vec::new() };
        let mut steps = tpl.steps.clone();
        for step in &mut steps {
            if let Some(ov) = self.launch_override(&step.id) { apply_override_to_spec(step, ov); }
        }
        steps
    }

    pub fn launch_override(&self, step_id: &str) -> Option<&WorkflowStepOverride> {
        self.launch.overrides.iter().find(|ov| ov.step_id == step_id)
    }

    pub(crate) fn launch_override_mut(&mut self, step_id: &str) -> Option<&mut WorkflowStepOverride> {
        if let Some(pos) = self.launch.overrides.iter().position(|ov| ov.step_id == step_id) {
            return self.launch.overrides.get_mut(pos);
        }
        let step = self.launch_template()?.steps.iter().find(|s| s.id == step_id)?.clone();
        self.launch.overrides.push(WorkflowStepOverride {
            step_id: step_id.into(),
            agent: Some(non_empty(&step.agent).unwrap_or_else(|| "pi".into())),
            provider: step.provider.clone(), model: step.model.clone(), effort: step.effort.clone(),
            permission: None, skipped: false,
        });
        self.launch.overrides.last_mut()
    }

    pub fn set_launch_override_agent(&mut self, step_id: &str, agent: &str) -> bool {
        let agent = agent.trim();
        if agent.is_empty() || !crate::model::WORKFLOW_AGENT_IDS.contains(&agent) { return false; }
        let Some(ov) = self.launch_override_mut(step_id) else { return false };
        ov.agent = Some(agent.into());
        ov.provider = Some(String::new());
        ov.model = Some(String::new());
        self.bump_launch();
        true
    }

    pub fn set_launch_override_model(&mut self, step_id: &str, raw: &str) -> bool {
        let Some(ov) = self.launch_override_mut(step_id) else { return false };
        if raw.trim().is_empty() {
            ov.provider = Some(String::new());
            ov.model = Some(String::new());
        } else {
            let agent = ov.agent.as_deref().and_then(non_empty).unwrap_or_else(|| "pi".into());
            let parsed = crate::model::parse_model_spec(&agent, raw);
            ov.provider = parsed.provider;
            ov.model = parsed.model;
        }
        self.bump_launch();
        true
    }

    pub fn set_launch_override_effort(&mut self, step_id: &str, effort: Option<&str>) -> bool {
        let effort = effort.map(str::trim).filter(|e| !e.is_empty());
        if let Some(effort) = effort {
            let Some(step) = self.launch_template().and_then(|t| t.steps.iter().find(|s| s.id == step_id)) else { return false };
            let agent = self.launch_override(step_id).and_then(|ov| ov.agent.as_deref()).map(str::trim)
                .filter(|a| !a.is_empty()).unwrap_or(step.agent.trim());
            if !crate::model::workflow_effort_options_for_agent(agent).contains(&effort) { return false; }
        }
        let Some(ov) = self.launch_override_mut(step_id) else { return false };
        ov.effort = effort.map(str::to_string);
        self.bump_launch();
        true
    }

    pub fn set_launch_override_skipped(&mut self, step_id: &str, skipped: bool) -> bool {
        let Some(ov) = self.launch_override_mut(step_id) else { return false };
        ov.skipped = skipped;
        self.bump_launch();
        true
    }

    pub fn reset_launch_override(&mut self, step_id: &str) -> bool {
        let before = self.launch.overrides.len();
        self.launch.overrides.retain(|ov| ov.step_id != step_id);
        let changed = self.launch.overrides.len() != before;
        if changed { self.bump_launch(); }
        changed
    }

    pub fn validate_launch_overrides(&self) -> Result<(), String> {
        let tpl = self.launch_template().ok_or_else(|| "Choose a template first.".to_string())?;
        for ov in &self.launch.overrides {
            let step = tpl.steps.iter().find(|s| s.id == ov.step_id)
                .ok_or_else(|| format!("Override references unknown step '{}'.", ov.step_id))?;
            if step.kind != WorkflowStepKind::Agent {
                return Err(format!("Only agent roles can be overridden ('{}' is a human step).", ov.step_id));
            }
            if let Some(a) = ov.agent.as_deref().map(str::trim) {
                if a.is_empty() || !crate::model::WORKFLOW_AGENT_IDS.contains(&a) {
                    return Err(format!("Unsupported agent '{a}' for step '{}'.", ov.step_id));
                }
            }
            let eff_agent = ov.agent.as_deref().map(str::trim).filter(|a| !a.is_empty()).unwrap_or_else(|| step.agent.trim());
            if let Some(p) = ov.permission.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                if !crate::model::WORKFLOW_PERMISSION_OPTIONS.contains(&p) {
                    return Err(format!("Unsupported permission '{p}' for step '{}'.", ov.step_id));
                }
            }
            if let Some(e) = ov.effort.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
                if !crate::model::workflow_effort_options_for_agent(eff_agent).contains(&e) {
                    return Err(format!("Unsupported effort '{e}' for step '{}' (agent '{eff_agent}').", ov.step_id));
                }
            }
        }
        Ok(())
    }

    pub fn launch_action(&self) -> Result<WorkflowsAction, String> {
        self.launch.validate()?;
        self.validate_launch_overrides()?;
        self.launch.clone().into_action()
    }
}
