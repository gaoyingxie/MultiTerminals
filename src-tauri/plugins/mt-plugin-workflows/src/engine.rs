//! Deterministic workflow DAG engine, artifact handoff, gates, bounce-back, and restart recovery.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use mt_host::agent_kind::AgentKind;
use mt_host::host_spi::{
    emit_plugin_event, HostStepUsage, StepSessionHost, StepSessionLaunch, StepSessionObserver,
};
use mt_host::json_store::LockedStore;
use mt_host::lock::LockOrRecover;
use serde_json::{Map, Value};

use crate::store::{normalize_slashes, now_ms, TemplatesEnvelope, WorkflowStore};
use crate::templates::{builtin_templates, validate_step_spec, validate_template};
use crate::types::{
    WorkflowArtifactContent, WorkflowArtifactEntry, WorkflowAttentionEvent, WorkflowBounceMode,
    WorkflowChangedEvent, WorkflowReviewConfig, WorkflowReviewVerdict, WorkflowRun,
    WorkflowRunStatus, WorkflowSnapshot, WorkflowStepAttempt, WorkflowStepKind,
    WorkflowStepOverride, WorkflowStepRun, WorkflowStepSpec, WorkflowStepStatus,
    WorkflowStepWorktree, WorkflowTemplate, WorkflowWorkspaceMode, WorkflowWorktreeDiff,
    WorkflowWorktreeMergeResult,
};
use crate::worktree;

const MAX_CONCURRENT_STEPS_PER_RUN: usize = 4;
const MAX_INLINE_ARTIFACT_BYTES: usize = 16 * 1024;
const MAX_SUMMARY_CHARS: usize = 4000;

struct LaunchDirective {
    run_id: String,
    step_id: String,
    launch: StepSessionLaunch,
    prompt: String,
    want_worktree: bool,
    existing_worktree: Option<WorkflowStepWorktree>,
}

#[derive(Default)]
struct DispatchPlan {
    directives: Vec<LaunchDirective>,
    attentions: Vec<WorkflowAttentionEvent>,
    stop_tabs: Vec<String>,
}

struct RunState {
    runs: Vec<WorkflowRun>,
    /// Active `tab_id -> (run_id, step_id)` lookup for fast observer routing.
    active_tabs: HashMap<String, (String, String)>,
}

pub struct WorkflowEngine {
    store: WorkflowStore,
    templates: LockedStore<TemplatesEnvelope>,
    host: Arc<dyn StepSessionHost>,
    state: Mutex<RunState>,
    emit_events: bool,
    enabled: AtomicBool,
}

impl WorkflowEngine {
    pub fn new(data_dir: &Path, host: Arc<dyn StepSessionHost>, emit_events: bool) -> Self {
        let store = WorkflowStore::new(data_dir);
        let now = now_ms();
        let templates = store.open_templates_store(builtin_templates(now));

        // Restart recovery: any step left `running` on disk cannot still have a live child
        // process, so mark it `interrupted` without silently re-running.
        let mut runs = store.load_runs();
        for run in &mut runs {
            let mut touched = false;
            for step in &mut run.step_runs {
                if step.status == WorkflowStepStatus::Running {
                    let msg = "MultiTerminals restarted before this step finished. Resume or Retry to continue.".into();
                    finalize_step_attempt(step, None, WorkflowStepStatus::Interrupted, None, Some(msg), now);
                    touched = true;
                }
                if step.review_verdict.is_none()
                    && step.status == WorkflowStepStatus::Completed
                    && run.steps_spec.iter().any(|s| s.id == step.step_id && s.review_config.is_some())
                {
                    if let Some(verdict) = parse_review_verdict_from_store(&store, &run.id, &step.step_id) {
                        step.review_verdict = Some(verdict);
                        touched = true;
                    }
                }
            }
            if touched {
                run.status = compute_run_status(run);
                run.updated_at = now;
                let _ = store.save_run(run);
            }
        }

        Self {
            store,
            templates,
            host,
            state: Mutex::new(RunState { runs, active_tabs: HashMap::new() }),
            emit_events,
            enabled: AtomicBool::new(true),
        }
    }

    pub fn host(&self) -> &Arc<dyn StepSessionHost> { &self.host }
    pub fn is_enabled(&self) -> bool { self.enabled.load(Ordering::Acquire) }

    pub fn set_enabled(&self, enabled: bool) {
        if self.enabled.swap(enabled, Ordering::AcqRel) && !enabled {
            self.shutdown();
        }
    }

    fn ensure_enabled(&self) -> Result<(), String> {
        self.is_enabled().then_some(()).ok_or_else(|| "workflows plugin is disabled".to_string())
    }

    pub fn shutdown(&self) {
        let tabs: Vec<String> = self.state.lock_or_recover().active_tabs.keys().cloned().collect();
        for tab_id in tabs {
            let _ = self.host.stop_step_session(&tab_id, "workflow-shutdown");
        }
    }

    fn emit_changed(&self, reason: &str, template_id: Option<String>, run_id: Option<String>, step_id: Option<String>) {
        if !self.emit_events { return; }
        let payload = serde_json::to_value(WorkflowChangedEvent {
            reason: reason.to_string(), template_id, run_id, step_id,
        })
        .unwrap_or(Value::Null);
        emit_plugin_event("workflows", "changed", payload);
    }

    fn emit_attention(&self, attn: &WorkflowAttentionEvent) {
        if !self.emit_events { return; }
        emit_plugin_event("workflows", "attention", serde_json::to_value(attn).unwrap_or(Value::Null));
    }

    fn apply_dispatch(&self, plan: DispatchPlan, stop_reason: &str) {
        for tab_id in plan.stop_tabs {
            let _ = self.host.stop_step_session(&tab_id, stop_reason);
        }
        self.execute_launch_directives(plan.directives);
        for attn in &plan.attentions {
            self.emit_attention(attn);
        }
    }

    pub fn snapshot(&self) -> WorkflowSnapshot {
        let templates = self.templates.read(|env| env.templates.clone());
        let runs = self.state.lock_or_recover().runs.clone();
        WorkflowSnapshot { templates, runs }
    }

    pub fn list_models(&self, agent: Option<&str>) -> Value { self.host.list_models(agent) }

    // ----------------------------------------------------------------- Templates CRUD

    pub fn create_template(&self, mut template: WorkflowTemplate) -> Result<WorkflowTemplate, String> {
        let now = now_ms();
        if template.id.trim().is_empty() {
            template.id = mt_host::mint_id("tpl");
        }
        template.builtin = false;
        template.created_at = now;
        template.updated_at = now;
        validate_template(&template)?;

        let saved = self.templates.mutate(|env| {
            if env.templates.iter().any(|t| t.id == template.id) {
                return Err(format!("Workflow template '{}' already exists", template.id));
            }
            env.templates.push(template.clone());
            Ok(template)
        })?;
        self.emit_changed("template_created", Some(saved.id.clone()), None, None);
        Ok(saved)
    }

    pub fn update_template(&self, mut template: WorkflowTemplate) -> Result<WorkflowTemplate, String> {
        validate_template(&template)?;
        let now = now_ms();
        let saved = self.templates.mutate(|env| {
            let existing = env.templates.iter_mut().find(|t| t.id == template.id)
                .ok_or_else(|| format!("Workflow template '{}' not found", template.id))?;
            template.builtin = existing.builtin;
            template.created_at = existing.created_at;
            template.updated_at = now;
            *existing = template.clone();
            Ok(template)
        })?;
        self.emit_changed("template_updated", Some(saved.id.clone()), None, None);
        Ok(saved)
    }

