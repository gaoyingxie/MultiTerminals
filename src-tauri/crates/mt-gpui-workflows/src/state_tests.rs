//! Unit tests for `crate::state` (extracted from `state.rs` to keep the
//! production state module compact while preserving 100% of assertions).

use mt_host::host_spi::HostProjectSummary;
use mt_plugin_workflows::templates::validate_template;
use mt_plugin_workflows::types::{
    WorkflowBounceMode, WorkflowReviewConfig, WorkflowReviewVerdict, WorkflowRun,
    WorkflowRunStatus, WorkflowSnapshot, WorkflowStepKind, WorkflowStepOverride, WorkflowStepRun,
    WorkflowStepSpec, WorkflowStepStatus, WorkflowStepWorktree, WorkflowTemplate,
    WorkflowWorkspaceMode,
};
use serde_json::{json, Map};
use crate::actions::{ActionData, ActionOutcome, WorkflowsAction};
use crate::events::{WorkflowsHostUpdate, WorkflowsViewEvent};
use crate::state::*;

/// Build a minimal run fixture for unit tests (mirrors the JSON the plugin stores).
pub(crate) fn test_run(status: WorkflowRunStatus) -> WorkflowRun {
    serde_json::from_value(json!({
        "id": "wfr_test",
        "templateId": "tpl_1",
        "templateName": "Feature",
        "title": "Run Test",
        "projectId": "p1",
        "projectName": "App",
        "cwd": "/app",
        "brief": "Do it",
        "status": status,
        "stepsSpec": [
            { "id": "planner", "title": "Planner", "kind": "agent", "agent": "pi",
              "workspaceMode": "shared", "outputArtifacts": ["plan.md"] },
            { "id": "gate", "title": "Gate", "kind": "gate", "deps": ["planner"] },
            { "id": "signoff", "title": "Sign-off", "kind": "signoff", "deps": ["gate"] }
        ],
        "stepRuns": [
            { "stepId": "planner", "status": "completed", "attempt": 1,
              "usage": { "totalTokens": 1200, "costUsd": 0.03 }, "artifacts": ["plan.md"] },
            { "stepId": "gate", "status": "waiting_gate", "attempt": 0 },
            { "stepId": "signoff", "status": "pending", "attempt": 0 }
        ],
        "runDir": "/tmp/run",
        "createdAt": 10,
        "updatedAt": 20
    }))
    .expect("test run fixture")
}

mod tests {
    use super::*;
    use mt_plugin_workflows::types::{
        WorkflowArtifactContent, WorkflowArtifactEntry, WorkflowReviewBounceTarget,
        WorkflowStepUsage, WorkflowWorktreeDiff, WorkflowWorktreeMergeResult,
    };

    fn project() -> HostProjectSummary {
        HostProjectSummary {
            id: "p1".into(),
            name: "App".into(),
            path: "C:/work/app".into(),
        }
    }

    fn step_run_with_worktree(
        step_id: &str,
        status: WorkflowStepStatus,
        merged: bool,
        cleaned: bool,
    ) -> WorkflowStepRun {
        let mut sr = test_run(WorkflowRunStatus::Running)
            .step_runs
            .into_iter()
            .next()
            .unwrap();
        sr.step_id = step_id.into();
        sr.status = status;
        sr.worktree = Some(WorkflowStepWorktree {
            repo_root: "C:/repo".into(),
            path: "C:/repo/.wt".into(),
            branch: "wt/branch".into(),
            base_branch: Some("main".into()),
            base_commit: "abc".into(),
            merged,
            cleaned,
        });
        sr
    }

    #[test]
    fn split_csv_trims_and_drops_empties() {
        assert_eq!(split_csv(" a, b ,, c "), vec!["a", "b", "c"]);
        assert!(split_csv(" , ").is_empty());
    }

    #[test]
    fn parse_max_bounces_clamps_range() {
        assert_eq!(parse_max_bounces("3"), 3);
        assert_eq!(parse_max_bounces("0"), 1);
        assert_eq!(parse_max_bounces("99"), 10);
        assert_eq!(parse_max_bounces("abc"), 1);
        assert_eq!(parse_max_bounces("  "), 1);
    }

    #[test]
    fn labels_cover_modes_kinds_and_review_rules() {
        assert_eq!(step_kind_label(WorkflowStepKind::Agent), "agent");
        assert_eq!(step_kind_label(WorkflowStepKind::Gate), "gate");
        assert_eq!(step_kind_label(WorkflowStepKind::Signoff), "signoff");
        assert_eq!(workspace_mode_short_label(WorkflowWorkspaceMode::Shared), "shared");
        assert_eq!(workspace_mode_short_label(WorkflowWorkspaceMode::Worktree), "worktree");
        assert_eq!(
            workspace_mode_short_label(WorkflowWorkspaceMode::ReadonlyArtifacts),
            "readonly_artifacts"
        );
        assert_eq!(bounce_mode_short_label(WorkflowBounceMode::Manual), "manual");
        assert_eq!(bounce_mode_short_label(WorkflowBounceMode::Auto), "auto");
        assert!(bounce_mode_label(None).contains("none"));
        assert!(bounce_mode_label(Some(&WorkflowReviewConfig {
            bounce_targets: vec!["backend".into()],
            mode: WorkflowBounceMode::Auto,
            max_bounces: 3,
        }))
        .contains("auto (max 3 bounces)"));
    }

    #[test]
    fn review_verdict_labels_and_reject_detection() {
        let pass = WorkflowReviewVerdict {
            decision: "pass".into(),
            summary: "ok".into(),
            bounce_to: vec![],
        };
        let reject = WorkflowReviewVerdict {
            decision: "REJECT".into(),
            summary: "bad".into(),
            bounce_to: vec![WorkflowReviewBounceTarget {
                step_id: "planner".into(),
                reason: "fix".into(),
            }],
        };
        assert!(!review_verdict_is_reject(&pass));
        assert!(review_verdict_is_reject(&reject));
        assert_eq!(review_verdict_label(&pass), "REVIEW PASS");
        assert_eq!(review_verdict_label(&reject), "REVIEW REJECTED");
    }

    #[test]
    fn worktree_state_labels_follow_flags() {
        let active = step_run_with_worktree(
            "planner",
            WorkflowStepStatus::Completed,
            false,
            false,
        )
        .worktree
        .unwrap();
        assert_eq!(worktree_state_label(&active), "active");
        let mut merged = active.clone();
        merged.merged = true;
        assert_eq!(worktree_state_label(&merged), "merged");
        let mut cleaned = merged.clone();
        cleaned.cleaned = true;
        assert_eq!(worktree_state_label(&cleaned), "cleaned");
    }

    #[test]
    fn run_aggregate_line_contains_steps_tokens_and_cost() {
        let run = test_run(WorkflowRunStatus::WaitingGate);
        let line = run_aggregate_line(&run);
        assert!(line.contains("1/3 steps"), "{line}");
        assert!(line.contains("1.2k tok"), "{line}");
        assert!(line.contains("$0.03"), "{line}");
        assert!(run_row_meta(&run).contains("App · Gate waiting"));
    }

    #[test]
    fn relative_time_formats_units_and_clamps_clock_skew() {
        assert_eq!(format_relative_time(0, 1_000), "unknown time");
        assert_eq!(format_relative_time(1_000, 1_000), "just now");
        assert_eq!(format_relative_time(1_000, 1_000 + 59_999), "just now");
        assert_eq!(format_relative_time(10_000, 10_000 + 5 * 60_000), "5m ago");
        assert_eq!(
            format_relative_time(10_000, 10_000 + 3 * 3_600_000),
            "3h ago"
        );
        assert_eq!(
            format_relative_time(10_000, 10_000 + 2 * 86_400_000),
            "2d ago"
        );
        assert_eq!(format_relative_time(10_000, 5_000), "just now");
    }

    #[test]
    fn run_action_gating_cancel_vs_delete() {
        let active = test_run(WorkflowRunStatus::Running);
        assert!(can_cancel_run(&active));
        assert!(!can_delete_run(&active));
        let done = test_run(WorkflowRunStatus::Completed);
        assert!(!can_cancel_run(&done));
        assert!(can_delete_run(&done));
        for status in [
            WorkflowRunStatus::WaitingGate,
            WorkflowRunStatus::WaitingSignoff,
        ] {
            assert!(can_cancel_run(&test_run(status)));
        }
    }

