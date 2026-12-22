//! Label formatters, action gating predicates and run/step/artifact/worktree action builders.

use mt_plugin_workflows::types::{
    WorkflowBounceMode, WorkflowReviewConfig, WorkflowReviewVerdict, WorkflowRun,
    WorkflowStepKind, WorkflowStepRun, WorkflowStepSpec, WorkflowStepStatus, WorkflowStepWorktree,
    WorkflowWorkspaceMode,
};

use crate::actions::WorkflowsAction;
use crate::model::{
    compute_run_totals, format_cost_usd, format_tokens_compact, is_run_active, run_status_label,
};

use super::{non_empty, InspectorTab, WorkflowsUiState};

// ------------------------------------------------------------------ Labels

pub fn step_kind_label(kind: WorkflowStepKind) -> &'static str {
    match kind {
        WorkflowStepKind::Agent => "agent",
        WorkflowStepKind::Gate => "gate",
        WorkflowStepKind::Signoff => "signoff",
    }
}

pub fn workspace_mode_label(mode: WorkflowWorkspaceMode) -> &'static str {
    match mode {
        WorkflowWorkspaceMode::Shared => "shared (project workspace)",
        WorkflowWorkspaceMode::Worktree => "worktree (isolated git branch)",
        WorkflowWorkspaceMode::ReadonlyArtifacts => "readonly_artifacts (read-only)",
    }
}

pub fn workspace_mode_short_label(mode: WorkflowWorkspaceMode) -> &'static str {
    match mode {
        WorkflowWorkspaceMode::Shared => "shared",
        WorkflowWorkspaceMode::Worktree => "worktree",
        WorkflowWorkspaceMode::ReadonlyArtifacts => "readonly_artifacts",
    }
}

pub fn bounce_mode_short_label(mode: WorkflowBounceMode) -> &'static str {
    match mode {
        WorkflowBounceMode::Manual => "manual",
        WorkflowBounceMode::Auto => "auto",
    }
}

pub fn bounce_mode_label(config: Option<&WorkflowReviewConfig>) -> String {
    match config {
        None => "none".into(),
        Some(c) => format!("{} (max {} bounces)", bounce_mode_short_label(c.mode), c.max_bounces),
    }
}

pub fn review_rule_line(step: &WorkflowStepSpec) -> String {
    match &step.review_config {
        None => "Review bounce: none".into(),
        Some(c) => {
            let targets = if c.bounce_targets.is_empty() { "no targets".into() } else { c.bounce_targets.join(", ") };
            format!("Review bounce: {} · max {} · targets: {targets}", bounce_mode_short_label(c.mode), c.max_bounces)
        }
    }
}

pub fn review_verdict_is_reject(verdict: &WorkflowReviewVerdict) -> bool {
    verdict.decision.eq_ignore_ascii_case("reject")
}

pub fn review_verdict_label(verdict: &WorkflowReviewVerdict) -> String {
    if review_verdict_is_reject(verdict) { "REVIEW REJECTED".into() } else { format!("REVIEW {}", verdict.decision.to_uppercase()) }
}

pub fn worktree_state_label(wt: &WorkflowStepWorktree) -> &'static str {
    if wt.cleaned { "cleaned" } else if wt.merged { "merged" } else { "active" }
}

pub fn run_aggregate_line(run: &WorkflowRun) -> String {
    let t = compute_run_totals(run);
    format!(
        "{}/{} steps · {} tok · {}",
        t.completed_steps,
        t.total_steps,
        format_tokens_compact(t.total_tokens),
        format_cost_usd((t.cost_usd > 0.0).then_some(t.cost_usd))
    )
}

pub fn run_row_meta(run: &WorkflowRun) -> String {
    format!("{} · {}", run.project_name, run_status_label(run.status))
}

/// Human-friendly age for the run list (clock skew clamps to "just now").
pub fn format_relative_time(updated_at_ms: u64, now_ms: u64) -> String {
    if updated_at_ms == 0 { return "unknown time".into(); }
    let d = now_ms.saturating_sub(updated_at_ms);
    if d < 60_000 { "just now".into() }
    else if d < 3_600_000 { format!("{}m ago", d / 60_000) }
    else if d < 86_400_000 { format!("{}h ago", d / 3_600_000) }
    else { format!("{}d ago", d / 86_400_000) }
}

// ------------------------------------------------------------------ Gating