    pub fn duplicate_template(&self, template_id: &str, new_name: Option<String>) -> Result<WorkflowTemplate, String> {
        let now = now_ms();
        let copy = self.templates.mutate(|env| {
            let source = env.templates.iter().find(|t| t.id == template_id)
                .ok_or_else(|| format!("Workflow template '{}' not found", template_id))?;
            let mut copy = source.clone();
            copy.id = mt_host::mint_id("tpl");
            copy.builtin = false;
            copy.name = clean_opt(new_name).unwrap_or_else(|| format!("{} (Copy)", source.name));
            copy.created_at = now;
            copy.updated_at = now;
            env.templates.push(copy.clone());
            Ok(copy)
        })?;
        self.emit_changed("template_duplicated", Some(copy.id.clone()), None, None);
        Ok(copy)
    }

    pub fn delete_template(&self, template_id: &str) -> Result<(), String> {
        self.templates.mutate(|env| {
            let idx = env.templates.iter().position(|t| t.id == template_id)
                .ok_or_else(|| format!("Workflow template '{}' not found", template_id))?;
            if env.templates[idx].builtin {
                return Err("Built-in templates cannot be deleted (you can edit or duplicate them)".into());
            }
            env.templates.remove(idx);
            Ok(())
        })?;
        self.emit_changed("template_deleted", Some(template_id.to_string()), None, None);
        Ok(())
    }

    // ----------------------------------------------------------------- Runs lifecycle