    #[test]
    fn step_action_gating_stop_retry_bounce() {
        let mut run = test_run(WorkflowRunStatus::Running);
        let spec = run.steps_spec[0].clone();
        for (status, stop, retry, bounce) in [
            (WorkflowStepStatus::Running, true, false, false),
            (WorkflowStepStatus::Failed, false, true, true),
            (WorkflowStepStatus::Interrupted, false, true, true),
            (WorkflowStepStatus::Cancelled, false, true, false),
            (WorkflowStepStatus::Completed, false, false, true),
            (WorkflowStepStatus::Pending, false, false, false),
        ] {
            run.step_runs[0].status = status;
            assert_eq!(can_stop_step(&spec, &run.step_runs[0]), stop, "stop {status:?}");
            assert_eq!(can_retry_step(&spec, &run.step_runs[0]), retry, "retry {status:?}");
            assert_eq!(can_bounce_step(&spec, &run.step_runs[0]), bounce, "bounce {status:?}");
        }
        // Gate/signoff steps never show agent actions.
        let gate_spec = run.steps_spec[1].clone();
        run.step_runs[1].status = WorkflowStepStatus::Completed;
        assert!(!can_bounce_step(&gate_spec, &run.step_runs[1]));
        assert!(!can_stop_step(&gate_spec, &run.step_runs[1]));
    }

    #[test]
    fn gate_gating_requires_waiting_gate_and_rejects_only_with_deps() {
        let mut run = test_run(WorkflowRunStatus::WaitingGate);
        let gate_spec = run.steps_spec[1].clone();
        assert!(can_decide_gate(&gate_spec, &run.step_runs[1]));
        assert!(can_reject_gate(&gate_spec, &run.step_runs[1]));

        let mut no_deps = gate_spec.clone();
        no_deps.deps.clear();
        assert!(can_decide_gate(&no_deps, &run.step_runs[1]));
        assert!(!can_reject_gate(&no_deps, &run.step_runs[1]));

        run.step_runs[1].status = WorkflowStepStatus::Completed;
        assert!(!can_decide_gate(&gate_spec, &run.step_runs[1]));
    }