pub fn can_cancel_run(run: &WorkflowRun) -> bool { is_run_active(run.status) }
pub fn can_delete_run(run: &WorkflowRun) -> bool { !is_run_active(run.status) }
pub fn can_stop_step(spec: &WorkflowStepSpec, sr: &WorkflowStepRun) -> bool {
    spec.kind == WorkflowStepKind::Agent && sr.status == WorkflowStepStatus::Running
}

pub fn can_retry_step(spec: &WorkflowStepSpec, sr: &WorkflowStepRun) -> bool {
    spec.kind == WorkflowStepKind::Agent
        && matches!(sr.status, WorkflowStepStatus::Failed | WorkflowStepStatus::Interrupted | WorkflowStepStatus::Cancelled)
}

pub fn can_bounce_step(spec: &WorkflowStepSpec, sr: &WorkflowStepRun) -> bool {
    spec.kind == WorkflowStepKind::Agent
        && matches!(sr.status, WorkflowStepStatus::Completed | WorkflowStepStatus::Failed | WorkflowStepStatus::Interrupted)
}

pub fn can_decide_gate(spec: &WorkflowStepSpec, sr: &WorkflowStepRun) -> bool {
    spec.kind == WorkflowStepKind::Gate && sr.status == WorkflowStepStatus::WaitingGate
}

/// A gate with no upstream deps cannot be rejected from the UI.
pub fn can_reject_gate(spec: &WorkflowStepSpec, sr: &WorkflowStepRun) -> bool {
    can_decide_gate(spec, sr) && !spec.deps.is_empty()
}

pub fn gate_skip_candidates(run: &WorkflowRun, gate_id: &str) -> Vec<WorkflowStepSpec> {
    run.steps_spec
        .iter()
        .filter(|s| s.kind == WorkflowStepKind::Agent && s.deps.iter().any(|d| d == gate_id))
        .cloned()
        .collect()
}

pub fn can_signoff(spec: &WorkflowStepSpec, sr: &WorkflowStepRun) -> bool {
    spec.kind == WorkflowStepKind::Signoff && sr.status == WorkflowStepStatus::WaitingSignoff
}

pub fn find_latest_review_verdict(run: &WorkflowRun) -> Option<&WorkflowStepRun> {
    run.step_runs.iter().rev().find(|sr| sr.review_verdict.is_some())
}

pub fn can_apply_review_bounce(run: &WorkflowRun, signoff: &WorkflowStepRun) -> bool {
    if signoff.status != WorkflowStepStatus::WaitingSignoff { return false; }
    let Some(v) = find_latest_review_verdict(run).and_then(|r| r.review_verdict.as_ref()) else { return false };
    review_verdict_is_reject(v)
        && !v.bounce_to.is_empty()
        && v.bounce_to.iter().all(|t| run.steps_spec.iter().any(|s| s.id == t.step_id))
}

pub fn review_bounce_action(run: &WorkflowRun) -> Option<WorkflowsAction> {
    let v = find_latest_review_verdict(run)?.review_verdict.as_ref()?;
    if !review_verdict_is_reject(v) || v.bounce_to.is_empty() { return None; }
    let target_step_ids = v.bounce_to.iter().map(|t| t.step_id.clone()).collect();
    let lines: Vec<String> = v.bounce_to.iter().map(|t| {
        let r = if t.reason.trim().is_empty() { v.summary.trim() } else { t.reason.trim() };
        format!("- {}: {r}", t.step_id)
    }).collect();
    let reason = if lines.is_empty() { "Reviewer requested revisions.".into() } else { lines.join("\n") };
    Some(WorkflowsAction::BounceSteps { run_id: run.id.clone(), target_step_ids, reason, resume_existing: true })
}

pub fn worktree_step_pairs(run: &WorkflowRun) -> Vec<(WorkflowStepSpec, WorkflowStepRun)> {
    run.step_runs.iter().filter(|sr| sr.worktree.is_some()).filter_map(|sr| {
        Some((run.steps_spec.iter().find(|s| s.id == sr.step_id)?.clone(), sr.clone()))
    }).collect()
}

pub fn unmerged_worktree_steps(run: &WorkflowRun) -> Vec<(WorkflowStepSpec, WorkflowStepRun)> {
    worktree_step_pairs(run)
        .into_iter()
        .filter(|(_, sr)| sr.worktree.as_ref().is_some_and(|wt| !wt.merged && !wt.cleaned))
        .collect()
}

