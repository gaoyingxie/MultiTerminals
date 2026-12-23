//! Action enum, execution against [`WorkflowsBackend`], and result payloads.

use mt_plugin_workflows::types::{
    WorkflowArtifactContent, WorkflowArtifactEntry, WorkflowRun, WorkflowSnapshot,
    WorkflowStepOverride, WorkflowTemplate, WorkflowWorktreeDiff, WorkflowWorktreeMergeResult,
};
use serde_json::Value;

use crate::backend::WorkflowsBackend;

#[derive(Debug, Clone, PartialEq)]
pub enum WorkflowsAction {
    Refresh,
    LoadModels,
    CreateTemplate(WorkflowTemplate),
    UpdateTemplate(WorkflowTemplate),
    DuplicateTemplate { template_id: String, name: Option<String> },
    DeleteTemplate { template_id: String },
    StartRun {
        template_id: String,
        project_id: String,
        title: Option<String>,
        brief: String,
        overrides: Vec<WorkflowStepOverride>,
    },
    CancelRun { run_id: String },
    DeleteRun { run_id: String },
    GateDecide {
        run_id: String,
        step_id: String,
        approved: bool,
        note: Option<String>,
        skip_step_ids: Vec<String>,
        bounce_to_step_ids: Vec<String>,
    },
    SignoffComplete { run_id: String, step_id: String, note: Option<String>, merge_worktrees: bool },
    BounceSteps { run_id: String, target_step_ids: Vec<String>, reason: String, resume_existing: bool },
    RetryStep { run_id: String, step_id: String, resume_existing: bool, feedback: Option<String> },
    StopStep { run_id: String, step_id: String },
    ListArtifacts { run_id: String },
    ReadArtifact { run_id: String, step_id: String, name: String },
    WriteArtifact { run_id: String, step_id: String, name: String, content: String },
    DeleteArtifact { run_id: String, step_id: String, name: String },
    WorktreeDiff { run_id: String, step_id: String },
    WorktreeMerge { run_id: String, step_id: String },
    WorktreeMergeAll { run_id: String },
    WorktreeClean { run_id: String, step_id: String, force: bool },
    WorktreeCleanRun { run_id: String, force: bool },
}

impl WorkflowsAction {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Refresh => "Refresh",
            Self::LoadModels => "Load models",
            Self::CreateTemplate(_) => "Create template",
            Self::UpdateTemplate(_) => "Save template",
            Self::DuplicateTemplate { .. } => "Duplicate template",
            Self::DeleteTemplate { .. } => "Delete template",
            Self::StartRun { .. } => "Start run",
            Self::CancelRun { .. } => "Cancel run",
            Self::DeleteRun { .. } => "Delete run",
            Self::GateDecide { approved, .. } => if *approved { "Approve gate" } else { "Reject gate" },
            Self::SignoffComplete { .. } => "Complete sign-off",
            Self::BounceSteps { .. } => "Bounce step",
            Self::RetryStep { .. } => "Retry step",
            Self::StopStep { .. } => "Stop step",
            Self::ListArtifacts { .. } => "List artifacts",
            Self::ReadArtifact { .. } => "Read artifact",
            Self::WriteArtifact { .. } => "Save artifact",
            Self::DeleteArtifact { .. } => "Delete artifact",
            Self::WorktreeDiff { .. } => "Load worktree diff",
            Self::WorktreeMerge { .. } => "Merge worktree",
            Self::WorktreeMergeAll { .. } => "Merge all worktrees",
            Self::WorktreeClean { .. } => "Clean worktree",
            Self::WorktreeCleanRun { .. } => "Clean run worktrees",
        }
    }
}