    #[test]
    fn gate_skip_candidates_are_direct_downstream_agents() {
        let mut run = test_run(WorkflowRunStatus::WaitingGate);
        run.steps_spec.push(WorkflowStepSpec {
            id: "backend".into(),
            title: "Backend".into(),
            kind: WorkflowStepKind::Agent,
            deps: vec!["gate".into()],
            role_prompt: String::new(),
            agent: "pi".into(),
            provider: None,
            model: None,
            effort: None,
            permission: "default".into(),
            workspace_mode: WorkflowWorkspaceMode::Worktree,
            input_artifacts: vec![],
            output_artifacts: vec![],
            review_config: None,
            extra: Map::new(),
        });
        run.steps_spec.push(WorkflowStepSpec {
            id: "frontend".into(),
            title: "Frontend".into(),
            kind: WorkflowStepKind::Agent,
            deps: vec!["gate".into()],
            role_prompt: String::new(),
            agent: "pi".into(),
            provider: None,
            model: None,
            effort: None,
            permission: "default".into(),
            workspace_mode: WorkflowWorkspaceMode::Worktree,
            input_artifacts: vec![],
            output_artifacts: vec![],
            review_config: None,
            extra: Map::new(),
        });
        let ids: Vec<String> = gate_skip_candidates(&run, "gate")
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, vec!["backend", "frontend"]);
    }

    #[test]
    fn signoff_and_review_bounce_gating() {
        let mut run = test_run(WorkflowRunStatus::WaitingSignoff);
        run.step_runs[2].status = WorkflowStepStatus::WaitingSignoff;
        let signoff_spec = run.steps_spec[2].clone();
        assert!(can_signoff(&signoff_spec, &run.step_runs[2]));
        assert!(!can_apply_review_bounce(&run, &run.step_runs[2]));

        run.step_runs[0].review_verdict = Some(WorkflowReviewVerdict {
            decision: "reject".into(),
            summary: "needs work".into(),
            bounce_to: vec![WorkflowReviewBounceTarget {
                step_id: "planner".into(),
                reason: "fix plan".into(),
            }],
        });
        assert!(can_apply_review_bounce(&run, &run.step_runs[2]));
        let action = review_bounce_action(&run).unwrap();
        match action {
            WorkflowsAction::BounceSteps {
                target_step_ids,
                reason,
                resume_existing,
                ..
            } => {
                assert_eq!(target_step_ids, vec!["planner"]);
                assert!(reason.contains("planner: fix plan"));
                assert!(resume_existing);
            }
            other => panic!("unexpected action: {other:?}"),
        }

        run.step_runs[0].review_verdict.as_mut().unwrap().bounce_to[0].step_id = "ghost".into();
        assert!(!can_apply_review_bounce(&run, &run.step_runs[2]));
    }

    #[test]
    fn worktree_action_gating_respects_status_merged_cleaned() {
        let running = step_run_with_worktree("a", WorkflowStepStatus::Running, false, false);
        assert!(can_worktree_diff(&running));
        assert!(!can_worktree_merge(&running));
        assert!(!can_worktree_clean(&running));
        assert!(!can_worktree_force_clean(&running));

        let done = step_run_with_worktree("a", WorkflowStepStatus::Completed, false, false);
        assert!(can_worktree_diff(&done));
        assert!(can_worktree_merge(&done));
        assert!(!can_worktree_clean(&done));
        assert!(can_worktree_force_clean(&done));

        let merged = step_run_with_worktree("a", WorkflowStepStatus::Completed, true, false);
        assert!(can_worktree_diff(&merged));
        assert!(!can_worktree_merge(&merged));
        assert!(can_worktree_clean(&merged));
        assert!(!can_worktree_force_clean(&merged));

        let cleaned = step_run_with_worktree("a", WorkflowStepStatus::Completed, true, true);
        assert!(!can_worktree_diff(&cleaned));
        assert!(!can_worktree_merge(&cleaned));
        assert!(!can_worktree_clean(&cleaned));
        assert!(!can_worktree_force_clean(&cleaned));

        let none = step_run_with_worktree("a", WorkflowStepStatus::Completed, false, false);
        let mut no_wt = none.clone();
        no_wt.worktree = None;
        assert!(!can_worktree_diff(&no_wt));
    }

    #[test]
    fn run_level_worktree_actions_and_unmerged_list() {
        let mut run = test_run(WorkflowRunStatus::Completed);
        run.step_runs[0] = step_run_with_worktree(
            "planner",
            WorkflowStepStatus::Completed,
            false,
            false,
        );
        assert!(can_merge_all(&run));
        assert!(!can_clean_merged_worktrees(&run));
        assert_eq!(unmerged_worktree_steps(&run).len(), 1);
        assert_eq!(worktree_step_pairs(&run).len(), 1);

        run.step_runs[0].worktree.as_mut().unwrap().merged = true;
        assert!(!can_merge_all(&run));
        assert!(can_clean_merged_worktrees(&run));
    }

    #[test]
    fn default_custom_template_and_step_helpers_edit_draft() {
        let mut draft = default_custom_template(100);
        assert_eq!(draft.steps.len(), 3);
        assert!(validate_template(&draft).is_ok());

        let id = add_step_to_draft(&mut draft);
        assert_eq!(id, "step_4");
        assert_eq!(draft.steps[3].deps, vec!["reviewer"]);
        assert!(validate_template(&draft).is_ok());

        assert!(move_step_in_draft(&mut draft, 3, -1));
        assert_eq!(draft.steps[2].id, "step_4");
        assert!(!move_step_in_draft(&mut draft, 0, -1));

        assert!(rename_step_in_draft(&mut draft, 3, "reviewer2"));
        assert_eq!(draft.steps[3].deps, vec!["executor"]);
        assert_eq!(draft.steps[2].deps, vec!["reviewer2"]);
        assert!(!rename_step_in_draft(&mut draft, 3, "  "));

        let removed = remove_step_from_draft(&mut draft, 2).unwrap();
        assert_eq!(removed, "step_4");
        assert!(!draft.steps.iter().any(|s| s.deps.contains(&"step_4".to_string())));
        while draft.steps.len() > 1 {
            remove_step_from_draft(&mut draft, 0);
        }
        assert!(remove_step_from_draft(&mut draft, 0).is_none());
    }

    #[test]
    fn default_custom_template_validates_after_assigning_name() {
        let draft = default_custom_template(100);
        assert!(validate_template(&draft).is_ok());
    }

    #[test]
    fn template_validation_returns_english_errors() {
        let mut tpl = default_custom_template(1);
        tpl.name = "  ".into();
        assert_eq!(validate_template(&tpl).unwrap_err(), "Workflow name cannot be empty");
        tpl.name = "Ok".into();
        tpl.steps.clear();
        assert_eq!(
            validate_template(&tpl).unwrap_err(),
            "Workflow must contain at least one step"
        );
        tpl = default_custom_template(1);
        tpl.steps[0].agent = "unknown".into();
        assert!(validate_template(&tpl).unwrap_err().contains("unsupported agent"));
        tpl = default_custom_template(1);
        tpl.steps[0].permission = "admin".into();
        assert!(validate_template(&tpl).unwrap_err().contains("unsupported permission"));
        tpl = default_custom_template(1);
        tpl.steps[0].effort = Some("extreme".into());
        assert!(validate_template(&tpl).unwrap_err().contains("unsupported effort"));
        tpl = default_custom_template(1);
        tpl.steps[0].deps = vec!["executor".into()];
        tpl.steps[1].deps = vec!["planner".into()];
        tpl.steps[2].deps = vec!["planner".into()];
        assert!(validate_template(&tpl).unwrap_err().contains("cycle"));
        tpl = default_custom_template(1);
        tpl.steps[1].deps = vec!["missing".into()];
        assert!(validate_template(&tpl).unwrap_err().contains("unknown dependency"));
        tpl = default_custom_template(1);
        tpl.steps[2].review_config.as_mut().unwrap().bounce_targets = vec!["ghost".into()];
        assert!(validate_template(&tpl)
            .unwrap_err()
            .contains("unknown bounce target"));
    }

    #[test]
    fn step_form_round_trip_and_rename_updates_dependencies() {
        let mut draft = default_custom_template(1);
        let mut form = StepFormValues::from_step(&draft.steps[1]);
        assert_eq!(form.id, "executor");
        assert_eq!(form.deps, "planner");
        assert_eq!(form.input_artifacts, "planner/plan.md");

        form.id = "builder".into();
        form.title = "  Builder  ".into();
        form.prompt = "Implement.".into();
        form.model = "anthropic/claude-sonnet".into();
        form.deps = "planner, planner".into();
        form.output_artifacts = "summary.md, log.txt ".into();
        form.review_targets = "planner".to_string();
        form.max_bounces = "99".to_string();
        // Review config is absent on executor -> target fields are ignored.
        assert!(apply_step_form(&mut draft, 1, &form));
        let step = &draft.steps[1];
        assert_eq!(step.id, "builder");
        assert_eq!(step.title, "Builder");
        assert_eq!(step.provider.as_deref(), Some("anthropic"));
        assert_eq!(step.model.as_deref(), Some("claude-sonnet"));
        assert_eq!(step.deps, vec!["planner", "planner"]);
        assert_eq!(step.output_artifacts, vec!["summary.md", "log.txt"]);
        assert_eq!(draft.steps[2].deps, vec!["builder"]);
        assert_eq!(
            draft.steps[2].review_config.as_ref().unwrap().bounce_targets,
            vec!["builder"]
        );

        // Now edit reviewer review config through the form.
        let mut rev_form = StepFormValues::from_step(&draft.steps[2]);
        rev_form.review_targets = "builder, planner".into();
        rev_form.max_bounces = "3".into();
        assert!(apply_step_form(&mut draft, 2, &rev_form));
        let cfg = draft.steps[2].review_config.as_ref().unwrap();
        assert_eq!(cfg.max_bounces, 3);
        assert_eq!(cfg.bounce_targets, vec!["builder", "planner"]);

        assert!(!apply_step_form(&mut draft, 9, &form));
    }

    #[test]
    fn cycle_controls_rotate_through_all_options() {
        let mut step = default_custom_template(1).steps[0].clone();
        assert_eq!(cycle_step_kind(&mut step), WorkflowStepKind::Gate);
        assert_eq!(cycle_step_kind(&mut step), WorkflowStepKind::Signoff);
        assert_eq!(cycle_step_kind(&mut step), WorkflowStepKind::Agent);

        assert_eq!(cycle_step_agent(&mut step), "claude");
        assert_eq!(cycle_step_agent(&mut step), "codex");
        assert_eq!(cycle_step_agent(&mut step), "pi");

        // pi effort ladder: high -> xhigh -> max -> None (empty) -> off -> minimal -> low
        assert_eq!(cycle_step_effort(&mut step).as_deref(), Some("xhigh"));
        assert_eq!(cycle_step_effort(&mut step).as_deref(), Some("max"));
        assert_eq!(cycle_step_effort(&mut step), None);
        assert_eq!(cycle_step_effort(&mut step).as_deref(), Some("off"));
        assert_eq!(cycle_step_effort(&mut step).as_deref(), Some("minimal"));
        assert_eq!(cycle_step_effort(&mut step).as_deref(), Some("low"));
        assert_eq!(cycle_step_permission(&mut step), "full");
        assert_eq!(cycle_step_permission(&mut step), "default");

        assert_eq!(
            cycle_step_workspace_mode(&mut step),
            WorkflowWorkspaceMode::Shared
        );
        assert_eq!(
            cycle_step_workspace_mode(&mut step),
            WorkflowWorkspaceMode::Worktree
        );
        assert_eq!(
            cycle_step_workspace_mode(&mut step),
            WorkflowWorkspaceMode::ReadonlyArtifacts
        );

        assert_eq!(cycle_step_review_mode(&mut step), Some(WorkflowBounceMode::Manual));
        assert_eq!(cycle_step_review_mode(&mut step), Some(WorkflowBounceMode::Auto));
        assert_eq!(cycle_step_review_mode(&mut step), None);
        assert!(step.review_config.is_none());
    }


    #[test]
    fn launch_form_validation_errors_are_english() {
        let projects = vec![project()];
        let mut form = LaunchForm::new("tpl_a", &projects);
        assert_eq!(form.project_id, "p1");
        assert_eq!(form.project_path(&projects), Some("C:/work/app"));
        assert_eq!(
            form.validate().unwrap_err(),
            "Enter a task brief so the workflow agents know what to build."
        );
        form.brief = "  ".into();
        assert!(form.validate().is_err());
        form.brief = "Build feature".into();
        assert!(form.validate().is_ok());
        let action = form.clone().into_action().unwrap();
        match action {
            WorkflowsAction::StartRun {
                template_id,
                project_id,
                title,
                brief,
                overrides,
            } => {
                assert_eq!(template_id, "tpl_a");
                assert_eq!(project_id, "p1");
                assert_eq!(title, None);
                assert_eq!(brief, "Build feature");
                assert!(overrides.is_empty());
            }
            other => panic!("unexpected action: {other:?}"),
        }
        form.template_id = String::new();
        assert_eq!(form.validate().unwrap_err(), "Choose a template first.");
        form.template_id = "tpl_a".into();
        form.project_id = String::new();
        assert_eq!(form.validate().unwrap_err(), "Choose a project first.");
    }

    #[test]
    fn state_selects_runs_templates_and_maps_canvas() {
        let run = test_run(WorkflowRunStatus::WaitingGate);
        let mut snapshot = empty_snapshot();
        snapshot.runs.push(run);
        snapshot.templates.push(default_custom_template(1));
        let mut state = WorkflowsUiState::new(snapshot, vec![project()]);
        assert_eq!(state.tab, WorkspaceTab::Runs);
        assert_eq!(state.selected_run_id.as_deref(), Some("wfr_test"));
        assert_eq!(state.selected_step_id.as_deref(), Some("gate"));

        let model = state.canvas_model();
        assert_eq!(model.steps.len(), 3);
        assert_eq!(model.step_runs.as_ref().unwrap().len(), 3);
        assert_eq!(model.selected_step_id.as_deref(), Some("gate"));
        assert!(!model.compact);

        assert!(state.select_step("planner"));
        assert_eq!(state.selected_step_id.as_deref(), Some("planner"));
        assert!(!state.select_step("missing"));

        state.set_tab(WorkspaceTab::Templates);
        assert_eq!(state.selected_step_id.as_deref(), Some("planner"));
        let draft = state.selected_template().unwrap().clone();
        assert_eq!(draft.steps.len(), 3);
        let model = state.canvas_model();
        assert!(model.step_runs.is_none());
        assert_eq!(model.steps.len(), 3);
        assert!(state.select_step("reviewer"));
        assert_eq!(state.selected_step_id.as_deref(), Some("reviewer"));
        assert!(!state.select_template("nope"));
    }

    #[test]
    fn state_new_template_and_save_validation() {
        let mut state = WorkflowsUiState::new(empty_snapshot(), vec![project()]);
        state.new_template(55);
        assert!(state.template_is_new);
        assert!(state.template_dirty);
        assert_eq!(state.template_draft.as_ref().unwrap().name, "Custom Workflow");
        let action = state.prepare_template_save().unwrap();
        match action {
            WorkflowsAction::CreateTemplate(tpl) => {
                assert!(tpl.id.is_empty());
                assert!(!tpl.builtin);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        state.update_template_meta("   ", "desc");
        assert!(state.prepare_template_save().is_err());
        assert_eq!(
            state.template_error.as_deref(),
            Some("Workflow name cannot be empty")
        );
        state.update_template_meta("My Flow", "desc");
        state.cycle_selected_step_kind(); // planner -> gate
        state.selected_step_id = Some("planner".into());
        // Force an invalid agent through the draft to test validation surfacing.
        state.template_draft.as_mut().unwrap().steps[0].kind = WorkflowStepKind::Agent;
        state.template_draft.as_mut().unwrap().steps[0].agent = "bogus".into();
        let err = state.prepare_template_save().unwrap_err();
        assert!(err.contains("unsupported agent"));
    }

    #[test]
    fn state_apply_selected_step_form_and_step_mutations() {
        let mut snapshot = empty_snapshot();
        snapshot.templates.push(default_custom_template(1));
        let mut state = WorkflowsUiState::new(snapshot, vec![]);
        state.set_tab(WorkspaceTab::Templates);
        assert_eq!(state.selected_step_id.as_deref(), Some("planner"));

        let step = state.selected_spec().unwrap().clone();
        let mut form = StepFormValues::from_step(&step);
        form.title = "Planner Renamed".into();
        form.prompt = "Plan carefully".into();
        form.model = "openai/gpt-5".into();
        assert!(state.apply_selected_step_form(&form));
        let updated = state.selected_step().unwrap();
        assert_eq!(updated.title, "Planner Renamed");
        assert_eq!(updated.provider.as_deref(), Some("openai"));
        assert_eq!(updated.model.as_deref(), Some("gpt-5"));
        assert!(state.template_dirty);

        let added = state.add_step().unwrap();
        assert_eq!(state.selected_step_id.as_deref(), Some(added.as_str()));
        assert!(state.move_selected_step(-1));
        assert!(!state.move_selected_step(-10));
        let added_idx = state
            .template_steps()
            .iter()
            .position(|s| s.id == added)
            .unwrap();
        let removed = state.remove_step(added_idx);
        assert!(removed.is_some());
        assert_ne!(state.selected_step_id.as_deref(), Some(added.as_str()));

        assert!(state.cycle_selected_step_agent());
        assert!(state.cycle_selected_step_effort());
        assert!(state.cycle_selected_step_permission());
        assert!(state.cycle_selected_step_workspace_mode());
        assert!(state.cycle_selected_step_review_mode());
        assert!(state.cycle_selected_step_kind());
    }

    // helper used by a test
    impl WorkflowsUiState {
        fn selected_step(&self) -> Option<&WorkflowStepSpec> {
            self.selected_spec()
        }
    }

    #[test]
    fn template_duplicate_delete_gating_for_builtins_and_new_drafts() {
        let mut snapshot = empty_snapshot();
        let mut builtin = default_custom_template(1);
        builtin.id = "tpl_builtin".into();
        builtin.builtin = true;
        snapshot.templates.push(builtin);
        let mut custom = default_custom_template(2);
        custom.id = "tpl_custom".into();
        snapshot.templates.push(custom);

        let mut state = WorkflowsUiState::new(snapshot, vec![]);
        state.set_tab(WorkspaceTab::Templates);
        state.select_template("tpl_builtin");
        assert!(state.duplicate_template_action().is_some());
        assert!(!state.can_delete_template());
        assert!(state.delete_template_action().is_none());

        state.select_template("tpl_custom");
        assert!(state.can_delete_template());
        assert!(matches!(
            state.delete_template_action(),
            Some(WorkflowsAction::DeleteTemplate { .. })
        ));
    }

    #[test]
    fn run_step_action_builders_use_gating_and_drafts() {
        let mut run = test_run(WorkflowRunStatus::WaitingGate);
        run.steps_spec.push(WorkflowStepSpec {
            id: "backend".into(),
            title: "Backend".into(),
            kind: WorkflowStepKind::Agent,
            deps: vec!["gate".into()],
            role_prompt: String::new(),
            agent: "pi".into(),
            provider: None,
            model: None,
            effort: None,
            permission: "default".into(),
            workspace_mode: WorkflowWorkspaceMode::Shared,
            input_artifacts: vec![],
            output_artifacts: vec![],
            review_config: None,
            extra: Map::new(),
        });
        run.step_runs.push(WorkflowStepRun {
            step_id: "backend".into(),
            status: WorkflowStepStatus::Completed,
            attempt: 1,
            active_tab_id: None,
            session_id: None,
            waiting_approval: false,
            approval_tool: None,
            bounce_count: 0,
            gate_approved: None,
            gate_note: None,
            summary: Some("done".into()),
            error: None,
            pending_feedback: None,
            artifacts: vec![],
            usage: WorkflowStepUsage::default(),
            started_at: None,
            finished_at: None,
            updated_at: 0,
            attempts: Vec::new(),
            worktree: None,
            review_verdict: None,
            extra: Map::new(),
        });
        let mut snapshot = empty_snapshot();
        snapshot.runs.push(run);
        let mut state = WorkflowsUiState::new(snapshot, vec![]);
        state.select_run("wfr_test");
        assert_eq!(state.selected_step_id.as_deref(), Some("gate"));

        state.gate_note = "Looks good".into();
        match state.gate_approve_action().unwrap() {
            WorkflowsAction::GateDecide {
                approved,
                note,
                skip_step_ids,
                bounce_to_step_ids,
                ..
            } => {
                assert!(approved);
                assert_eq!(note.as_deref(), Some("Looks good"));
                assert!(skip_step_ids.is_empty()); // single downstream agent -> no skip UI
                assert!(bounce_to_step_ids.is_empty());
            }
            other => panic!("unexpected {other:?}"),
        }
        match state.gate_reject_action().unwrap() {
            WorkflowsAction::GateDecide {
                approved,
                note,
                bounce_to_step_ids,
                ..
            } => {
                assert!(!approved);
                assert_eq!(note.as_deref(), Some("Looks good"));
                assert_eq!(bounce_to_step_ids, vec!["planner"]);
            }
            other => panic!("unexpected {other:?}"),
        }

        state.select_step("backend");
        state.bounce_reason = "Fix bug".into();
        match state.bounce_action().unwrap() {
            WorkflowsAction::BounceSteps {
                target_step_ids,
                reason,
                resume_existing,
                ..
            } => {
                assert_eq!(target_step_ids, vec!["backend"]);
                assert_eq!(reason, "Fix bug");
                assert!(resume_existing);
            }
            other => panic!("unexpected {other:?}"),
        }

        let cancel = state.cancel_run_action().unwrap();
        assert!(matches!(cancel, WorkflowsAction::CancelRun { .. }));
        assert!(state.delete_run_action().is_none());
    }

    #[test]
    fn signoff_action_and_merge_flag() {
        let mut run = test_run(WorkflowRunStatus::WaitingSignoff);
        run.step_runs[2].status = WorkflowStepStatus::WaitingSignoff;
        let mut snapshot = empty_snapshot();
        snapshot.runs.push(run);
        let mut state = WorkflowsUiState::new(snapshot, vec![]);
        state.select_run("wfr_test");
        state.select_step("signoff");
        state.signoff_note = "Ship it".into();
        match state.signoff_action(false).unwrap() {
            WorkflowsAction::SignoffComplete {
                note,
                merge_worktrees,
                ..
            } => {
                assert_eq!(note.as_deref(), Some("Ship it"));
                assert!(!merge_worktrees);
            }
            other => panic!("unexpected {other:?}"),
        }
        match state.signoff_action(true).unwrap() {
            WorkflowsAction::SignoffComplete { merge_worktrees, .. } => assert!(merge_worktrees),
            other => panic!("unexpected {other:?}"),
        }
        let bounce = state.signoff_bounce_action().unwrap();
        assert!(matches!(bounce, WorkflowsAction::BounceSteps { .. }));
    }

    #[test]
    fn artifact_state_flow_list_read_write_delete() {
        let mut snapshot = empty_snapshot();
        snapshot.runs.push(test_run(WorkflowRunStatus::Running));
        let mut state = WorkflowsUiState::new(snapshot, vec![]);
        let list_action = state.list_artifacts_action().unwrap();
        assert!(matches!(list_action, WorkflowsAction::ListArtifacts { .. }));

        let entry = WorkflowArtifactEntry {
            step_id: "planner".into(),
            name: "nested/plan.md".into(),
            path: "C:/tmp/plan.md".into(),
            size_bytes: 5,
            updated_at: 1,
        };
        let outcome = ActionOutcome {
            action: list_action,
            result: Ok(ActionData::Artifacts(vec![entry])),
        };
        let followups = state.apply_outcome(outcome, 0);
        assert_eq!(state.artifacts.len(), 1);
        assert_eq!(
            state.selected_artifact_key.as_deref(),
            Some("planner/nested/plan.md")
        );
        let read_action = followups
            .into_iter()
            .find(|a| matches!(a, WorkflowsAction::ReadArtifact { .. }))
            .unwrap();
        let outcome = ActionOutcome {
            action: read_action,
            result: Ok(ActionData::Artifact(WorkflowArtifactContent {
                step_id: "planner".into(),
                name: "nested/plan.md".into(),
                path: "C:/tmp/plan.md".into(),
                content: "hello".into(),
            })),
        };
        state.apply_outcome(outcome, 0);
        assert_eq!(state.artifact_draft, "hello");
        assert_eq!(state.artifact_content.as_deref(), Some("hello"));

        state.artifact_draft = "changed".into();
        state.artifact_dirty = true;
        match state.save_artifact_action().unwrap() {
            WorkflowsAction::WriteArtifact {
                step_id,
                name,
                content,
                ..
            } => {
                assert_eq!(step_id, "planner");
                assert_eq!(name, "nested/plan.md");
                assert_eq!(content, "changed");
            }
            other => panic!("unexpected {other:?}"),
        }
        match state.delete_artifact_action().unwrap() {
            WorkflowsAction::DeleteArtifact { step_id, name, .. } => {
                assert_eq!(step_id, "planner");
                assert_eq!(name, "nested/plan.md");
            }
            other => panic!("unexpected {other:?}"),
        }
        let outcome = ActionOutcome {
            action: state.delete_artifact_action().unwrap(),
            result: Ok(ActionData::ArtifactDeleted {
                step_id: "planner".into(),
                name: "nested/plan.md".into(),
            }),
        };
        let followups = state.apply_outcome(outcome, 0);
        assert!(state.artifacts.is_empty());
        assert!(state.selected_artifact_key.is_none());
        assert!(followups
            .iter()
            .any(|a| matches!(a, WorkflowsAction::ListArtifacts { .. })));
    }

    #[test]
    fn summary_raw_and_artifact_preview_toggles() {
        let mut state = WorkflowsUiState::new(empty_snapshot(), vec![]);
        assert!(!state.summary_raw_mode);
        assert!(state.set_summary_raw_mode(true));
        assert!(!state.set_summary_raw_mode(true));
        assert!(state.toggle_summary_raw_mode());
        assert!(!state.summary_raw_mode);

        state.selected_artifact_key = Some("planner/plan.md".into());
        assert!(state.artifact_preview_active());
        state.artifact_dirty = true;
        assert!(!state.artifact_preview_active());
        state.artifact_dirty = false;
        assert!(state.set_artifact_preview_mode(false));
        assert!(!state.artifact_preview_active());
        assert!(state.set_artifact_preview_mode(true));
        state.selected_artifact_key = Some("planner/code.rs".into());
        assert!(!state.artifact_preview_active());
    }

    #[test]
    fn error_outcomes_route_to_template_artifact_and_worktree_buckets() {
        let mut snapshot = empty_snapshot();
        snapshot.templates.push(default_custom_template(1));
        snapshot.runs.push(test_run(WorkflowRunStatus::Running));
        let mut state = WorkflowsUiState::new(snapshot, vec![]);

        let outcome = ActionOutcome {
            action: WorkflowsAction::UpdateTemplate(WorkflowTemplate {
                id: "tpl_1".into(),
                name: "x".into(),
                description: String::new(),
                builtin: false,
                steps: vec![],
                created_at: 0,
                updated_at: 0,
                extra: Map::new(),
            }),
            result: Err("Workflow must contain at least one step".into()),
        };
        state.apply_outcome(outcome, 0);
        assert_eq!(
            state.template_error.as_deref(),
            Some("Workflow must contain at least one step")
        );

        let outcome = ActionOutcome {
            action: WorkflowsAction::ReadArtifact {
                run_id: "wfr_test".into(),
                step_id: "planner".into(),
                name: "nope.md".into(),
            },
            result: Err("not found".into()),
        };
        state.apply_outcome(outcome, 0);
        assert_eq!(state.artifact_status.as_deref(), Some("not found"));

        let outcome = ActionOutcome {
            action: WorkflowsAction::WorktreeDiff {
                run_id: "wfr_test".into(),
                step_id: "planner".into(),
            },
            result: Err("no worktree".into()),
        };
        state.apply_outcome(outcome, 0);
        assert_eq!(state.worktree_error.as_deref(), Some("no worktree"));
    }

    #[test]
    fn worktree_merge_outcome_and_actions() {
        let mut run = test_run(WorkflowRunStatus::Completed);
        run.step_runs[0] = step_run_with_worktree(
            "planner",
            WorkflowStepStatus::Completed,
            false,
            false,
        );
        let mut snapshot = empty_snapshot();
        snapshot.runs.push(run);
        let mut state = WorkflowsUiState::new(snapshot, vec![]);
        state.select_run("wfr_test");
        state.select_step("planner");

        assert!(matches!(
            state.worktree_diff_action(),
            Some(WorkflowsAction::WorktreeDiff { .. })
        ));
        assert!(matches!(
            state.worktree_merge_action(),
            Some(WorkflowsAction::WorktreeMerge { .. })
        ));
        assert!(matches!(
            state.worktree_clean_action(true),
            Some(WorkflowsAction::WorktreeClean { force: true, .. })
        ));
        assert!(state.worktree_clean_action(false).is_none());
        assert!(matches!(
            state.worktree_merge_all_action(),
            Some(WorkflowsAction::WorktreeMergeAll { .. })
        ));

        let outcome = ActionOutcome {
            action: WorkflowsAction::WorktreeMerge {
                run_id: "wfr_test".into(),
                step_id: "planner".into(),
            },
            result: Ok(ActionData::WorktreeMerge(WorkflowWorktreeMergeResult {
                run_id: "wfr_test".into(),
                step_id: "planner".into(),
                branch: "wt/branch".into(),
                merged: true,
                strategy: "merge".into(),
                message: "ok".into(),
                conflicts: vec![],
            })),
        };
        let followups = state.apply_outcome(outcome, 0);
        assert_eq!(state.worktree_status.as_deref(), Some("Merged wt/branch (merge)"));
        assert!(followups.iter().any(|a| matches!(a, WorkflowsAction::Refresh)));
        assert!(followups.iter().any(|a| matches!(a, WorkflowsAction::WorktreeDiff { .. })));

        let outcome = ActionOutcome {
            action: WorkflowsAction::WorktreeMergeAll {
                run_id: "wfr_test".into(),
            },
            result: Ok(ActionData::WorktreeMergeAll(vec![])),
        };
        state.apply_outcome(outcome, 0);
        assert!(state
            .worktree_status
            .as_deref()
            .unwrap()
            .contains("already merged or cleaned"));

        let outcome = ActionOutcome {
            action: WorkflowsAction::WorktreeMergeAll {
                run_id: "wfr_test".into(),
            },
            result: Ok(ActionData::WorktreeMergeAll(vec![WorkflowWorktreeMergeResult {
                run_id: "wfr_test".into(),
                step_id: "planner".into(),
                branch: "wt/branch".into(),
                merged: false,
                strategy: "conflict-aborted".into(),
                message: "conflict".into(),
                conflicts: vec!["a.txt".into()],
            }])),
        };
        state.apply_outcome(outcome, 0);
        let err = state.worktree_error.as_deref().unwrap();
        assert!(err.contains("Stopped at planner"));
        assert!(err.contains("Conflicts: a.txt"));
    }

    #[test]
    fn worktree_diff_outcome_is_keyed_to_step() {
        let mut snapshot = empty_snapshot();
        snapshot.runs.push(test_run(WorkflowRunStatus::Running));
        let mut state = WorkflowsUiState::new(snapshot, vec![]);
        let outcome = ActionOutcome {
            action: WorkflowsAction::WorktreeDiff {
                run_id: "wfr_test".into(),
                step_id: "planner".into(),
            },
            result: Ok(ActionData::WorktreeDiff(WorkflowWorktreeDiff {
                run_id: "wfr_test".into(),
                step_id: "planner".into(),
                branch: "b".into(),
                worktree_path: "p".into(),
                repo_root: "r".into(),
                base_commit: "c".into(),
                changed_files: vec!["a".into()],
                stat: "1 file".into(),
                diff: "+a".into(),
                truncated: false,
                has_uncommitted: false,
                commit_count: 1,
                merged: false,
                cleaned: false,
            })),
        };
        state.apply_outcome(outcome, 0);
        assert_eq!(
            state.worktree_diff_key,
            Some(("wfr_test".to_string(), "planner".to_string()))
        );
        assert!(state.worktree_diff.is_some());
    }

    #[test]
    fn snapshot_outcome_refreshes_runs_and_follows_up_artifact_list() {
        let mut snapshot = empty_snapshot();
        snapshot.runs.push(test_run(WorkflowRunStatus::Running));
        let mut state = WorkflowsUiState::new(snapshot, vec![]);
        let mut next = empty_snapshot();
        let mut run = test_run(WorkflowRunStatus::Completed);
        run.step_runs[0].status = WorkflowStepStatus::Completed;
        run.step_runs[1].status = WorkflowStepStatus::Completed;
        run.step_runs[2].status = WorkflowStepStatus::Completed;
        run.steps_spec.retain(|s| s.id != "gate");
        run.step_runs.retain(|s| s.step_id != "gate");
        next.runs.push(run);
        let outcome = ActionOutcome {
            action: WorkflowsAction::Refresh,
            result: Ok(ActionData::Snapshot(next)),
        };
        let followups = state.apply_outcome(outcome, 0);
        assert_eq!(
            state.selected_run().unwrap().status,
            WorkflowRunStatus::Completed
        );
        assert!(followups
            .iter()
            .any(|a| matches!(a, WorkflowsAction::ListArtifacts { .. })));
    }

    #[test]
    fn run_outcome_upserts_and_selects_started_run() {
        let mut snapshot = empty_snapshot();
        snapshot.runs.push(test_run(WorkflowRunStatus::Completed));
        let mut state = WorkflowsUiState::new(snapshot, vec![]);
        let mut new_run = test_run(WorkflowRunStatus::Running);
        new_run.id = "wfr_new".into();
        new_run.title = "New".into();
        let outcome = ActionOutcome {
            action: WorkflowsAction::StartRun {
                template_id: "tpl_1".into(),
                project_id: "p1".into(),
                title: None,
                brief: "x".into(),
                overrides: vec![],
            },
            result: Ok(ActionData::Run(new_run)),
        };
        let followups = state.apply_outcome(outcome, 0);
        assert_eq!(state.selected_run_id.as_deref(), Some("wfr_new"));
        assert_eq!(state.snapshot.runs.len(), 2);
        assert!(followups
            .iter()
            .any(|a| matches!(a, WorkflowsAction::ListArtifacts { run_id } if run_id == "wfr_new")));

        let outcome = ActionOutcome {
            action: WorkflowsAction::DeleteRun {
                run_id: "wfr_new".into(),
            },
            result: Ok(ActionData::RunDeleted("wfr_new".into())),
        };
        state.apply_outcome(outcome, 0);
        assert_eq!(state.snapshot.runs.len(), 1);
        assert_eq!(state.selected_run_id.as_deref(), Some("wfr_test"));
    }

    #[test]
    fn template_outcome_updates_snapshot_and_clears_dirty() {
        let mut state = WorkflowsUiState::new(empty_snapshot(), vec![]);
        state.new_template(0);
        state.update_template_meta("Saved Flow", "desc");
        let mut saved = state.template_draft.clone().unwrap();
        saved.id = "tpl_generated".into();
        let outcome = ActionOutcome {
            action: WorkflowsAction::CreateTemplate(saved.clone()),
            result: Ok(ActionData::Template(saved)),
        };
        state.apply_outcome(outcome, 0);
        assert_eq!(state.selected_template_id.as_deref(), Some("tpl_generated"));
        assert!(!state.template_is_new);
        assert!(!state.template_dirty);
        assert_eq!(state.template_status.as_deref(), Some("Saved"));
        assert_eq!(state.snapshot.templates.len(), 1);

        let outcome = ActionOutcome {
            action: WorkflowsAction::DeleteTemplate {
                template_id: "tpl_generated".into(),
            },
            result: Ok(ActionData::TemplateDeleted("tpl_generated".into())),
        };
        state.apply_outcome(outcome, 0);
        assert!(state.snapshot.templates.is_empty());
        assert!(state.template_draft.is_none());
    }

    #[test]
    fn launch_modal_cycles_templates_and_projects() {
        let mut snapshot = empty_snapshot();
        snapshot.templates.push(default_custom_template(1));
        let mut second = default_custom_template(2);
        second.id = "tpl_2".into();
        snapshot.templates.push(second);
        let projects = vec![
            project(),
            HostProjectSummary {
                id: "p2".into(),
                name: "Other".into(),
                path: "C:/work/other".into(),
            },
        ];
        let mut state = WorkflowsUiState::new(snapshot, projects);
        state.open_launch(None, 0);
        assert!(state.launch_open);
        assert_eq!(state.launch.template_id, "");
        // selected_template_id is None, so first snapshot template is picked.
        // default_custom_template has empty id, use id assignment for robustness.
        state.snapshot.templates[0].id = "tpl_1".into();
        state.open_launch(Some("tpl_1"), 0);
        assert_eq!(state.launch.template_id, "tpl_1");
        assert_eq!(state.launch.project_id, "p1");
        state.cycle_launch_template(1);
        assert_eq!(state.launch.template_id, "tpl_2");
        state.cycle_launch_template(1);
        assert_eq!(state.launch.template_id, "tpl_1");
        state.cycle_launch_project(1);
        assert_eq!(state.launch.project_id, "p2");
        state.cycle_launch_project(-1);
        assert_eq!(state.launch.project_id, "p1");
        state.close_launch();
        assert!(!state.launch_open);
    }

    #[test]
    fn stale_artifact_selection_is_cleared_on_list_refresh() {
        let mut snapshot = empty_snapshot();
        snapshot.runs.push(test_run(WorkflowRunStatus::Running));
        let mut state = WorkflowsUiState::new(snapshot, vec![]);
        state.selected_artifact_key = Some("planner/gone.md".into());
        state.artifact_draft = "old".into();
        let outcome = ActionOutcome {
            action: WorkflowsAction::ListArtifacts {
                run_id: "wfr_test".into(),
            },
            result: Ok(ActionData::Artifacts(vec![])),
        };
        state.apply_outcome(outcome, 0);
        assert!(state.selected_artifact_key.is_none());
        assert!(state.artifact_draft.is_empty());
        assert!(state.artifacts.is_empty());
    }

    #[test]
    fn empty_state_without_runs_or_templates_is_safe() {
        let mut state = WorkflowsUiState::new(empty_snapshot(), vec![]);
        assert!(state.selected_run().is_none());
        assert!(state.selected_spec().is_none());
        assert_eq!(state.canvas_model(), CanvasModel::default());
        assert!(state.cancel_run_action().is_none());
        assert!(state.duplicate_template_action().is_none());
        assert!(state.list_artifacts_action().is_none());
        state.set_tab(WorkspaceTab::Templates);
        assert!(state.template_draft.is_none());
        assert!(state.prepare_template_save().is_err());
    }
}

mod parity_state_tests {
    use super::*;
    use mt_host::host_spi::HostProjectSummary;
    use serde_json::json;

    fn project() -> HostProjectSummary {
        HostProjectSummary {
            id: "p1".into(),
            name: "Demo".into(),
            path: "C:/work/demo".into(),
        }
    }

    fn state_with_template() -> WorkflowsUiState {
        let mut tpl = default_custom_template(1);
        tpl.id = "tpl_test".into();
        let snapshot = WorkflowSnapshot {
            templates: vec![tpl.clone()],
            runs: Vec::new(),
        };
        let mut state = WorkflowsUiState::new(snapshot, vec![project()]);
        state.select_template(&tpl.id);
        state
    }

    #[test]
    fn launch_overrides_merge_preview_reset_and_payload() {
        let mut state = state_with_template();
        let tpl = state.snapshot.templates[0].clone();
        let agent_step = tpl
            .steps
            .iter()
            .find(|s| s.kind == WorkflowStepKind::Agent)
            .unwrap()
            .clone();
        state.open_launch(Some(&tpl.id), 0);
        assert!(state.set_launch_override_agent(&agent_step.id, "claude"));
        assert_eq!(
            state.launch_override(&agent_step.id).unwrap().provider,
            Some(String::new())
        );
        assert_eq!(
            state.launch_override(&agent_step.id).unwrap().model,
            Some(String::new())
        );
        assert!(state.set_launch_override_effort(&agent_step.id, Some("low")));
        assert!(state.set_launch_override_skipped(&agent_step.id, true));
        let preview = state.launch_preview_steps();
        let step = preview.iter().find(|s| s.id == agent_step.id).unwrap();
        assert_eq!(step.agent, "claude");
        assert_eq!(step.provider, None);
        assert_eq!(step.model, None);
        assert_eq!(step.effort.as_deref(), Some("low"));
        assert!(state.launch_override(&agent_step.id).unwrap().skipped);

        state.launch.brief = "do work".into();
        let action = state.launch_action().unwrap();
        match action {
            WorkflowsAction::StartRun { overrides, .. } => {
                assert_eq!(overrides.len(), 1);
                assert_eq!(overrides[0].step_id, agent_step.id);
                assert_eq!(overrides[0].agent.as_deref(), Some("claude"));
                assert!(overrides[0].skipped);
            }
            _ => panic!("expected StartRun"),
        }

        assert!(state.reset_launch_override(&agent_step.id));
        assert!(state.launch_override(&agent_step.id).is_none());
        assert!(!state.reset_launch_override(&agent_step.id));
        let preview = state.launch_preview_steps();
        let step = preview.iter().find(|s| s.id == agent_step.id).unwrap();
        assert_eq!(step.agent, agent_step.agent);
    }

    #[test]
    fn launch_override_model_parses_pi_provider_and_clears_on_empty() {
        let mut state = state_with_template();
        let tpl = state.snapshot.templates[0].clone();
        let agent_step = tpl
            .steps
            .iter()
            .find(|s| s.kind == WorkflowStepKind::Agent)
            .unwrap()
            .clone();
        state.open_launch(Some(&tpl.id), 0);
        state.set_launch_override_agent(&agent_step.id, "pi");
        assert!(state.set_launch_override_model(&agent_step.id, "openai/gpt-5"));
        let ov = state.launch_override(&agent_step.id).unwrap();
        assert_eq!(ov.provider.as_deref(), Some("openai"));
        assert_eq!(ov.model.as_deref(), Some("gpt-5"));

        assert!(state.set_launch_override_model(&agent_step.id, "   "));
        let ov = state.launch_override(&agent_step.id).unwrap();
        assert_eq!(ov.provider.as_deref(), Some(""));
        assert_eq!(ov.model.as_deref(), Some(""));
        let preview = state.launch_preview_steps();
        let step = preview.iter().find(|s| s.id == agent_step.id).unwrap();
        assert_eq!(step.model, None);
        assert_eq!(step.provider, None);
    }

    #[test]
    fn launch_override_validation_rejects_unknown_bad_values_and_human_steps() {
        let mut state = state_with_template();
        let tpl = state.snapshot.templates[0].clone();
        state.open_launch(Some(&tpl.id), 0);
        assert!(!state.set_launch_override_agent("missing", "pi"));
        assert!(!state.set_launch_override_effort("missing", Some("low")));
        let agent_step = tpl
            .steps
            .iter()
            .find(|s| s.kind == WorkflowStepKind::Agent)
            .unwrap()
            .clone();
        assert!(!state.set_launch_override_agent(&agent_step.id, "bogus"));
        assert!(!state.set_launch_override_effort(&agent_step.id, Some("ultra")));
        assert!(state.set_launch_override_effort(&agent_step.id, None));

        state.launch.overrides.push(WorkflowStepOverride {
            step_id: "ghost".into(),
            agent: None,
            provider: None,
            model: None,
            effort: None,
            permission: None,
            skipped: false,
        });
        assert!(state.validate_launch_overrides().is_err());
        state.launch.overrides.clear();
        if let Some(human) = tpl.steps.iter().find(|s| s.kind != WorkflowStepKind::Agent) {
            state.launch.overrides.push(WorkflowStepOverride {
                step_id: human.id.clone(),
                agent: None,
                provider: None,
                model: None,
                effort: None,
                permission: None,
                skipped: false,
            });
            assert!(state.validate_launch_overrides().is_err());
        }
        {
            let bad = state.launch_override_mut(&agent_step.id).unwrap();
            bad.agent = Some("bogus".into());
        }
        assert!(state.validate_launch_overrides().is_err());
        {
            let bad = state.launch_override_mut(&agent_step.id).unwrap();
            bad.agent = Some("pi".into());
            bad.effort = Some("ultra".into());
        }
        assert!(state.validate_launch_overrides().is_err());
    }

    #[test]
    fn cycling_launch_template_clears_overrides() {
        let mut state = state_with_template();
        let mut second = default_custom_template(2);
        second.id = "tpl_two".into();
        state.snapshot.templates.push(second);
        let tpl_id = state.snapshot.templates[0].id.clone();
        state.open_launch(Some(&tpl_id), 0);
        let step = state
            .snapshot
            .templates[0]
            .steps
            .iter()
            .find(|s| s.kind == WorkflowStepKind::Agent)
            .unwrap()
            .id
            .clone();
        state.set_launch_override_agent(&step, "codex");
        assert_eq!(state.launch.overrides.len(), 1);
        state.cycle_launch_template(1);
        assert!(state.launch.overrides.is_empty());
        assert_ne!(state.launch.template_id, tpl_id);
    }

    #[test]
    fn template_provider_persists_and_model_picker_updates_selection() {
        let mut state = state_with_template();
        let tpl_id = state.snapshot.templates[0].id.clone();
        let step_id = state
            .snapshot
            .templates[0]
            .steps
            .iter()
            .find(|s| s.kind == WorkflowStepKind::Agent)
            .unwrap()
            .id
            .clone();
        state.select_template(&tpl_id);
        state.select_step(&step_id);
        let mut form = StepFormValues::from_step(state.selected_spec().unwrap());
        form.provider = "openrouter".into();
        form.model = "openrouter/deepseek-r1".into();
        assert!(state.apply_selected_step_form(&form));
        let spec = state.selected_spec().unwrap();
        assert_eq!(spec.provider.as_deref(), Some("openrouter"));
        assert_eq!(spec.model.as_deref(), Some("deepseek-r1"));
        let round = StepFormValues::from_step(spec);
        assert_eq!(round.provider, "openrouter");
        assert_eq!(round.model, "deepseek-r1");

        state.models = Some(json!({
            "agents": {
                "pi": [
                    { "provider": "anthropic", "id": "claude-sonnet-4" },
                    { "provider": "openai", "id": "gpt-5" }
                ]
            }
        }));
        assert!(state.set_selected_step_model(Some("openai"), Some("gpt-5")));
        let spec = state.selected_spec().unwrap();
        assert_eq!(spec.provider.as_deref(), Some("openai"));
        assert_eq!(spec.model.as_deref(), Some("gpt-5"));
        assert!(!state.set_selected_step_model(Some("openai"), Some("gpt-5")));
        let models = state.selected_discovered_models(None);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].label, "anthropic/claude-sonnet-4");
        assert_eq!(models[1].id, "gpt-5");
    }

    #[test]
    fn request_step_chat_builds_event_and_host_updates_apply() {
        let mut state = state_with_template();
        let run: WorkflowRun = serde_json::from_value(json!({
            "id": "wfr_1",
            "templateId": "tpl_1",
            "templateName": "Feature",
            "title": "Run",
            "projectId": "p1",
            "projectName": "Demo",
            "cwd": "C:/work/demo",
            "brief": "b",
            "status": "running",
            "stepsSpec": [
                { "id": "plan", "title": "Plan", "agent": "claude", "provider": "anthropic", "model": "opus", "permission": "full" }
            ],
            "stepRuns": [
                {
                    "stepId": "plan",
                    "status": "completed",
                    "attempt": 1,
                    "activeTabId": "tab-1",
                    "waitingApproval": false,
                    "bounceCount": 0,
                    "artifacts": [],
                    "usage": { "totalTokens": 10 },
                    "updatedAt": 1,
                    "attempts": [],
                    "worktree": { "repoRoot": "/r", "path": "/r/wt", "branch": "b", "baseCommit": "c", "merged": false, "cleaned": false },
                    "transcript": [ { "role": "assistant", "text": "hello" } ]
                }
            ],
            "runDir": "/tmp/run",
            "createdAt": 1,
            "updatedAt": 1
        }))
        .unwrap();
        let spec = run.steps_spec[0].clone();
        let sr = run.step_runs[0].clone();
        let request = state.request_step_chat_request(&run, &spec, &sr);
        assert_eq!(request.project_id, "p1");
        assert_eq!(request.title, "Run — Plan");
        assert_eq!(request.transcript.len(), 1);
        assert_eq!(request.transcript[0].text, "hello");
        assert_eq!(request.agent, "claude");
        assert_eq!(request.cwd, "/r/wt");
        assert_eq!(request.permission, "bypassPermissions");
        assert_eq!(request.active_tab_id.as_deref(), Some("tab-1"));
        assert!(!request.resume);
        let event = request.to_view_event();
        assert_eq!(
            event,
            WorkflowsViewEvent::OpenStepChat {
                run_id: "wfr_1".into(),
                step_id: "plan".into(),
                session_id: None,
                agent: "claude".into(),
                cwd: "/r/wt".into(),
                provider: Some("anthropic".into()),
                model: Some("opus".into()),
                effort: None,
                permission: "bypassPermissions".into(),
                resume: false,
            }
        );
        assert!(state.resumed_steps.contains("wfr_1:plan"));
        assert!(state.apply_host_update(WorkflowsHostUpdate::Run(Box::new(run.clone()))));
        assert_eq!(state.transcript_for_step("wfr_1", "plan").len(), 1);
        assert_eq!(state.transcript_for_step("wfr_1", "plan")[0].text, "hello");
        assert!(state.apply_host_update(WorkflowsHostUpdate::StepChatLaunched {
            run_id: "wfr_1".into(),
            step_id: "plan".into(),
            session_id: Some("sess-9".into()),
            tab_id: Some("tab-9".into()),
            agent: None,
            cwd: None,
        }));
        let updated = state.snapshot.runs[0].step_runs[0].clone();
        assert_eq!(updated.session_id.as_deref(), Some("sess-9"));
        assert_eq!(updated.active_tab_id.as_deref(), Some("tab-9"));
        assert_eq!(state.notice.as_deref(), Some("Step chat launched"));
        // Re-applying identical identifiers is idempotent and keeps the state.
        assert!(state.apply_host_update(WorkflowsHostUpdate::StepChatLaunched {
            run_id: "wfr_1".into(),
            step_id: "plan".into(),
            session_id: Some("sess-9".into()),
            tab_id: Some("tab-9".into()),
            agent: Some("claude".into()),
            cwd: Some("/r/wt".into()),
        }));
        assert_eq!(
            state.snapshot.runs[0].step_runs[0].session_id.as_deref(),
            Some("sess-9")
        );
        assert!(!state.apply_host_update(WorkflowsHostUpdate::StepChatLaunched {
            run_id: "missing".into(),
            step_id: "plan".into(),
            session_id: None,
            tab_id: None,
            agent: None,
            cwd: None,
        }));
        assert!(!state.apply_host_update(WorkflowsHostUpdate::Refresh));
    }

    #[test]
    fn apply_override_to_spec_clears_with_empty_strings() {
        let mut step = default_custom_template(1).steps[0].clone();
        step.provider = Some("anthropic".into());
        step.model = Some("opus".into());
        step.effort = Some("high".into());
        let id = step.id.clone();
        apply_override_to_spec(
            &mut step,
            &WorkflowStepOverride {
                step_id: id,
                agent: Some("codex".into()),
                provider: Some(String::new()),
                model: Some(String::new()),
                effort: Some(String::new()),
                permission: None,
                skipped: true,
            },
        );
        assert_eq!(step.agent, "codex");
        assert_eq!(step.provider, None);
        assert_eq!(step.model, None);
        assert_eq!(step.effort, None);
    }

    #[test]
    fn regression_p1_3_open_run_selects_requested_run_and_step() {
        let mut snap = empty_snapshot();
        let run = test_run(WorkflowRunStatus::Running);
        let run_id = run.id.clone();
        let target_step = run
            .steps_spec
            .last()
            .expect("at least one step")
            .id
            .clone();
        snap.runs.push(run);
        let mut state = WorkflowsUiState::new(snap, vec![]);

        assert!(state.open_run(&run_id, Some(&target_step)));
        assert_eq!(state.tab, WorkspaceTab::Runs);
        assert_eq!(state.selected_run_id.as_deref(), Some(run_id.as_str()));
        assert_eq!(
            state.selected_step_id.as_deref(),
            Some(target_step.as_str())
        );
        assert!(!state.open_run("wfr_missing", None));
    }

    #[test]
    fn regression_p2_5_open_launch_for_project_preselects_project() {
        let mut snap = empty_snapshot();
        snap.templates.push(default_custom_template(1));
        let projects = vec![
            mt_host::host_spi::HostProjectSummary {
                id: "proj_a".into(),
                name: "Alpha".into(),
                path: "C:/work/a".into(),
            },
            mt_host::host_spi::HostProjectSummary {
                id: "proj_b".into(),
                name: "Beta".into(),
                path: "C:/work/b".into(),
            },
        ];
        let mut state = WorkflowsUiState::new(snap, projects);
        state.open_launch_for_project("proj_b", 0);
        assert!(state.launch_open);
        assert_eq!(state.launch.project_id, "proj_b");
    }
}