pub fn can_worktree_diff(sr: &WorkflowStepRun) -> bool { sr.worktree.as_ref().is_some_and(|wt| !wt.cleaned) }
pub fn can_worktree_merge(sr: &WorkflowStepRun) -> bool {
    sr.status != WorkflowStepStatus::Running && sr.worktree.as_ref().is_some_and(|wt| !wt.cleaned && !wt.merged)
}
pub fn can_worktree_clean(sr: &WorkflowStepRun) -> bool {
    sr.status != WorkflowStepStatus::Running && sr.worktree.as_ref().is_some_and(|wt| !wt.cleaned && wt.merged)
}
pub fn can_worktree_force_clean(sr: &WorkflowStepRun) -> bool { can_worktree_merge(sr) }
pub fn can_merge_all(run: &WorkflowRun) -> bool { run.step_runs.iter().any(can_worktree_merge) }
pub fn can_clean_merged_worktrees(run: &WorkflowRun) -> bool { run.step_runs.iter().any(can_worktree_clean) }
pub fn worktree_busy_any(run: &WorkflowRun) -> bool {
    run.step_runs.iter().any(|sr| sr.status == WorkflowStepStatus::Running && sr.worktree.is_some())
}

// ------------------------------------------------ Action builders on state

impl WorkflowsUiState {
    pub fn cancel_run_action(&self) -> Option<WorkflowsAction> {
        let r = self.selected_run()?;
        can_cancel_run(r).then(|| WorkflowsAction::CancelRun { run_id: r.id.clone() })
    }

    pub fn delete_run_action(&self) -> Option<WorkflowsAction> {
        let r = self.selected_run()?;
        can_delete_run(r).then(|| WorkflowsAction::DeleteRun { run_id: r.id.clone() })
    }

    pub fn stop_step_action(&self) -> Option<WorkflowsAction> {
        let (r, s, sr) = self.selected_run_step()?;
        can_stop_step(s, sr).then(|| WorkflowsAction::StopStep { run_id: r.id.clone(), step_id: s.id.clone() })
    }

    pub fn retry_step_action(&self) -> Option<WorkflowsAction> {
        let (r, s, sr) = self.selected_run_step()?;
        can_retry_step(s, sr).then(|| WorkflowsAction::RetryStep {
            run_id: r.id.clone(), step_id: s.id.clone(), resume_existing: true, feedback: None,
        })
    }

    pub fn bounce_action(&self) -> Option<WorkflowsAction> {
        let (r, s, sr) = self.selected_run_step()?;
        can_bounce_step(s, sr).then(|| WorkflowsAction::BounceSteps {
            run_id: r.id.clone(),
            target_step_ids: vec![s.id.clone()],
            reason: self.bounce_reason.trim().into(),
            resume_existing: self.bounce_resume_existing,
        })
    }

    pub fn gate_approve_action(&self) -> Option<WorkflowsAction> {
        let (r, s, sr) = self.selected_run_step()?;
        if !can_decide_gate(s, sr) { return None; }
        let cands = gate_skip_candidates(r, &s.id);
        let skip_step_ids = if cands.len() > 1 {
            cands.iter().filter(|c| self.gate_skips.contains(&c.id)).map(|c| c.id.clone()).collect()
        } else {
            Vec::new()
        };
        Some(WorkflowsAction::GateDecide {
            run_id: r.id.clone(), step_id: s.id.clone(), approved: true,
            note: non_empty(&self.gate_note), skip_step_ids, bounce_to_step_ids: Vec::new(),
        })
    }

    pub fn gate_reject_action(&self) -> Option<WorkflowsAction> {
        let (r, s, sr) = self.selected_run_step()?;
        if !can_reject_gate(s, sr) { return None; }
        Some(WorkflowsAction::GateDecide {
            run_id: r.id.clone(), step_id: s.id.clone(), approved: false,
            note: Some(non_empty(&self.gate_note).unwrap_or_else(|| "Please revise the plan and contract.".into())),
            skip_step_ids: Vec::new(), bounce_to_step_ids: s.deps.clone(),
        })
    }

    pub fn toggle_gate_skip(&mut self, step_id: &str) {
        if let Some(pos) = self.gate_skips.iter().position(|id| id == step_id) {
            self.gate_skips.remove(pos);
        } else {
            self.gate_skips.push(step_id.into());
        }
    }

    pub fn signoff_action(&self, merge_worktrees: bool) -> Option<WorkflowsAction> {
        let (r, s, sr) = self.selected_run_step()?;
        can_signoff(s, sr).then(|| WorkflowsAction::SignoffComplete {
            run_id: r.id.clone(), step_id: s.id.clone(), note: non_empty(&self.signoff_note), merge_worktrees,
        })
    }

