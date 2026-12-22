//! Backend boundary for the Workflows workspace UI.

use std::path::Path;
use std::sync::{Arc, Mutex};

use mt_host::host_spi::{HostProjectSummary, StepSessionHost, StepSessionLaunch};
use mt_host::lock::LockOrRecover;
use mt_plugin_workflows::engine::WorkflowEngine;
use mt_plugin_workflows::types::{
    WorkflowArtifactContent, WorkflowArtifactEntry, WorkflowRun, WorkflowSnapshot,
    WorkflowStepOverride, WorkflowTemplate, WorkflowWorktreeDiff, WorkflowWorktreeMergeResult,
};
use serde_json::{json, Value};

/// Every backend call the Workflows workspace can trigger.
pub trait WorkflowsBackend: Send + Sync + 'static {
    fn snapshot(&self) -> Result<WorkflowSnapshot, String>;
    fn models(&self, agent: Option<&str>) -> Result<Value, String>;
    fn projects(&self) -> Vec<HostProjectSummary>;

    fn create_template(&self, template: WorkflowTemplate) -> Result<WorkflowTemplate, String>;
    fn update_template(&self, template: WorkflowTemplate) -> Result<WorkflowTemplate, String>;
    fn duplicate_template(&self, template_id: &str, new_name: Option<String>) -> Result<WorkflowTemplate, String>;
    fn delete_template(&self, template_id: &str) -> Result<(), String>;

    fn start_run(&self, template_id: &str, project_id: &str, title: Option<String>, brief: String, overrides: Vec<WorkflowStepOverride>) -> Result<WorkflowRun, String>;
    fn cancel_run(&self, run_id: &str) -> Result<WorkflowRun, String>;
    fn delete_run(&self, run_id: &str) -> Result<(), String>;

    fn decide_gate(&self, run_id: &str, step_id: &str, approved: bool, note: Option<String>, skip_step_ids: Vec<String>, bounce_to_step_ids: Vec<String>) -> Result<WorkflowRun, String>;
    fn complete_signoff(&self, run_id: &str, step_id: &str, note: Option<String>, merge_worktrees: bool) -> Result<WorkflowRun, String>;
    fn bounce_steps(&self, run_id: &str, target_step_ids: Vec<String>, reason: String, resume_existing: bool) -> Result<WorkflowRun, String>;
    fn retry_step(&self, run_id: &str, step_id: &str, resume_existing: bool, feedback: Option<String>) -> Result<WorkflowRun, String>;
    fn stop_step(&self, run_id: &str, step_id: &str) -> Result<WorkflowRun, String>;

    fn list_artifacts(&self, run_id: &str) -> Result<Vec<WorkflowArtifactEntry>, String>;
    fn read_artifact(&self, run_id: &str, step_id: &str, name: &str) -> Result<WorkflowArtifactContent, String>;
    fn write_artifact(&self, run_id: &str, step_id: &str, name: &str, content: &str) -> Result<WorkflowArtifactContent, String>;
    fn delete_artifact(&self, run_id: &str, step_id: &str, name: &str) -> Result<(), String>;

    fn worktree_diff(&self, run_id: &str, step_id: &str) -> Result<WorkflowWorktreeDiff, String>;
    fn worktree_merge(&self, run_id: &str, step_id: &str) -> Result<WorkflowWorktreeMergeResult, String>;
    fn worktree_merge_all(&self, run_id: &str) -> Result<Vec<WorkflowWorktreeMergeResult>, String>;
    fn worktree_clean(&self, run_id: &str, step_id: &str, force: bool) -> Result<WorkflowRun, String>;
    fn worktree_clean_run(&self, run_id: &str, force: bool) -> Result<WorkflowRun, String>;
}

/// Production adapter over the real `WorkflowEngine` / `WorkflowStore`.
pub struct EngineBackend {
    engine: Arc<WorkflowEngine>,
    host: Arc<dyn StepSessionHost>,
}

impl EngineBackend {
    pub fn new(data_dir: &Path, host: Arc<dyn StepSessionHost>, emit_events: bool) -> Self {
        let engine = Arc::new(WorkflowEngine::new(data_dir, Arc::clone(&host), emit_events));
        Self { engine, host }
    }

    pub fn from_global() -> Option<Self> {
        let engine = mt_plugin_workflows::engine()?;
        Some(Self { host: Arc::clone(engine.host()), engine: Arc::clone(engine) })
    }