    pub fn start_run(
        &self,
        template_id: &str,
        project_id: &str,
        title: Option<String>,
        brief: String,
        overrides: Vec<WorkflowStepOverride>,
    ) -> Result<WorkflowRun, String> {
        self.ensure_enabled()?;
        let project = self.host.list_projects().into_iter().find(|p| p.id == project_id)
            .ok_or_else(|| format!("Project '{project_id}' not found"))?;
        let template = self.templates.read(|env| env.templates.iter().find(|t| t.id == template_id).cloned())
            .ok_or_else(|| format!("Workflow template '{template_id}' not found"))?;
        validate_template(&template)?;

        for ov in &overrides {
            let step = template.steps.iter().find(|s| s.id == ov.step_id)
                .ok_or_else(|| format!("Invalid override: unknown step '{}'", ov.step_id))?;
            if step.kind != WorkflowStepKind::Agent {
                return Err(format!("Invalid override: step '{}' is not an agent step", ov.step_id));
            }
        }

        let now = now_ms();
        let run_id = mt_host::mint_id("wfr");
        let override_map: HashMap<String, WorkflowStepOverride> =
            overrides.into_iter().map(|o| (o.step_id.clone(), o)).collect();

        let mut steps_spec = template.steps.clone();
        let mut step_runs = Vec::with_capacity(steps_spec.len());
        for spec in &mut steps_spec {
            let mut skipped = false;
            if let Some(ov) = override_map.get(&spec.id) {
                if let Some(agent) = ov.agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    spec.agent = agent.to_string();
                }
                if ov.provider.is_some() { spec.provider = ov.provider.clone().filter(|s| !s.trim().is_empty()); }
                if ov.model.is_some() { spec.model = ov.model.clone().filter(|s| !s.trim().is_empty()); }
                if ov.effort.is_some() { spec.effort = ov.effort.clone().filter(|s| !s.trim().is_empty()); }
                if let Some(perm) = ov.permission.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    spec.permission = perm.to_string();
                }
                skipped = ov.skipped;
            }
            validate_step_spec(spec)?;
            step_runs.push(WorkflowStepRun {
                step_id: spec.id.clone(),
                status: if skipped { WorkflowStepStatus::Skipped } else { WorkflowStepStatus::Pending },
                finished_at: skipped.then_some(now),
                updated_at: now,
                ..Default::default()
            });
        }

        let clean_title = clean_opt(title).unwrap_or_else(|| {
            let first = brief.lines().next().unwrap_or("").trim();
            if !first.is_empty() { truncate_chars(first, 72) } else { format!("{} — {}", template.name, project.name) }
        });

        let run_dir = normalize_slashes(&self.store.run_dir(&run_id));
        self.store.write_brief(&run_id, &brief)?;

        let (run, plan) = {
            let mut state = self.state.lock_or_recover();
            let mut run = WorkflowRun {
                id: run_id.clone(),
                template_id: template.id,
                template_name: template.name,
                title: clean_title,
                project_id: project.id,
                project_name: project.name,
                cwd: project.path,
                brief,
                status: WorkflowRunStatus::Running,
                steps_spec,
                step_runs,
                run_dir,
                created_at: now,
                updated_at: now,
                finished_at: None,
                extra: Map::new(),
            };
            let plan = self.advance_run_locked(&mut run, &mut state.active_tabs, now);
            self.store.save_run(&run)?;
            state.runs.insert(0, run.clone());
            (run, plan)
        };

        self.apply_dispatch(plan, "run-start");
        let updated = self.get_run(&run.id).unwrap_or(run);
        self.emit_changed("run_started", Some(template_id.to_string()), Some(updated.id.clone()), None);
        Ok(updated)
    }

    pub fn decide_gate(
        &self,
        run_id: &str,
        step_id: &str,
        approved: bool,
        note: Option<String>,
        skip_step_ids: Vec<String>,
        bounce_to_step_ids: Vec<String>,
    ) -> Result<WorkflowRun, String> {
        self.ensure_enabled()?;
        let now = now_ms();
        let (run, plan) = {
            let mut state = self.state.lock_or_recover();
            let RunState { runs, active_tabs } = &mut *state;
            let run = find_run_mut(runs, run_id)?;
            let spec = find_spec(run, step_id)?.clone();
            if spec.kind != WorkflowStepKind::Gate {
                return Err(format!("Step '{step_id}' is not a gate step"));
            }
            let step_idx = find_step_idx(run, step_id)?;
            if run.step_runs[step_idx].status != WorkflowStepStatus::WaitingGate {
                return Err(format!("Gate '{step_id}' is not currently waiting for a decision"));
            }

            let clean_note = clean_opt(note);
            let mut stop_tabs = Vec::new();
            if approved {
                complete_human_step(&mut run.step_runs[step_idx], clean_note, now);
                for skip_id in skip_step_ids {
                    if let Some(target) = run.step_runs.iter_mut()
                        .find(|s| s.step_id == skip_id && s.status == WorkflowStepStatus::Pending)
                    {
                        target.status = WorkflowStepStatus::Skipped;
                        target.finished_at = Some(now);
                        target.updated_at = now;
                    }
                }
            } else {
                let targets = if bounce_to_step_ids.is_empty() { spec.deps.clone() } else { bounce_to_step_ids };
                if targets.is_empty() {
                    return Err("Gate rejection requires at least one upstream target step".into());
                }
                let feedback = clean_note.unwrap_or_else(|| {
                    format!("Rejected at gate '{}'. Please revise and try again.", spec.title)
                });
                let step = &mut run.step_runs[step_idx];
                step.gate_approved = Some(false);
                step.gate_note = Some(feedback.clone());
                step.updated_at = now;
                stop_tabs = reset_steps_for_bounce(run, &targets, &feedback, true, active_tabs, now)?;
            }

            let mut plan = self.advance_run_locked(run, active_tabs, now);
            plan.stop_tabs = stop_tabs;
            self.store.save_run(run)?;
            (run.clone(), plan)
        };

        self.apply_dispatch(plan, "gate-bounce");
        let updated = self.get_run(run_id).unwrap_or(run);
        self.emit_changed(
            if approved { "gate_approved" } else { "gate_rejected" },
            None,
            Some(run_id.into()),
            Some(step_id.into()),
        );
        Ok(updated)
    }

    pub fn complete_signoff(
        &self,
        run_id: &str,
        step_id: &str,
        note: Option<String>,
        merge_worktrees: bool,
    ) -> Result<WorkflowRun, String> {
        self.ensure_enabled()?;
        validate_signoff_ready(find_run(&self.state.lock_or_recover().runs, run_id)?, step_id)?;

        if merge_worktrees {
            if let Some(failed) = self.worktree_merge_all(run_id)?.into_iter().find(|r| !r.merged) {
                let conflict_note = if failed.conflicts.is_empty() {
                    String::new()
                } else {
                    format!(" Conflicts: {}", failed.conflicts.join(", "))
                };
                return Err(format!(
                    "Could not merge step '{}' ({}): {}{}",
                    failed.step_id, failed.branch, failed.message, conflict_note
                ));
            }
        }

        let now = now_ms();
        let (run, plan) = {
            let mut state = self.state.lock_or_recover();
            let RunState { runs, active_tabs } = &mut *state;
            let run = find_run_mut(runs, run_id)?;
            validate_signoff_ready(run, step_id)?;
            complete_human_step(find_step_mut(run, step_id)?, clean_opt(note), now);
            let plan = self.advance_run_locked(run, active_tabs, now);
            self.store.save_run(run)?;
            (run.clone(), plan)
        };

        self.apply_dispatch(plan, "signoff");
        let updated = self.get_run(run_id).unwrap_or(run);
        self.emit_changed("signoff_completed", None, Some(run_id.into()), Some(step_id.into()));
        Ok(updated)
    }

    pub fn bounce_steps(
        &self,
        run_id: &str,
        target_step_ids: Vec<String>,
        reason: String,
        resume_existing: bool,
    ) -> Result<WorkflowRun, String> {
        if target_step_ids.is_empty() {
            return Err("Select at least one step to bounce back".into());
        }
        let feedback = if reason.trim().is_empty() {
            "Review requested revisions. Please inspect review findings and fix the reported issues.".into()
        } else {
            reason.trim().to_string()
        };
        self.bounce_and_advance(run_id, &target_step_ids, &feedback, resume_existing, "workflow-bounce", "step_bounced", None)
    }

    pub fn retry_step(
        &self,
        run_id: &str,
        step_id: &str,
        resume_existing: bool,
        feedback: Option<String>,
    ) -> Result<WorkflowRun, String> {
        let msg = clean_opt(feedback).unwrap_or_default();
        self.bounce_and_advance(run_id, &[step_id.into()], &msg, resume_existing, "step-retry", "step_retried", Some(step_id))
    }

    fn bounce_and_advance(
        &self,
        run_id: &str,
        targets: &[String],
        feedback: &str,
        resume_existing: bool,
        stop_reason: &str,
        event_reason: &str,
        event_step: Option<&str>,
    ) -> Result<WorkflowRun, String> {
        self.ensure_enabled()?;
        let now = now_ms();
        let (run, plan) = {
            let mut state = self.state.lock_or_recover();
            let RunState { runs, active_tabs } = &mut *state;
            let run = find_run_mut(runs, run_id)?;
            let stop_tabs = reset_steps_for_bounce(run, targets, feedback, resume_existing, active_tabs, now)?;
            let mut plan = self.advance_run_locked(run, active_tabs, now);
            plan.stop_tabs = stop_tabs;
            self.store.save_run(run)?;
            (run.clone(), plan)
        };

        self.apply_dispatch(plan, stop_reason);
        let updated = self.get_run(run_id).unwrap_or(run);
        self.emit_changed(event_reason, None, Some(run_id.into()), event_step.map(str::to_string));
        Ok(updated)
    }

    pub fn stop_step(&self, run_id: &str, step_id: &str) -> Result<WorkflowRun, String> {
        let now = now_ms();
        let (run, tab_to_stop) = {
            let mut state = self.state.lock_or_recover();
            let RunState { runs, active_tabs } = &mut *state;
            let run = find_run_mut(runs, run_id)?;
            let step = find_step_mut(run, step_id)?;
            let tab = step.active_tab_id.take();
            if step.status == WorkflowStepStatus::Running {
                finalize_step_attempt(step, None, WorkflowStepStatus::Cancelled, None, None, now);
            }
            if let Some(t) = tab.as_deref() { active_tabs.remove(t); }
            run.status = compute_run_status(run);
            run.updated_at = now;
            self.store.save_run(run)?;
            (run.clone(), tab)
        };

        if let Some(tab_id) = tab_to_stop {
            let _ = self.host.stop_step_session(&tab_id, "step-stopped");
        }
        self.emit_changed("step_stopped", None, Some(run_id.into()), Some(step_id.into()));
        Ok(run)
    }

    pub fn cancel_run(&self, run_id: &str) -> Result<WorkflowRun, String> {
        let now = now_ms();
        let (run, stop_tabs) = {
            let mut state = self.state.lock_or_recover();
            let RunState { runs, active_tabs } = &mut *state;
            let run = find_run_mut(runs, run_id)?;
            let mut stop_tabs = Vec::new();
            for step in &mut run.step_runs {
                if let Some(tab) = step.active_tab_id.take() {
                    active_tabs.remove(&tab);
                    stop_tabs.push(tab);
                }
                if matches!(
                    step.status,
                    WorkflowStepStatus::Running
                        | WorkflowStepStatus::Pending
                        | WorkflowStepStatus::Ready
                        | WorkflowStepStatus::WaitingGate
                        | WorkflowStepStatus::WaitingSignoff
                ) {
                    step.status = WorkflowStepStatus::Cancelled;
                    step.waiting_approval = false;
                    step.approval_tool = None;
                    step.finished_at = Some(now);
                    step.updated_at = now;
                }
            }
            run.status = WorkflowRunStatus::Cancelled;
            run.finished_at = Some(now);
            run.updated_at = now;
            self.store.save_run(run)?;
            (run.clone(), stop_tabs)
        };

        for tab_id in stop_tabs {
            let _ = self.host.stop_step_session(&tab_id, "run-cancelled");
        }
        self.emit_changed("run_cancelled", None, Some(run_id.into()), None);
        Ok(run)
    }

    pub fn delete_run(&self, run_id: &str) -> Result<(), String> {
        let (stop_tabs, worktrees_to_clean, repo_root) = {
            let mut state = self.state.lock_or_recover();
            let idx = state.runs.iter().position(|r| r.id == run_id)
                .ok_or_else(|| format!("Workflow run '{run_id}' not found"))?;
            let removed = state.runs.remove(idx);
            let (mut stop_tabs, mut worktrees) = (Vec::new(), Vec::new());
            for step in &removed.step_runs {
                if let Some(tab) = &step.active_tab_id {
                    state.active_tabs.remove(tab);
                    stop_tabs.push(tab.clone());
                }
                if let Some(wt) = step.worktree.as_ref().filter(|w| !w.cleaned) {
                    worktrees.push(wt.clone());
                }
            }
            (stop_tabs, worktrees, removed.cwd)
        };

        for tab_id in stop_tabs { let _ = self.host.stop_step_session(&tab_id, "run-deleted"); }
        for wt in &worktrees_to_clean { let _ = worktree::cleanup_step_worktree(wt); }
        let _ = worktree::cleanup_orphan_worktrees(Path::new(&repo_root), &self.store.worktrees_root(run_id), &[]);
        self.store.delete_run_dir(run_id)?;
        self.emit_changed("run_deleted", None, Some(run_id.into()), None);
        Ok(())
    }

    // ----------------------------------------------------------------- Worktrees (M2)

    fn load_step_worktree(
        &self,
        run_id: &str,
        step_id: &str,
        reject_running_msg: Option<&str>,
    ) -> Result<(WorkflowStepWorktree, String), String> {
        let state = self.state.lock_or_recover();
        let run = find_run(&state.runs, run_id)?;
        let step = find_step(run, step_id)?;
        if let Some(msg) = reject_running_msg {
            if step.status == WorkflowStepStatus::Running {
                return Err(msg.into());
            }
        }
        let wt = step.worktree.clone()
            .ok_or_else(|| format!("Step '{step_id}' does not have an isolated git worktree"))?;
        let title = run.steps_spec.iter().find(|s| s.id == step_id)
            .map(|s| s.title.clone()).unwrap_or_else(|| step_id.into());
        Ok((wt, title))
    }

    fn mutate_run_and_save(&self, run_id: &str, f: impl FnOnce(&mut WorkflowRun, u64)) -> Option<WorkflowRun> {
        let now = now_ms();
        let mut state = self.state.lock_or_recover();
        let run = state.runs.iter_mut().find(|r| r.id == run_id)?;
        f(run, now);
        run.updated_at = now;
        let _ = self.store.save_run(run);
        Some(run.clone())
    }

    pub fn worktree_diff(&self, run_id: &str, step_id: &str) -> Result<WorkflowWorktreeDiff, String> {
        let (wt, _) = self.load_step_worktree(run_id, step_id, None)?;
        if wt.cleaned { return Err(format!("Worktree for step '{step_id}' has already been cleaned")); }
        worktree::diff_step_worktree(run_id, step_id, &wt)
    }

    pub fn worktree_merge(&self, run_id: &str, step_id: &str) -> Result<WorkflowWorktreeMergeResult, String> {
        let (wt, step_title) = self.load_step_worktree(
            run_id, step_id, Some("Wait for this step to finish or stop it before merging its worktree"),
        )?;
        if wt.cleaned { return Err(format!("Worktree for step '{step_id}' has already been cleaned")); }

        let res = worktree::merge_step_worktree(run_id, step_id, &step_title, &wt)?;
        if res.merged {
            self.mutate_run_and_save(run_id, |run, now| {
                if let Some(step) = run.step_runs.iter_mut().find(|s| s.step_id == step_id) {
                    if let Some(step_wt) = step.worktree.as_mut() { step_wt.merged = true; }
                    step.updated_at = now;
                }
            });
            self.emit_changed("worktree_merged", None, Some(run_id.into()), Some(step_id.into()));
        }
        Ok(res)
    }

    /// Merge every unmerged, uncleaned step worktree for a run in template order.
    /// Stops immediately on the first non-merged result so the main repository stays clean.
    pub fn worktree_merge_all(&self, run_id: &str) -> Result<Vec<WorkflowWorktreeMergeResult>, String> {
        let step_ids: Vec<String> = {
            let state = self.state.lock_or_recover();
            let run = find_run(&state.runs, run_id)?;
            run.steps_spec.iter().filter_map(|spec| {
                let wt = run.step_runs.iter().find(|s| s.step_id == spec.id)?.worktree.as_ref()?;
                (!wt.merged && !wt.cleaned).then(|| spec.id.clone())
            }).collect()
        };

        let mut results = Vec::with_capacity(step_ids.len());
        for step_id in step_ids {
            let res = self.worktree_merge(run_id, &step_id)?;
            let ok = res.merged;
            results.push(res);
            if !ok { break; }
        }
        Ok(results)
    }

    pub fn worktree_clean(&self, run_id: &str, step_id: &str, force: bool) -> Result<WorkflowRun, String> {
        let (wt, _) = self.load_step_worktree(
            run_id, step_id, Some("Cannot clean worktree while step is still running"),
        )?;
        if !wt.merged && !force {
            return Err("Worktree branch is not merged yet; merge first or pass force=true to discard it".into());
        }
        if !wt.cleaned { worktree::cleanup_step_worktree(&wt)?; }

        let updated = self.mutate_run_and_save(run_id, |run, now| {
            if let Some(step) = run.step_runs.iter_mut().find(|s| s.step_id == step_id) {
                if let Some(step_wt) = step.worktree.as_mut() { step_wt.cleaned = true; }
                step.updated_at = now;
            }
        })
        .ok_or_else(|| format!("Workflow run '{run_id}' not found"))?;
        self.emit_changed("worktree_cleaned", None, Some(run_id.into()), Some(step_id.into()));
        Ok(updated)
    }

    pub fn worktree_clean_run(&self, run_id: &str, force: bool) -> Result<WorkflowRun, String> {
        let (targets, repo_root, keep_paths) = {
            let state = self.state.lock_or_recover();
            let run = find_run(&state.runs, run_id)?;
            let (mut targets, mut keep_paths) = (Vec::new(), Vec::new());
            for s in &run.step_runs {
                let Some(wt) = s.worktree.as_ref().filter(|w| !w.cleaned) else { continue; };
                if s.status == WorkflowStepStatus::Running || (!wt.merged && !force) {
                    keep_paths.push(wt.path.clone());
                } else {
                    targets.push((s.step_id.clone(), wt.clone()));
                }
            }
            (targets, run.cwd.clone(), keep_paths)
        };

        let cleaned_ids: Vec<String> = targets
            .into_iter()
            .filter_map(|(step_id, wt)| worktree::cleanup_step_worktree(&wt).ok().map(|()| step_id))
            .collect();
        let orphan_cleaned = worktree::cleanup_orphan_worktrees(
            Path::new(&repo_root), &self.store.worktrees_root(run_id), &keep_paths,
        );

        let updated = if cleaned_ids.is_empty() {
            self.get_run(run_id)
        } else {
            self.mutate_run_and_save(run_id, |run, now| {
                for step in &mut run.step_runs {
                    if cleaned_ids.contains(&step.step_id) {
                        if let Some(step_wt) = step.worktree.as_mut() { step_wt.cleaned = true; }
                        step.updated_at = now;
                    }
                }
            })
        }
        .ok_or_else(|| format!("Workflow run '{run_id}' not found"))?;

        if !cleaned_ids.is_empty() || orphan_cleaned > 0 {
            self.emit_changed("worktree_cleaned", None, Some(run_id.into()), None);
        }
        Ok(updated)
    }

    // ----------------------------------------------------------------- Artifacts

    pub fn list_artifacts(&self, run_id: &str) -> Result<Vec<WorkflowArtifactEntry>, String> {
        self.ensure_run_exists(run_id)?;
        Ok(self.store.list_run_artifacts(run_id))
    }

    pub fn read_artifact(&self, run_id: &str, step_id: &str, name: &str) -> Result<WorkflowArtifactContent, String> {
        self.ensure_run_exists(run_id)?;
        self.store.read_artifact(run_id, step_id, name)
    }

    pub fn write_artifact(&self, run_id: &str, step_id: &str, name: &str, content: &str) -> Result<WorkflowArtifactContent, String> {
        self.ensure_run_exists(run_id)?;
        let saved = self.store.write_artifact(run_id, step_id, name, content)?;
        self.sync_step_artifacts(run_id, step_id, "artifact_updated");
        Ok(saved)
    }

    pub fn delete_artifact(&self, run_id: &str, step_id: &str, name: &str) -> Result<(), String> {
        self.ensure_run_exists(run_id)?;
        self.store.delete_artifact(run_id, step_id, name)?;
        self.sync_step_artifacts(run_id, step_id, "artifact_deleted");
        Ok(())
    }

    fn sync_step_artifacts(&self, run_id: &str, step_id: &str, event: &str) {
        self.mutate_run_and_save(run_id, |run, now| {
            if let Some(step) = run.step_runs.iter_mut().find(|s| s.step_id == step_id) {
                step.artifacts = self.store.list_step_artifact_names(run_id, step_id);
                step.updated_at = now;
            }
        });
        self.emit_changed(event, None, Some(run_id.into()), Some(step_id.into()));
    }

    // ----------------------------------------------------------------- Internal scheduling

    fn ensure_run_exists(&self, run_id: &str) -> Result<(), String> {
        find_run(&self.state.lock_or_recover().runs, run_id).map(|_| ())
    }

    fn get_run(&self, run_id: &str) -> Option<WorkflowRun> {
        self.state.lock_or_recover().runs.iter().find(|r| r.id == run_id).cloned()
    }

    fn advance_run_locked(
        &self,
        run: &mut WorkflowRun,
        active_tabs: &mut HashMap<String, (String, String)>,
        now: u64,
    ) -> DispatchPlan {
        let mut plan = DispatchPlan::default();
        if matches!(run.status, WorkflowRunStatus::Cancelled) {
            return plan;
        }

        let mut running_count = run.step_runs.iter().filter(|s| s.status == WorkflowStepStatus::Running).count();
        let status_by_id: HashMap<&str, WorkflowStepStatus> =
            run.step_runs.iter().map(|s| (s.step_id.as_str(), s.status)).collect();

        let ready_indices: Vec<usize> = run.steps_spec.iter().enumerate().filter_map(|(idx, spec)| {
            let current = run.step_runs.get(idx)?.status;
            if !matches!(current, WorkflowStepStatus::Pending | WorkflowStepStatus::Ready) {
                return None;
            }
            spec.deps.iter().all(|dep| status_by_id.get(dep.as_str()).is_some_and(|st| st.is_terminal_ok()))
                .then_some(idx)
        }).collect();

        for idx in ready_indices {
            let spec = run.steps_spec[idx].clone();
            match spec.kind {
                WorkflowStepKind::Gate => {
                    let step = &mut run.step_runs[idx];
                    step.status = WorkflowStepStatus::WaitingGate;
                    step.started_at.get_or_insert(now);
                    step.updated_at = now;
                    plan.attentions.push(attn(
                        &run.id, &spec.id, "needs-input",
                        format!("Workflow gate: {}", spec.title),
                        format!("{} is waiting for your approval.", run.title),
                    ));
                }
                WorkflowStepKind::Signoff => {
                    let has_reject = run.step_runs.iter().any(|s| {
                        s.review_verdict.as_ref().is_some_and(|v| v.decision.eq_ignore_ascii_case("reject"))
                    });
                    let step = &mut run.step_runs[idx];
                    step.status = WorkflowStepStatus::WaitingSignoff;
                    step.started_at.get_or_insert(now);
                    step.updated_at = now;
                    let (title, body) = if has_reject {
                        (
                            format!("Workflow review rejected — action needed: {}", run.title),
                            "Review reported a reject verdict. Inspect findings and bounce or override in Sign-off.".into(),
                        )
                    } else {
                        (
                            format!("Workflow ready for sign-off: {}", run.title),
                            format!("Step '{}' is ready for final review.", spec.title),
                        )
                    };
                    plan.attentions.push(attn(&run.id, &spec.id, "needs-input", title, body));
                }
                WorkflowStepKind::Agent => {
                    if running_count >= MAX_CONCURRENT_STEPS_PER_RUN {
                        run.step_runs[idx].status = WorkflowStepStatus::Ready;
                        continue;
                    }
                    let _ = self.store.ensure_step_artifact_dir(&run.id, &spec.id);
                    let stored_session_id = run.step_runs[idx].session_id.clone();
                    let requires_uuid = matches!(AgentKind::parse(&spec.agent), Some(AgentKind::Claude | AgentKind::Codex));
                    let resume = stored_session_id.is_some()
                        && (!requires_uuid || stored_session_id.as_deref().is_some_and(mt_host::is_uuid));
                    let next_attempt = run.step_runs[idx].attempt.saturating_add(1);
                    let session_id = match stored_session_id {
                        Some(id) if resume => id,
                        _ => mt_host::mint_uuid_v4(),
                    };
                    let tab_id = format!("wfstep_{}_{}_a{}", run.id, spec.id, next_attempt);
                    let feedback = run.step_runs[idx].pending_feedback.take();
                    let prompt = self.build_step_prompt(run, &spec, feedback.as_deref(), resume);

                    let step = &mut run.step_runs[idx];
                    step.attempt = next_attempt;
                    step.status = WorkflowStepStatus::Running;
                    step.active_tab_id = Some(tab_id.clone());
                    step.session_id = Some(session_id.clone());
                    step.waiting_approval = false;
                    step.approval_tool = None;
                    step.error = None;
                    step.started_at = Some(now);
                    step.finished_at = None;
                    step.updated_at = now;
                    step.attempts.push(WorkflowStepAttempt {
                        attempt: next_attempt,
                        tab_id: tab_id.clone(),
                        session_id: session_id.clone(),
                        agent: spec.agent.clone(),
                        provider: spec.provider.clone(),
                        model: spec.model.clone(),
                        effort: spec.effort.clone(),
                        status: WorkflowStepStatus::Running,
                        started_at: now,
                        feedback,
                        ..Default::default()
                    });

                    active_tabs.insert(tab_id.clone(), (run.id.clone(), spec.id.clone()));
                    running_count += 1;

                    plan.directives.push(LaunchDirective {
                        run_id: run.id.clone(),
                        step_id: spec.id,
                        launch: StepSessionLaunch {
                            tab_id,
                            session_id,
                            agent: spec.agent,
                            cwd: run.cwd.clone(),
                            provider: spec.provider,
                            model: spec.model,
                            effort: spec.effort,
                            permission: spec.permission,
                            resume,
                        },
                        prompt,
                        want_worktree: spec.workspace_mode == WorkflowWorkspaceMode::Worktree,
                        existing_worktree: step.worktree.clone(),
                    });
                }
            }
        }

        let prev_status = run.status;
        run.status = compute_run_status(run);
        run.updated_at = now;
        if run.status == WorkflowRunStatus::Completed && prev_status != WorkflowRunStatus::Completed {
            run.finished_at = Some(now);
            plan.attentions.push(attn(
                &run.id, "", "done",
                format!("Workflow completed: {}", run.title),
                format!("All steps finished for {}.", run.project_name),
            ));
        }
        plan
    }

    fn execute_launch_directives(&self, directives: Vec<LaunchDirective>) {
        for mut d in directives {
            if d.want_worktree {
                let wt_res = match d.existing_worktree.as_ref().filter(|wt| !wt.cleaned && Path::new(&wt.path).exists()).cloned() {
                    Some(wt) => Ok(wt),
                    None => worktree::create_step_worktree(
                        &d.launch.cwd, &self.store.worktrees_root(&d.run_id), &d.run_id, &d.step_id,
                    ),
                };

                match wt_res {
                    Ok(wt) => {
                        d.launch.cwd = wt.path.clone();
                        let base_ref = wt.base_branch.as_deref().unwrap_or(&wt.base_commit[..wt.base_commit.len().min(8)]);
                        d.prompt.push_str(&format!(
                            "\n\n## Isolated Git Worktree\nYou are running in an isolated git worktree so your edits will not conflict with parallel agents:\n- Worktree path: `{}`\n- Branch: `{}` (branched from `{base_ref}`)\n- Feel free to edit files and run checks directly here; leave changes committed or cleanly in the worktree for Diff & Merge.",
                            wt.path, wt.branch
                        ));
                        self.mutate_run_and_save(&d.run_id, |run, now| {
                            if let Some(step) = run.step_runs.iter_mut().find(|s| s.step_id == d.step_id) {
                                step.worktree = Some(wt);
                                step.updated_at = now;
                            }
                        });
                        self.emit_changed("worktree_created", None, Some(d.run_id.clone()), Some(d.step_id.clone()));
                    }
                    Err(reason) => {
                        mt_host::log::log(
                            "workflows",
                            &format!("worktree fallback to shared cwd for {}/{}: {reason}", d.run_id, d.step_id),
                            None,
                        );
                        d.prompt.push_str(&format!(
                            "\n\n## Workspace Note\nIsolated git worktree was unavailable ({reason}); running directly in shared workspace `{}`.",
                            d.launch.cwd
                        ));
                    }
                }
            }

            let launch_res = self.host.launch_step_session(&d.launch)
                .and_then(|()| self.host.send_step_prompt(&d.launch.tab_id, &d.launch.agent, &d.prompt));
            if let Err(err) = launch_res {
                self.fail_step_launch(&d.run_id, &d.step_id, &d.launch.tab_id, err);
            }
        }
    }

    fn fail_step_launch(&self, run_id: &str, step_id: &str, tab_id: &str, err: String) {
        let now = now_ms();
        {
            let mut state = self.state.lock_or_recover();
            state.active_tabs.remove(tab_id);
            if let Some(run) = state.runs.iter_mut().find(|r| r.id == run_id) {
                if let Some(step) = run.step_runs.iter_mut().find(|s| s.step_id == step_id) {
                    finalize_step_attempt(step, Some(tab_id), WorkflowStepStatus::Failed, None, Some(err), now);
                }
                run.status = compute_run_status(run);
                run.updated_at = now;
                let _ = self.store.save_run(run);
            }
        }
        self.emit_changed("step_failed", None, Some(run_id.into()), Some(step_id.into()));
    }

    fn build_step_prompt(&self, run: &WorkflowRun, spec: &WorkflowStepSpec, feedback: Option<&str>, resume: bool) -> String {
        let out_dir = self.store.step_artifacts_dir(&run.id, &spec.id).map(|p| normalize_slashes(&p)).unwrap_or_default();
        let brief_path = normalize_slashes(&self.store.brief_path(&run.id));
        let clean_fb = feedback.filter(|s| !s.trim().is_empty());

        let mut parts = Vec::new();
        if resume {
            parts.push(format!("# Workflow Bounce-Back / Follow-up — {} ({})", spec.title, run.title));
            if let Some(fb) = clean_fb { parts.push(format!("## Requested Revisions\n{fb}")); }
        } else {
            parts.push(format!(
                "# Workflow Step: {} (`{}`)\nWorkflow: {} | Project: {} (`{}`)",
                spec.title, spec.id, run.title, run.project_name, run.cwd
            ));
            if let Some(fb) = clean_fb { parts.push(format!("## Revision Feedback (Attempt)\n{fb}")); }
            parts.push(format!("## Task Brief (`{brief_path}`)\n{}", run.brief.trim()));
            if !spec.role_prompt.trim().is_empty() {
                parts.push(format!("## Your Role & Instructions\n{}", spec.role_prompt.trim()));
            }
        }

        let art_lines: Vec<String> = spec.input_artifacts.iter().filter_map(|entry| {
            let (src, name) = entry.split_once(':')?;
            let (src, name) = (src.trim(), name.trim());
            if let Ok(file) = self.store.read_artifact(&run.id, src, name) {
                Some(if file.content.len() <= MAX_INLINE_ARTIFACT_BYTES {
                    format!("### `{entry}` (`{}`)\n{}\n", file.path, file.content.trim())
                } else {
                    format!("- `{entry}` -> read from `{}` ({} bytes)", file.path, file.content.len())
                })
            } else {
                let path = self.store.artifact_path(&run.id, src, name).ok()?;
                Some(format!("- `{entry}` -> expected at `{}` (not written yet)", normalize_slashes(&path)))
            }
        }).collect();
        if !art_lines.is_empty() {
            parts.push(format!("## Upstream Artifacts\n{}", art_lines.join("\n")));
        }

        let wt_lines: Vec<String> = run.step_runs.iter().filter(|sr| sr.step_id != spec.id).filter_map(|sr| {
            let wt = sr.worktree.as_ref().filter(|w| !w.cleaned)?;
            let tag = if wt.merged { "merged" } else { "unmerged" };
            Some(format!(
                "- `{}`: branch `{}` ({tag}) at `{}` (base `{}`)",
                sr.step_id, wt.branch, wt.path, &wt.base_commit[..wt.base_commit.len().min(8)]
            ))
        }).collect();
        if !wt_lines.is_empty() {
            parts.push(format!(
                "## Upstream Step Worktrees\nParallel implementation branches available for diff inspection:\n{}",
                wt_lines.join("\n")
            ));
        }

        if spec.output_artifacts.is_empty() {
            parts.push(format!("## Artifacts Directory\nYou may write any handoff notes into `{out_dir}`."));
        } else {
            let files: Vec<String> = spec.output_artifacts.iter().map(|n| format!("- `{out_dir}/{n}`")).collect();
            parts.push(format!("## Required Output Artifacts\nWrite your handoff files into `{out_dir}`:\n{}", files.join("\n")));
        }
        parts.join("\n\n")
    }

    fn with_active_step<R>(
        &self,
        tab_id: &str,
        f: impl FnOnce(&WorkflowRun, &mut WorkflowStepRun, u64) -> Option<R>,
    ) -> Option<(String, String, R)> {
        let mut state = self.state.lock_or_recover();
        let (run_id, step_id) = state.active_tabs.get(tab_id)?.clone();
        let run = state.runs.iter_mut().find(|r| r.id == run_id)?;
        let step_idx = run.step_runs.iter().position(|s| s.step_id == step_id)?;
        let now = now_ms();
        let mut step = std::mem::take(&mut run.step_runs[step_idx]);
        let res = f(run, &mut step, now);
        run.step_runs[step_idx] = step;
        res.map(|v| (run_id, step_id, v))
    }

    fn complete_active_step(
        &self,
        tab_id: &str,
        status: WorkflowStepStatus,
        summary: Option<String>,
        error: Option<String>,
        check_review_verdict: bool,
        stop_reason: &str,
    ) {
        let now = now_ms();
        let outcome = {
            let mut state = self.state.lock_or_recover();
            let Some((run_id, step_id)) = state.active_tabs.remove(tab_id) else { return; };
            let RunState { runs, active_tabs } = &mut *state;
            let Some(run) = runs.iter_mut().find(|r| r.id == run_id) else { return; };

            let produced = self.store.list_step_artifact_names(&run_id, &step_id);
            if let Some(step) = run.step_runs.iter_mut().find(|s| s.step_id == step_id) {
                step.artifacts = produced;
                finalize_step_attempt(step, Some(tab_id), status, summary, error, now);
            }

            let mut stop_tabs = Vec::new();
            if check_review_verdict && status == WorkflowStepStatus::Completed {
                if let Some(review_cfg) = run.steps_spec.iter().find(|s| s.id == step_id).and_then(|s| s.review_config.clone()) {
                    if let Some(verdict) = parse_review_verdict_from_store(&self.store, &run_id, &step_id) {
                        stop_tabs = apply_review_verdict(run, &step_id, &review_cfg, verdict, active_tabs, now);
                    }
                }
            }

            let mut plan = self.advance_run_locked(run, active_tabs, now);
            plan.stop_tabs = stop_tabs;
            let _ = self.store.save_run(run);
            (run_id, step_id, status == WorkflowStepStatus::Completed, plan)
        };

        let (run_id, step_id, ok, plan) = outcome;
        self.apply_dispatch(plan, stop_reason);
        self.emit_changed(if ok { "step_completed" } else { "step_failed" }, None, Some(run_id), Some(step_id));
    }
}