    pub fn signoff_bounce_action(&self) -> Option<WorkflowsAction> {
        let (r, s, sr) = self.selected_run_step()?;
        if !can_signoff(s, sr) { return None; }
        let target = self.signoff_bounce_target.clone()
            .or_else(|| r.steps_spec.iter().find(|x| x.kind == WorkflowStepKind::Agent).map(|x| x.id.clone()))?;
        Some(WorkflowsAction::BounceSteps {
            run_id: r.id.clone(), target_step_ids: vec![target],
            reason: non_empty(&self.signoff_note).unwrap_or_else(|| "Needs changes before sign-off.".into()),
            resume_existing: true,
        })
    }

    pub fn apply_review_bounce_action(&self) -> Option<WorkflowsAction> {
        let (r, s, sr) = self.selected_run_step()?;
        (s.kind == WorkflowStepKind::Signoff && can_apply_review_bounce(r, sr)).then(|| review_bounce_action(r)).flatten()
    }

    pub fn artifact_key(step_id: &str, name: &str) -> String { crate::model::artifact_key(step_id, name) }

    pub fn split_artifact_key(key: &str) -> Option<(&str, &str)> {
        let (step, name) = key.split_once('/')?;
        (!step.is_empty() && !name.is_empty()).then_some((step, name))
    }

    pub fn list_artifacts_action(&self) -> Option<WorkflowsAction> {
        Some(WorkflowsAction::ListArtifacts { run_id: self.selected_run()?.id.clone() })
    }

    pub fn read_artifact_action(&self, step_id: &str, name: &str) -> Option<WorkflowsAction> {
        Some(WorkflowsAction::ReadArtifact { run_id: self.selected_run()?.id.clone(), step_id: step_id.into(), name: name.into() })
    }

    pub fn save_artifact_action(&self) -> Option<WorkflowsAction> {
        let (run_id, step_id, name) = self.selected_artifact_parts()?;
        Some(WorkflowsAction::WriteArtifact { run_id, step_id, name, content: self.artifact_draft.clone() })
    }

    pub fn delete_artifact_action(&self) -> Option<WorkflowsAction> {
        let (run_id, step_id, name) = self.selected_artifact_parts()?;
        Some(WorkflowsAction::DeleteArtifact { run_id, step_id, name })
    }

    pub fn select_inspector_tab(&mut self, tab: InspectorTab) -> Vec<WorkflowsAction> {
        self.inspector_tab = tab;
        match tab {
            InspectorTab::Artifacts => self.list_artifacts_action().into_iter().collect(),
            InspectorTab::Worktree => self.worktree_diff_action().into_iter().collect(),
            InspectorTab::Step => Vec::new(),
        }
    }

    pub fn worktree_diff_action(&self) -> Option<WorkflowsAction> {
        let (r, s, sr) = self.selected_run_step()?;
        can_worktree_diff(sr).then(|| WorkflowsAction::WorktreeDiff { run_id: r.id.clone(), step_id: s.id.clone() })
    }

    pub fn worktree_merge_action(&self) -> Option<WorkflowsAction> {
        let (r, s, sr) = self.selected_run_step()?;
        can_worktree_merge(sr).then(|| WorkflowsAction::WorktreeMerge { run_id: r.id.clone(), step_id: s.id.clone() })
    }

    pub fn worktree_clean_action(&self, force: bool) -> Option<WorkflowsAction> {
        let (r, s, sr) = self.selected_run_step()?;
        let ok = if force { can_worktree_force_clean(sr) || can_worktree_clean(sr) } else { can_worktree_clean(sr) };
        ok.then(|| WorkflowsAction::WorktreeClean { run_id: r.id.clone(), step_id: s.id.clone(), force })
    }

    pub fn worktree_merge_all_action(&self) -> Option<WorkflowsAction> {
        let r = self.selected_run()?;
        can_merge_all(r).then(|| WorkflowsAction::WorktreeMergeAll { run_id: r.id.clone() })
    }

    pub fn worktree_clean_run_action(&self, force: bool) -> Option<WorkflowsAction> {
        let r = self.selected_run()?;
        let ok = if force {
            r.step_runs.iter().any(|sr| sr.status != WorkflowStepStatus::Running && sr.worktree.as_ref().is_some_and(|wt| !wt.cleaned))
        } else {
            can_clean_merged_worktrees(r)
        };
        ok.then(|| WorkflowsAction::WorktreeCleanRun { run_id: r.id.clone(), force })
    }
}