mod overlay_escape_tests {
    use super::*;

    #[test]
    fn close_any_overlay_closes_lightbox_then_launch() {
        let mut state = WorkflowsUiState::new(empty_snapshot(), vec![]);
        let mut lightbox = false;
        assert!(!state.close_any_overlay(&mut lightbox));
        lightbox = true;
        state.launch_open = true;
        assert!(state.close_any_overlay(&mut lightbox));
        assert!(!lightbox);
        assert!(state.launch_open);
        assert!(state.close_any_overlay(&mut lightbox));
        assert!(!state.launch_open);
        assert!(!state.close_any_overlay(&mut lightbox));
    }
}


mod launch_selection_tests {
    use super::*;
    use crate::state::{default_custom_template, empty_snapshot};
    use mt_host::host_spi::HostProjectSummary;

    #[test]
    fn selecting_a_launch_template_directly_clears_overrides() {
        let mut snapshot = empty_snapshot();
        for id in ["tpl_1", "tpl_2"] {
            let mut tpl = default_custom_template(1);
            tpl.id = id.into();
            snapshot.templates.push(tpl);
        }
        let mut state = WorkflowsUiState::new(
            snapshot,
            vec![HostProjectSummary {
                id: "p1".into(),
                name: "Demo".into(),
                path: "C:/work/demo".into(),
            }],
        );
        state.open_launch(Some("tpl_1"), 0);
        assert!(state.set_launch_override_skipped("planner", true));

        // Unknown ids and re-selecting the current template are no-ops.
        assert!(!state.select_launch_template("missing"));
        assert!(!state.select_launch_template("tpl_1"));
        assert!(state.launch_override("planner").is_some());

        let revision = state.launch_revision;
        assert!(state.select_launch_template("tpl_2"));
        assert_eq!(state.launch.template_id, "tpl_2");
        assert!(state.launch_override("planner").is_none());
        assert!(state.launch_revision > revision);
    }
}