impl StepSessionObserver for WorkflowEngine {
    fn on_step_activity(&self, tab_id: &str, usage: Option<HostStepUsage>, total_cost_usd: Option<f64>) {
        if usage.is_none() && total_cost_usd.is_none() { return; }
        if let Some((run_id, step_id, ())) = self.with_active_step(tab_id, |_, step, now| {
            if let Some(u) = usage {
                step.usage.input_tokens = step.usage.input_tokens.saturating_add(u.input_tokens);
                step.usage.output_tokens = step.usage.output_tokens.saturating_add(u.output_tokens);
                step.usage.cache_read_tokens = step.usage.cache_read_tokens.saturating_add(u.cache_read_tokens);
                step.usage.cache_write_tokens = step.usage.cache_write_tokens.saturating_add(u.cache_write_tokens);
                step.usage.total_tokens = step.usage.total_tokens.saturating_add(u.total_tokens);
                if let Some(last) = step.attempts.last_mut() { last.usage = step.usage.clone(); }
            }
            if let Some(cost) = total_cost_usd {
                step.usage.cost_usd = Some(cost);
                if let Some(last) = step.attempts.last_mut() { last.usage.cost_usd = Some(cost); }
            }
            step.updated_at = now;
            Some(())
        }) {
            self.emit_changed("step_activity", None, Some(run_id), Some(step_id));
        }
    }