    pub fn from_engine(engine: Arc<WorkflowEngine>, host: Arc<dyn StepSessionHost>) -> Self { Self { engine, host } }
    pub fn engine(&self) -> &Arc<WorkflowEngine> { &self.engine }
    pub fn host(&self) -> &Arc<dyn StepSessionHost> { &self.host }
}

impl WorkflowsBackend for EngineBackend {
    fn snapshot(&self) -> Result<WorkflowSnapshot, String> { Ok(self.engine.snapshot()) }
    fn models(&self, agent: Option<&str>) -> Result<Value, String> { Ok(self.engine.list_models(agent)) }
    fn projects(&self) -> Vec<HostProjectSummary> { self.host.list_projects() }
    fn create_template(&self, template: WorkflowTemplate) -> Result<WorkflowTemplate, String> { self.engine.create_template(template) }
    fn update_template(&self, template: WorkflowTemplate) -> Result<WorkflowTemplate, String> { self.engine.update_template(template) }
    fn duplicate_template(&self, template_id: &str, new_name: Option<String>) -> Result<WorkflowTemplate, String> { self.engine.duplicate_template(template_id, new_name) }
    fn delete_template(&self, template_id: &str) -> Result<(), String> { self.engine.delete_template(template_id) }
    fn start_run(&self, template_id: &str, project_id: &str, title: Option<String>, brief: String, overrides: Vec<WorkflowStepOverride>) -> Result<WorkflowRun, String> {
        self.engine.start_run(template_id, project_id, title, brief, overrides)
    }
    fn cancel_run(&self, run_id: &str) -> Result<WorkflowRun, String> { self.engine.cancel_run(run_id) }
    fn delete_run(&self, run_id: &str) -> Result<(), String> { self.engine.delete_run(run_id) }
    fn decide_gate(&self, run_id: &str, step_id: &str, approved: bool, note: Option<String>, skip_step_ids: Vec<String>, bounce_to_step_ids: Vec<String>) -> Result<WorkflowRun, String> {
        self.engine.decide_gate(run_id, step_id, approved, note, skip_step_ids, bounce_to_step_ids)
    }
    fn complete_signoff(&self, run_id: &str, step_id: &str, note: Option<String>, merge_worktrees: bool) -> Result<WorkflowRun, String> {
        self.engine.complete_signoff(run_id, step_id, note, merge_worktrees)
    }
    fn bounce_steps(&self, run_id: &str, target_step_ids: Vec<String>, reason: String, resume_existing: bool) -> Result<WorkflowRun, String> {
        self.engine.bounce_steps(run_id, target_step_ids, reason, resume_existing)
    }
    fn retry_step(&self, run_id: &str, step_id: &str, resume_existing: bool, feedback: Option<String>) -> Result<WorkflowRun, String> {
        self.engine.retry_step(run_id, step_id, resume_existing, feedback)
    }
    fn stop_step(&self, run_id: &str, step_id: &str) -> Result<WorkflowRun, String> { self.engine.stop_step(run_id, step_id) }
    fn list_artifacts(&self, run_id: &str) -> Result<Vec<WorkflowArtifactEntry>, String> { self.engine.list_artifacts(run_id) }
    fn read_artifact(&self, run_id: &str, step_id: &str, name: &str) -> Result<WorkflowArtifactContent, String> { self.engine.read_artifact(run_id, step_id, name) }
    fn write_artifact(&self, run_id: &str, step_id: &str, name: &str, content: &str) -> Result<WorkflowArtifactContent, String> { self.engine.write_artifact(run_id, step_id, name, content) }
    fn delete_artifact(&self, run_id: &str, step_id: &str, name: &str) -> Result<(), String> { self.engine.delete_artifact(run_id, step_id, name) }
    fn worktree_diff(&self, run_id: &str, step_id: &str) -> Result<WorkflowWorktreeDiff, String> { self.engine.worktree_diff(run_id, step_id) }
    fn worktree_merge(&self, run_id: &str, step_id: &str) -> Result<WorkflowWorktreeMergeResult, String> { self.engine.worktree_merge(run_id, step_id) }
    fn worktree_merge_all(&self, run_id: &str) -> Result<Vec<WorkflowWorktreeMergeResult>, String> { self.engine.worktree_merge_all(run_id) }
    fn worktree_clean(&self, run_id: &str, step_id: &str, force: bool) -> Result<WorkflowRun, String> { self.engine.worktree_clean(run_id, step_id, force) }
    fn worktree_clean_run(&self, run_id: &str, force: bool) -> Result<WorkflowRun, String> { self.engine.worktree_clean_run(run_id, force) }
}