/// Typed payload returned by a successful action.
#[derive(Debug, Clone, PartialEq)]
pub enum ActionData {
    Snapshot(WorkflowSnapshot),
    Models(Value),
    Template(WorkflowTemplate),
    TemplateDeleted(String),
    Run(WorkflowRun),
    RunDeleted(String),
    Artifacts(Vec<WorkflowArtifactEntry>),
    Artifact(WorkflowArtifactContent),
    ArtifactDeleted { step_id: String, name: String },
    WorktreeDiff(WorkflowWorktreeDiff),
    WorktreeMerge(WorkflowWorktreeMergeResult),
    WorktreeMergeAll(Vec<WorkflowWorktreeMergeResult>),
    Ok,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActionOutcome {
    pub action: WorkflowsAction,
    pub result: Result<ActionData, String>,
}

impl ActionOutcome {
    pub fn ok(action: WorkflowsAction, data: ActionData) -> Self { Self { action, result: Ok(data) } }
    pub fn err(action: WorkflowsAction, message: impl Into<String>) -> Self { Self { action, result: Err(message.into()) } }
}

/// Execute one action against any [`WorkflowsBackend`].
pub fn execute_action(backend: &dyn WorkflowsBackend, action: &WorkflowsAction) -> ActionOutcome {
    use WorkflowsAction as A;
    let result = match action {
        A::Refresh => backend.snapshot().map(ActionData::Snapshot),
        A::LoadModels => backend.models(None).map(ActionData::Models),
        A::CreateTemplate(tpl) => backend.create_template(tpl.clone()).map(ActionData::Template),
        A::UpdateTemplate(tpl) => backend.update_template(tpl.clone()).map(ActionData::Template),
        A::DuplicateTemplate { template_id, name } => backend.duplicate_template(template_id, name.clone()).map(ActionData::Template),
        A::DeleteTemplate { template_id } => backend.delete_template(template_id).map(|_| ActionData::TemplateDeleted(template_id.clone())),
        A::StartRun { template_id, project_id, title, brief, overrides } => {
            backend.start_run(template_id, project_id, title.clone(), brief.clone(), overrides.clone()).map(ActionData::Run)
        }
        A::CancelRun { run_id } => backend.cancel_run(run_id).map(ActionData::Run),
        A::DeleteRun { run_id } => backend.delete_run(run_id).map(|_| ActionData::RunDeleted(run_id.clone())),
        A::GateDecide { run_id, step_id, approved, note, skip_step_ids, bounce_to_step_ids } => {
            backend.decide_gate(run_id, step_id, *approved, note.clone(), skip_step_ids.clone(), bounce_to_step_ids.clone()).map(ActionData::Run)
        }
        A::SignoffComplete { run_id, step_id, note, merge_worktrees } => {
            backend.complete_signoff(run_id, step_id, note.clone(), *merge_worktrees).map(ActionData::Run)
        }
        A::BounceSteps { run_id, target_step_ids, reason, resume_existing } => {
            backend.bounce_steps(run_id, target_step_ids.clone(), reason.clone(), *resume_existing).map(ActionData::Run)
        }
        A::RetryStep { run_id, step_id, resume_existing, feedback } => {
            backend.retry_step(run_id, step_id, *resume_existing, feedback.clone()).map(ActionData::Run)
        }
        A::StopStep { run_id, step_id } => backend.stop_step(run_id, step_id).map(ActionData::Run),
        A::ListArtifacts { run_id } => backend.list_artifacts(run_id).map(ActionData::Artifacts),
        A::ReadArtifact { run_id, step_id, name } => backend.read_artifact(run_id, step_id, name).map(ActionData::Artifact),
        A::WriteArtifact { run_id, step_id, name, content } => backend.write_artifact(run_id, step_id, name, content).map(ActionData::Artifact),
        A::DeleteArtifact { run_id, step_id, name } => {
            backend.delete_artifact(run_id, step_id, name).map(|_| ActionData::ArtifactDeleted { step_id: step_id.clone(), name: name.clone() })
        }
        A::WorktreeDiff { run_id, step_id } => backend.worktree_diff(run_id, step_id).map(ActionData::WorktreeDiff),
        A::WorktreeMerge { run_id, step_id } => backend.worktree_merge(run_id, step_id).map(ActionData::WorktreeMerge),
        A::WorktreeMergeAll { run_id } => backend.worktree_merge_all(run_id).map(ActionData::WorktreeMergeAll),
        A::WorktreeClean { run_id, step_id, force } => backend.worktree_clean(run_id, step_id, *force).map(ActionData::Run),
        A::WorktreeCleanRun { run_id, force } => backend.worktree_clean_run(run_id, *force).map(ActionData::Run),
    };
    ActionOutcome { action: action.clone(), result }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use mt_host::host_spi::{HostProjectSummary, StepSessionHost};
    use mt_plugin_workflows::types::WorkflowStepStatus;

    use crate::backend::{EngineBackend, NoopStepHost};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-gpui-workflows-actions-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Mock backend recording every call, with light canned responses.
    struct MockBackend {
        calls: Mutex<Vec<String>>,
        snapshot: Mutex<WorkflowSnapshot>,
    }

    impl Default for MockBackend {
        fn default() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                snapshot: Mutex::new(crate::state::empty_snapshot()),
            }
        }
    }

    impl MockBackend {
        fn record(&self, label: &str) {
            self.calls.lock().unwrap().push(label.to_string());
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }


    impl WorkflowsBackend for MockBackend {
        fn snapshot(&self) -> Result<WorkflowSnapshot, String> {
            self.record("snapshot");
            Ok(self.snapshot.lock().unwrap().clone())
        }
        fn models(&self, _agent: Option<&str>) -> Result<Value, String> {
            self.record("models");
            Ok(serde_json::json!({ "pi": [] }))
        }
        fn projects(&self) -> Vec<HostProjectSummary> {
            Vec::new()
        }
        fn create_template(&self, template: WorkflowTemplate) -> Result<WorkflowTemplate, String> {
            self.record("create_template");
            Ok(template)
        }
        fn update_template(&self, _template: WorkflowTemplate) -> Result<WorkflowTemplate, String> {
            self.record("update_template");
            Err("boom".into())
        }
        fn duplicate_template(
            &self,
            template_id: &str,
            _new_name: Option<String>,
        ) -> Result<WorkflowTemplate, String> {
            self.record("duplicate_template");
            Err(format!("missing {template_id}"))
        }
        fn delete_template(&self, template_id: &str) -> Result<(), String> {
            self.record("delete_template");
            if template_id == "bad" {
                Err("nope".into())
            } else {
                Ok(())
            }
        }
        fn start_run(
            &self,
            _template_id: &str,
            _project_id: &str,
            _title: Option<String>,
            _brief: String,
            _overrides: Vec<WorkflowStepOverride>,
        ) -> Result<WorkflowRun, String> {
            self.record("start_run");
            Err("no projects".into())
        }
        fn cancel_run(&self, _run_id: &str) -> Result<WorkflowRun, String> {
            self.record("cancel_run");
            Err("no run".into())
        }
        fn delete_run(&self, _run_id: &str) -> Result<(), String> {
            self.record("delete_run");
            Ok(())
        }
        fn decide_gate(
            &self,
            _run_id: &str,
            _step_id: &str,
            _approved: bool,
            _note: Option<String>,
            _skip_step_ids: Vec<String>,
            _bounce_to_step_ids: Vec<String>,
        ) -> Result<WorkflowRun, String> {
            self.record("decide_gate");
            Err("no run".into())
        }
        fn complete_signoff(
            &self,
            _run_id: &str,
            _step_id: &str,
            _note: Option<String>,
            _merge_worktrees: bool,
        ) -> Result<WorkflowRun, String> {
            self.record("complete_signoff");
            Err("no run".into())
        }
        fn bounce_steps(
            &self,
            _run_id: &str,
            _target_step_ids: Vec<String>,
            _reason: String,
            _resume_existing: bool,
        ) -> Result<WorkflowRun, String> {
            self.record("bounce_steps");
            Err("no run".into())
        }
        fn retry_step(
            &self,
            _run_id: &str,
            _step_id: &str,
            _resume_existing: bool,
            _feedback: Option<String>,
        ) -> Result<WorkflowRun, String> {
            self.record("retry_step");
            Err("no run".into())
        }
        fn stop_step(&self, _run_id: &str, _step_id: &str) -> Result<WorkflowRun, String> {
            self.record("stop_step");
            Err("no run".into())
        }
        fn list_artifacts(&self, _run_id: &str) -> Result<Vec<WorkflowArtifactEntry>, String> {
            self.record("list_artifacts");
            Ok(Vec::new())
        }
        fn read_artifact(
            &self,
            _run_id: &str,
            step_id: &str,
            name: &str,
        ) -> Result<WorkflowArtifactContent, String> {
            self.record("read_artifact");
            Ok(WorkflowArtifactContent {
                step_id: step_id.into(),
                name: name.into(),
                path: "p".into(),
                content: "c".into(),
            })
        }
        fn write_artifact(
            &self,
            _run_id: &str,
            step_id: &str,
            name: &str,
            content: &str,
        ) -> Result<WorkflowArtifactContent, String> {
            self.record("write_artifact");
            Ok(WorkflowArtifactContent {
                step_id: step_id.into(),
                name: name.into(),
                path: "p".into(),
                content: content.into(),
            })
        }
        fn delete_artifact(
            &self,
            _run_id: &str,
            _step_id: &str,
            _name: &str,
        ) -> Result<(), String> {
            self.record("delete_artifact");
            Ok(())
        }
        fn worktree_diff(
            &self,
            _run_id: &str,
            _step_id: &str,
        ) -> Result<WorkflowWorktreeDiff, String> {
            self.record("worktree_diff");
            Err("no worktree".into())
        }
        fn worktree_merge(
            &self,
            _run_id: &str,
            _step_id: &str,
        ) -> Result<WorkflowWorktreeMergeResult, String> {
            self.record("worktree_merge");
            Err("no worktree".into())
        }
        fn worktree_merge_all(
            &self,
            _run_id: &str,
        ) -> Result<Vec<WorkflowWorktreeMergeResult>, String> {
            self.record("worktree_merge_all");
            Ok(Vec::new())
        }
        fn worktree_clean(
            &self,
            _run_id: &str,
            _step_id: &str,
            _force: bool,
        ) -> Result<WorkflowRun, String> {
            self.record("worktree_clean");
            Err("no run".into())
        }
        fn worktree_clean_run(&self, _run_id: &str, _force: bool) -> Result<WorkflowRun, String> {
            self.record("worktree_clean_run");
            Err("no run".into())
        }
    }

    #[test]
    fn action_labels_cover_all_variants() {
        let tpl = crate::state::default_custom_template(1);
        let labels = [
            WorkflowsAction::Refresh.label(),
            WorkflowsAction::LoadModels.label(),
            WorkflowsAction::CreateTemplate(tpl.clone()).label(),
            WorkflowsAction::UpdateTemplate(tpl.clone()).label(),
            WorkflowsAction::DuplicateTemplate {
                template_id: "t".into(),
                name: None,
            }
            .label(),
            WorkflowsAction::DeleteTemplate {
                template_id: "t".into(),
            }
            .label(),
            WorkflowsAction::StartRun {
                template_id: "t".into(),
                project_id: "p".into(),
                title: None,
                brief: "b".into(),
                overrides: vec![],
            }
            .label(),
            WorkflowsAction::CancelRun { run_id: "r".into() }.label(),
            WorkflowsAction::DeleteRun { run_id: "r".into() }.label(),
            WorkflowsAction::GateDecide {
                run_id: "r".into(),
                step_id: "s".into(),
                approved: true,
                note: None,
                skip_step_ids: vec![],
                bounce_to_step_ids: vec![],
            }
            .label(),
            WorkflowsAction::GateDecide {
                run_id: "r".into(),
                step_id: "s".into(),
                approved: false,
                note: None,
                skip_step_ids: vec![],
                bounce_to_step_ids: vec![],
            }
            .label(),
            WorkflowsAction::SignoffComplete {
                run_id: "r".into(),
                step_id: "s".into(),
                note: None,
                merge_worktrees: false,
            }
            .label(),
            WorkflowsAction::BounceSteps {
                run_id: "r".into(),
                target_step_ids: vec!["s".into()],
                reason: "x".into(),
                resume_existing: true,
            }
            .label(),
            WorkflowsAction::RetryStep {
                run_id: "r".into(),
                step_id: "s".into(),
                resume_existing: true,
                feedback: None,
            }
            .label(),
            WorkflowsAction::StopStep {
                run_id: "r".into(),
                step_id: "s".into(),
            }
            .label(),
            WorkflowsAction::ListArtifacts { run_id: "r".into() }.label(),
            WorkflowsAction::ReadArtifact {
                run_id: "r".into(),
                step_id: "s".into(),
                name: "n".into(),
            }
            .label(),
            WorkflowsAction::WriteArtifact {
                run_id: "r".into(),
                step_id: "s".into(),
                name: "n".into(),
                content: "c".into(),
            }
            .label(),
            WorkflowsAction::DeleteArtifact {
                run_id: "r".into(),
                step_id: "s".into(),
                name: "n".into(),
            }
            .label(),
            WorkflowsAction::WorktreeDiff {
                run_id: "r".into(),
                step_id: "s".into(),
            }
            .label(),
            WorkflowsAction::WorktreeMerge {
                run_id: "r".into(),
                step_id: "s".into(),
            }
            .label(),
            WorkflowsAction::WorktreeMergeAll { run_id: "r".into() }.label(),
            WorkflowsAction::WorktreeClean {
                run_id: "r".into(),
                step_id: "s".into(),
                force: false,
            }
            .label(),
            WorkflowsAction::WorktreeCleanRun {
                run_id: "r".into(),
                force: true,
            }
            .label(),
        ];
        assert!(labels.iter().all(|l| !l.is_empty()));
        assert_eq!(labels[0], "Refresh");
        assert!(labels.contains(&"Approve gate"));
        assert!(labels.contains(&"Reject gate"));
    }

    #[test]
    fn execute_action_routes_to_backend_methods() {
        let backend = MockBackend::default();
        let tpl = crate::state::default_custom_template(2);

        let out = execute_action(&backend, &WorkflowsAction::Refresh);
        assert!(matches!(out.result, Ok(ActionData::Snapshot(_))));

        let out = execute_action(&backend, &WorkflowsAction::LoadModels);
        assert!(matches!(out.result, Ok(ActionData::Models(_))));

        let out = execute_action(&backend, &WorkflowsAction::CreateTemplate(tpl.clone()));
        assert!(matches!(out.result, Ok(ActionData::Template(_))));

        let out = execute_action(&backend, &WorkflowsAction::UpdateTemplate(tpl));
        assert_eq!(out.result, Err("boom".into()));

        let out = execute_action(
            &backend,
            &WorkflowsAction::DuplicateTemplate {
                template_id: "m".into(),
                name: None,
            },
        );
        assert_eq!(out.result, Err("missing m".into()));

        let out = execute_action(
            &backend,
            &WorkflowsAction::DeleteTemplate {
                template_id: "t1".into(),
            },
        );
        assert_eq!(out.result, Ok(ActionData::TemplateDeleted("t1".into())));

        let out = execute_action(&backend, &WorkflowsAction::DeleteRun { run_id: "r".into() });
        assert_eq!(out.result, Ok(ActionData::RunDeleted("r".into())));

        let out = execute_action(
            &backend,
            &WorkflowsAction::ListArtifacts { run_id: "r".into() },
        );
        assert_eq!(out.result, Ok(ActionData::Artifacts(vec![])));

        let out = execute_action(
            &backend,
            &WorkflowsAction::ReadArtifact {
                run_id: "r".into(),
                step_id: "s".into(),
                name: "n".into(),
            },
        );
        match out.result {
            Ok(ActionData::Artifact(c)) => assert_eq!(c.content, "c"),
            other => panic!("unexpected {other:?}"),
        }

        let out = execute_action(
            &backend,
            &WorkflowsAction::WriteArtifact {
                run_id: "r".into(),
                step_id: "s".into(),
                name: "n".into(),
                content: "new".into(),
            },
        );
        match out.result {
            Ok(ActionData::Artifact(c)) => assert_eq!(c.content, "new"),
            other => panic!("unexpected {other:?}"),
        }

        let out = execute_action(
            &backend,
            &WorkflowsAction::DeleteArtifact {
                run_id: "r".into(),
                step_id: "s".into(),
                name: "n".into(),
            },
        );
        assert_eq!(
            out.result,
            Ok(ActionData::ArtifactDeleted {
                step_id: "s".into(),
                name: "n".into()
            })
        );

        let out = execute_action(
            &backend,
            &WorkflowsAction::WorktreeMergeAll { run_id: "r".into() },
        );
        assert_eq!(out.result, Ok(ActionData::WorktreeMergeAll(vec![])));

        assert_eq!(
            backend.calls(),
            vec![
                "snapshot",
                "models",
                "create_template",
                "update_template",
                "duplicate_template",
                "delete_template",
                "delete_run",
                "list_artifacts",
                "read_artifact",
                "write_artifact",
                "delete_artifact",
                "worktree_merge_all",
            ]
        );
    }

    #[test]
    fn execute_action_against_real_engine_end_to_end() {
        let dir = temp_dir("e2e");
        let host: Arc<dyn StepSessionHost> =
            Arc::new(NoopStepHost::with_project("p1", "Demo", "C:/work/demo"));
        let backend = EngineBackend::new(&dir, host, false);

        let refresh = execute_action(&backend, &WorkflowsAction::Refresh);
        let snapshot = match refresh.result {
            Ok(ActionData::Snapshot(s)) => s,
            other => panic!("unexpected {other:?}"),
        };
        assert!(snapshot.templates.iter().any(|t| t.id == "tpl_feature_pipeline"));

        let mut tpl = crate::state::default_custom_template(10);
        tpl.name = "E2E Template".into();
        let created = execute_action(&backend, &WorkflowsAction::CreateTemplate(tpl));
        let tpl = match created.result {
            Ok(ActionData::Template(t)) => t,
            other => panic!("unexpected {other:?}"),
        };
        assert!(!tpl.id.is_empty());

        let started = execute_action(
            &backend,
            &WorkflowsAction::StartRun {
                template_id: tpl.id.clone(),
                project_id: "p1".into(),
                title: Some("E2E".into()),
                brief: "Do the thing".into(),
                overrides: vec![],
            },
        );
        let run = match started.result {
            Ok(ActionData::Run(r)) => r,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(run.step_runs[0].status, WorkflowStepStatus::Running);

        let write = execute_action(
            &backend,
            &WorkflowsAction::WriteArtifact {
                run_id: run.id.clone(),
                step_id: "planner".into(),
                name: "plan.md".into(),
                content: "# Plan".into(),
            },
        );
        assert!(matches!(write.result, Ok(ActionData::Artifact(_))));

        let list = execute_action(
            &backend,
            &WorkflowsAction::ListArtifacts {
                run_id: run.id.clone(),
            },
        );
        match list.result {
            Ok(ActionData::Artifacts(items)) => {
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].name, "plan.md");
            }
            other => panic!("unexpected {other:?}"),
        }

        let deleted = execute_action(
            &backend,
            &WorkflowsAction::DeleteArtifact {
                run_id: run.id.clone(),
                step_id: "planner".into(),
                name: "plan.md".into(),
            },
        );
        assert!(matches!(deleted.result, Ok(ActionData::ArtifactDeleted { .. })));

        let cancel = execute_action(
            &backend,
            &WorkflowsAction::CancelRun {
                run_id: run.id.clone(),
            },
        );
        assert!(matches!(cancel.result, Ok(ActionData::Run(_))));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn _assert_path(_: &Path) {}
}