    fn on_step_approval_changed(&self, tab_id: &str, waiting: bool, tool: Option<String>) {
        if let Some((run_id, step_id, attention)) = self.with_active_step(tab_id, |run, step, now| {
            if step.waiting_approval == waiting && step.approval_tool == tool { return None; }
            step.waiting_approval = waiting;
            step.approval_tool = tool;
            step.updated_at = now;
            Some(waiting.then(|| attn(
                &run.id, &step.step_id, "needs-input",
                format!("Workflow step needs approval: {}", run.title),
                format!("Step '{}' is waiting for tool approval.", step.step_id),
            )))
        }) {
            self.emit_changed("step_approval", None, Some(run_id), Some(step_id));
            if let Some(a) = attention { self.emit_attention(&a); }
        }
    }

    fn on_step_turn_end(&self, tab_id: &str, final_text: &str, is_error: bool, hit_limit: bool) {
        let summary = truncate_chars(final_text.trim(), MAX_SUMMARY_CHARS);
        let (status, out_summary, error) = if is_error || hit_limit {
            let msg = if hit_limit {
                "Provider usage/rate limit reached".into()
            } else if !summary.is_empty() {
                summary
            } else {
                "Step ended with an error".into()
            };
            (WorkflowStepStatus::Failed, None, Some(msg))
        } else {
            (WorkflowStepStatus::Completed, (!summary.is_empty()).then_some(summary), None)
        };
        self.complete_active_step(tab_id, status, out_summary, error, true, "auto-bounce");
    }