/// No-op [`StepSessionHost`] for headless tests, smokes and dormant shells.
pub struct NoopStepHost {
    projects: Mutex<Vec<HostProjectSummary>>,
    models: Value,
}

impl NoopStepHost {
    pub fn new(projects: Vec<HostProjectSummary>) -> Self {
        Self {
            projects: Mutex::new(projects),
            models: json!({
                "pi": [{ "provider": "anthropic", "id": "claude-sonnet-4-5" }],
                "claude": [{ "id": "sonnet" }],
                "codex": [{ "id": "gpt-5.3-codex" }]
            }),
        }
    }

    pub fn empty() -> Self { Self::new(Vec::new()) }

    pub fn with_project(id: &str, name: &str, path: &str) -> Self {
        Self::new(vec![HostProjectSummary { id: id.into(), name: name.into(), path: path.into() }])
    }
}

impl StepSessionHost for NoopStepHost {
    fn launch_step_session(&self, _launch: &StepSessionLaunch) -> Result<(), String> { Ok(()) }
    fn send_step_prompt(&self, _tab_id: &str, _agent: &str, _text: &str) -> Result<(), String> { Ok(()) }
    fn stop_step_session(&self, _tab_id: &str, _reason: &str) -> Result<(), String> { Ok(()) }
    fn list_models(&self, _agent: Option<&str>) -> Value { self.models.clone() }
    fn list_projects(&self) -> Vec<HostProjectSummary> { self.projects.lock_or_recover().clone() }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-gpui-workflows-backend-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn noop_host_lists_configured_projects_and_models() {
        let host = NoopStepHost::with_project("p1", "Demo", "C:/work/demo");
        assert_eq!(host.list_projects().len(), 1);
        assert_eq!(host.list_projects()[0].path, "C:/work/demo");
        let models = host.list_models(None);
        assert!(models.get("pi").is_some());
        assert!(host.launch_step_session(&StepSessionLaunch {
            tab_id: "t".into(),
            session_id: "s".into(),
            agent: "pi".into(),
            cwd: ".".into(),
            provider: None,
            model: None,
            effort: None,
            permission: "default".into(),
            resume: false,
        }).is_ok());
        assert!(host.send_step_prompt("t", "pi", "hi").is_ok());
        assert!(host.stop_step_session("t", "test").is_ok());
    }

    #[test]
    fn engine_backend_exposes_builtin_templates_and_real_store() {
        let dir = temp_dir("engine");
        let host: Arc<dyn StepSessionHost> =
            Arc::new(NoopStepHost::with_project("p1", "Demo", "C:/work/demo"));
        let backend = EngineBackend::new(&dir, host, false);
        let snap = backend.snapshot().unwrap();
        assert!(snap.templates.iter().any(|t| t.id == "tpl_feature_pipeline"));
        assert_eq!(backend.projects().len(), 1);

        let tpl = backend
            .create_template(WorkflowTemplate {
                id: String::new(),
                name: "Test Template".into(),
                description: "d".into(),
                builtin: false,
                steps: vec![mt_plugin_workflows::types::WorkflowStepSpec {
                    id: "step".into(),
                    title: "Step".into(),
                    kind: mt_plugin_workflows::types::WorkflowStepKind::Agent,
                    deps: vec![],
                    role_prompt: "do".into(),
                    agent: "pi".into(),
                    provider: None,
                    model: None,
                    effort: None,
                    permission: "default".into(),
                    workspace_mode: Default::default(),
                    input_artifacts: vec![],
                    output_artifacts: vec![],
                    review_config: None,
                    extra: Default::default(),
                }],
                created_at: 0,
                updated_at: 0,
                extra: Default::default(),
            })
            .unwrap();
        assert!(!tpl.id.is_empty());
        let run = backend
            .start_run(&tpl.id, "p1", None, "brief".into(), vec![])
            .unwrap();
        assert_eq!(backend.snapshot().unwrap().runs.len(), 1);
        assert_eq!(run.steps_spec.len(), 1);

        backend
            .write_artifact(&run.id, "step", "out.md", "hello")
            .unwrap();
        assert_eq!(backend.list_artifacts(&run.id).unwrap().len(), 1);
        assert_eq!(
            backend.read_artifact(&run.id, "step", "out.md").unwrap().content,
            "hello"
        );
        backend.delete_artifact(&run.id, "step", "out.md").unwrap();
        assert!(backend.list_artifacts(&run.id).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