mod form_state_tests {
    use mt_gpui_ui::form::FormState;
    use super::*;

    #[test]
    fn launch_form_works_with_shared_form_state_validation() {
        let mut form = FormState::new(LaunchForm::default());
        assert!(!form.is_valid());
        assert!(!form.can_submit());
        assert_eq!(form.visible_error("brief"), None);

        assert!(form.try_submit().is_err());
        assert_eq!(form.visible_error("template_id"), Some("Choose a template first."));
        assert_eq!(form.visible_error("project_id"), Some("Choose a project first."));
        assert_eq!(
            form.visible_error("brief"),
            Some("Enter a task brief so the workflow agents know what to build.")
        );

        form.update("template_id", |f| f.template_id = "tpl_1".into());
        form.update("project_id", |f| f.project_id = "p1".into());
        form.update("brief", |f| f.brief = "Ship Wave C1".into());
        assert!(form.is_valid());
        assert!(form.try_submit().is_ok());
    }
}

mod inspector_chrome_tests {
    #[test]
    fn inspector_overlay_keeps_a_single_close_entry() {
        let run_view = include_str!("workspace/run_view.rs");
        let sidebar = include_str!("workspace/sidebar.rs");
        // The workspace top bar owns the inspector toggle in docked and overlay mode
        // and the overlay scrim closes on click, so the panel must not add its own Close.
        assert!(!run_view.contains("wf-inspector-overlay-close"));
        assert!(sidebar.contains("wf-toggle-inspector"));
        assert!(run_view.contains("wf-inspector-overlay-scrim"));
        assert!(run_view.contains("section_label(theme, \"INSPECTOR\")"));
    }
}