    fn on_step_exit(&self, tab_id: &str, code: Option<i32>, stderr_tail: &str, reason: &str, last_text: &str) {
        let (status, summary, error) = if code == Some(0) && reason == "self" {
            let text = truncate_chars(last_text.trim(), MAX_SUMMARY_CHARS);
            (WorkflowStepStatus::Completed, (!text.is_empty()).then_some(text), None)
        } else {
            let msg = if !stderr_tail.trim().is_empty() {
                format!("Process exited ({reason}, code={code:?}): {stderr_tail}")
            } else {
                format!("Process exited unexpectedly ({reason}, code={code:?})")
            };
            (WorkflowStepStatus::Failed, None, Some(msg))
        };
        self.complete_active_step(tab_id, status, summary, error, false, "step-exit");
    }
}

fn clean_opt(s: Option<String>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn attn(run_id: &str, step_id: &str, kind: &str, title: String, body: String) -> WorkflowAttentionEvent {
    WorkflowAttentionEvent { run_id: run_id.into(), step_id: step_id.into(), kind: kind.into(), title, body }
}

fn complete_human_step(step: &mut WorkflowStepRun, note: Option<String>, now: u64) {
    step.status = WorkflowStepStatus::Completed;
    step.gate_approved = Some(true);
    step.gate_note = note;
    step.finished_at = Some(now);
    step.updated_at = now;
}

fn finalize_step_attempt(
    step: &mut WorkflowStepRun,
    expected_tab_id: Option<&str>,
    status: WorkflowStepStatus,
    summary: Option<String>,
    error: Option<String>,
    now: u64,
) {
    step.status = status;
    step.active_tab_id = None;
    step.waiting_approval = false;
    step.approval_tool = None;
    step.finished_at = Some(now);
    step.updated_at = now;
    if let Some(s) = summary { step.summary = Some(s); }
    if let Some(e) = error { step.error = Some(e); }
    if let Some(last) = step.attempts.last_mut() {
        let matches = expected_tab_id.map_or(last.status == WorkflowStepStatus::Running, |id| last.tab_id == id);
        if matches {
            last.status = status;
            last.finished_at = Some(now);
            last.summary = step.summary.clone();
            last.error = step.error.clone();
        }
    }
}

fn apply_review_verdict(
    run: &mut WorkflowRun,
    step_id: &str,
    review_cfg: &WorkflowReviewConfig,
    verdict: WorkflowReviewVerdict,
    active_tabs: &mut HashMap<String, (String, String)>,
    now: u64,
) -> Vec<String> {
    let Some(idx) = run.step_runs.iter().position(|s| s.step_id == step_id) else { return Vec::new(); };
    run.step_runs[idx].review_verdict = Some(verdict.clone());
    if !verdict.decision.eq_ignore_ascii_case("reject") || review_cfg.mode != WorkflowBounceMode::Auto {
        return Vec::new();
    }
    let valid_targets: Vec<(String, String)> = verdict.bounce_to.into_iter()
        .filter(|b| review_cfg.bounce_targets.contains(&b.step_id))
        .map(|b| (b.step_id, b.reason))
        .collect();
    if valid_targets.is_empty() || run.step_runs[idx].bounce_count >= review_cfg.max_bounces {
        return Vec::new();
    }
    run.step_runs[idx].bounce_count = run.step_runs[idx].bounce_count.saturating_add(1);
    let ids: Vec<String> = valid_targets.iter().map(|(id, _)| id.clone()).collect();
    let combined_reason = valid_targets.iter()
        .map(|(id, r)| if r.trim().is_empty() { format!("- {id}: {}", verdict.summary) } else { format!("- {id}: {r}") })
        .collect::<Vec<_>>()
        .join("\n");
    reset_steps_for_bounce(run, &ids, &combined_reason, true, active_tabs, now).unwrap_or_default()
}

fn find_run<'a>(runs: &'a [WorkflowRun], id: &str) -> Result<&'a WorkflowRun, String> {
    runs.iter().find(|r| r.id == id).ok_or_else(|| format!("Workflow run '{id}' not found"))
}
fn find_run_mut<'a>(runs: &'a mut [WorkflowRun], id: &str) -> Result<&'a mut WorkflowRun, String> {
    runs.iter_mut().find(|r| r.id == id).ok_or_else(|| format!("Workflow run '{id}' not found"))
}
fn find_spec<'a>(run: &'a WorkflowRun, id: &str) -> Result<&'a WorkflowStepSpec, String> {
    run.steps_spec.iter().find(|s| s.id == id).ok_or_else(|| format!("Step '{id}' not found in run '{}'", run.id))
}
fn find_step<'a>(run: &'a WorkflowRun, id: &str) -> Result<&'a WorkflowStepRun, String> {
    run.step_runs.iter().find(|s| s.step_id == id).ok_or_else(|| format!("Step '{id}' not found"))
}
fn find_step_mut<'a>(run: &'a mut WorkflowRun, id: &str) -> Result<&'a mut WorkflowStepRun, String> {
    run.step_runs.iter_mut().find(|s| s.step_id == id).ok_or_else(|| format!("Step '{id}' not found"))
}
fn find_step_idx(run: &WorkflowRun, id: &str) -> Result<usize, String> {
    run.step_runs.iter().position(|s| s.step_id == id).ok_or_else(|| format!("Step run '{id}' not found"))
}

fn validate_signoff_ready(run: &WorkflowRun, step_id: &str) -> Result<(), String> {
    if find_spec(run, step_id)?.kind != WorkflowStepKind::Signoff {
        return Err(format!("Step '{step_id}' is not a sign-off step"));
    }
    if find_step(run, step_id)?.status != WorkflowStepStatus::WaitingSignoff {
        return Err(format!("Step '{step_id}' is not waiting for sign-off"));
    }
    Ok(())
}

/// Reset `target_step_ids` and all transitive downstream dependents to `Pending` while leaving
/// unrelated completed branches untouched. Returns any active `tab_id`s that must be stopped.
fn reset_steps_for_bounce(
    run: &mut WorkflowRun,
    target_step_ids: &[String],
    feedback: &str,
    resume_existing: bool,
    active_tabs: &mut HashMap<String, (String, String)>,
    now: u64,
) -> Result<Vec<String>, String> {
    let valid_ids: HashSet<&str> = run.steps_spec.iter().map(|s| s.id.as_str()).collect();
    for id in target_step_ids {
        if !valid_ids.contains(id.as_str()) {
            return Err(format!("Unknown step id '{id}' in run '{}'", run.id));
        }
    }

    let mut children_map: HashMap<&str, Vec<&str>> = HashMap::new();
    for spec in &run.steps_spec {
        for dep in &spec.deps {
            children_map.entry(dep.as_str()).or_default().push(spec.id.as_str());
        }
    }

    let target_set: HashSet<&str> = target_step_ids.iter().map(String::as_str).collect();
    let mut affected: HashSet<&str> = HashSet::new();
    let mut queue: VecDeque<&str> = target_step_ids.iter().map(String::as_str).collect();
    while let Some(cur) = queue.pop_front() {
        if !affected.insert(cur) { continue; }
        for &child in children_map.get(cur).into_iter().flatten() {
            if !affected.contains(child) { queue.push_back(child); }
        }
    }

    let mut stop_tabs = Vec::new();
    for step in &mut run.step_runs {
        if !affected.contains(step.step_id.as_str()) { continue; }
        if let Some(tab) = step.active_tab_id.take() {
            active_tabs.remove(&tab);
            stop_tabs.push(tab);
        }
        step.status = WorkflowStepStatus::Pending;
        step.waiting_approval = false;
        step.approval_tool = None;
        step.error = None;
        step.finished_at = None;
        step.gate_approved = None;
        step.review_verdict = None;
        step.updated_at = now;
        if target_set.contains(step.step_id.as_str()) {
            if !feedback.trim().is_empty() { step.pending_feedback = Some(feedback.to_string()); }
            if !resume_existing { step.session_id = None; }
        } else {
            step.pending_feedback = None;
        }
    }

    run.status = WorkflowRunStatus::Running;
    run.finished_at = None;
    run.updated_at = now;
    Ok(stop_tabs)
}

fn compute_run_status(run: &WorkflowRun) -> WorkflowRunStatus {
    if run.status == WorkflowRunStatus::Cancelled { return WorkflowRunStatus::Cancelled; }
    let has = |st| run.step_runs.iter().any(|s| s.status == st);
    if has(WorkflowStepStatus::Running) { WorkflowRunStatus::Running }
    else if has(WorkflowStepStatus::WaitingGate) { WorkflowRunStatus::WaitingGate }
    else if has(WorkflowStepStatus::WaitingSignoff) { WorkflowRunStatus::WaitingSignoff }
    else if has(WorkflowStepStatus::Interrupted) { WorkflowRunStatus::Interrupted }
    else if has(WorkflowStepStatus::Failed) { WorkflowRunStatus::Failed }
    else if run.step_runs.iter().all(|s| s.status.is_terminal_ok()) { WorkflowRunStatus::Completed }
    else if has(WorkflowStepStatus::Cancelled) { WorkflowRunStatus::Cancelled }
    else { WorkflowRunStatus::Running }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars { return text.to_string(); }
    format!("{}…", text.chars().take(max_chars).collect::<String>())
}

fn parse_review_verdict_from_store(store: &WorkflowStore, run_id: &str, step_id: &str) -> Option<WorkflowReviewVerdict> {
    let content = store.read_artifact(run_id, step_id, "verdict.json").ok()?;
    let trimmed = content.content.trim();
    if let Ok(v) = serde_json::from_str::<WorkflowReviewVerdict>(trimmed) { return Some(v); }
    let unfenced = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)?;
    serde_json::from_str::<WorkflowReviewVerdict>(unfenced).ok()
}
