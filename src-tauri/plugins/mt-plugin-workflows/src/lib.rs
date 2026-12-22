//! MultiTerminals Workflows plugin — reusable multi-agent DAG pipelines.

pub mod engine;
pub mod store;
pub mod templates;
pub mod types;
pub mod worktree;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use mt_host::host_spi::{
    register_step_session_observer, step_session_host,
};

use crate::engine::WorkflowEngine;

static ENGINE: OnceLock<Arc<WorkflowEngine>> = OnceLock::new();

pub fn init(data_dir: PathBuf, enabled: bool) {
    if let Some(existing) = ENGINE.get() {
        existing.set_enabled(enabled);
        return;
    }
    let Some(host) = step_session_host() else {
        mt_host::log::log(
            "workflows",
            "step_session_host not registered; skipping workflows plugin init",
            None,
        );
        return;
    };
    let engine = Arc::new(WorkflowEngine::new(&data_dir, host, true));
    engine.set_enabled(enabled);
    if ENGINE.set(Arc::clone(&engine)).is_ok() {
        register_step_session_observer(
            Arc::clone(&engine) as Arc<dyn mt_host::host_spi::StepSessionObserver>
        );
        mt_host::log::log("workflows", "workflows plugin initialized", None);
    } else if let Some(existing) = ENGINE.get() {
        existing.set_enabled(enabled);
    }
}

pub fn engine() -> Option<&'static Arc<WorkflowEngine>> {
    ENGINE.get()
}

pub fn set_enabled(enabled: bool) {
    if let Some(engine) = ENGINE.get() {
        engine.set_enabled(enabled);
    }
}

pub fn is_enabled() -> bool {
    ENGINE.get().is_some_and(|engine| engine.is_enabled())
}

pub fn shutdown() {
    if let Some(engine) = ENGINE.get() {
        engine.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use mt_host::host_spi::{
        HostProjectSummary, HostStepUsage, StepSessionHost, StepSessionLaunch, StepSessionObserver,
    };
    use serde_json::{json, Map, Value};

    use crate::engine::WorkflowEngine;
    use crate::store::WorkflowStore;
    use crate::templates::{builtin_templates, validate_template};
    use crate::types::{
        WorkflowBounceMode, WorkflowReviewConfig, WorkflowRunStatus, WorkflowStepKind,
        WorkflowStepOverride, WorkflowStepSpec, WorkflowStepStatus, WorkflowTemplate,
        WorkflowWorkspaceMode,
    };

    #[derive(Default)]
    struct MockHost {
        launches: Mutex<Vec<StepSessionLaunch>>,
        prompts: Mutex<Vec<(String, String)>>,
        stopped: Mutex<Vec<String>>,
        project_path: Option<String>,
    }

    impl StepSessionHost for MockHost {
        fn launch_step_session(&self, launch: &StepSessionLaunch) -> Result<(), String> {
            self.launches.lock().unwrap().push(launch.clone());
            Ok(())
        }

        fn send_step_prompt(&self, tab_id: &str, _agent: &str, text: &str) -> Result<(), String> {
            self.prompts
                .lock()
                .unwrap()
                .push((tab_id.to_string(), text.to_string()));
            Ok(())
        }

        fn stop_step_session(&self, tab_id: &str, _reason: &str) -> Result<(), String> {
            self.stopped.lock().unwrap().push(tab_id.to_string());
            Ok(())
        }

        fn list_models(&self, _agent: Option<&str>) -> Value {
            json!({
                "pi": [{ "provider": "anthropic", "id": "claude-sonnet-4-5" }],
                "claude": [{ "id": "sonnet" }],
                "codex": [{ "id": "gpt-5.3-codex" }]
            })
        }

        fn list_projects(&self) -> Vec<HostProjectSummary> {
            vec![HostProjectSummary {
                id: "proj_1".to_string(),
                name: "DemoRepo".to_string(),
                path: self
                    .project_path
                    .clone()
                    .unwrap_or_else(|| "C:/work/demo".to_string()),
            }]
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mt-workflows-test-{label}-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validates_dag_cycles_and_unknown_deps() {
        let mut tpl = builtin_templates(1)[0].clone();
        assert!(validate_template(&tpl).is_ok());

        // Introduce a cycle: plan -> review -> backend -> contract_gate -> plan.
        tpl.steps[0].deps.push("review".to_string());
        let err = validate_template(&tpl).unwrap_err();
        assert!(err.contains("cycle"), "unexpected err: {err}");

        // Unknown dep.
        tpl.steps[0].deps = vec!["does_not_exist".to_string()];
        let err = validate_template(&tpl).unwrap_err();
        assert!(err.contains("unknown dependency"), "unexpected err: {err}");
    }


    #[test]
    fn template_validation_uses_per_agent_effort_ladders() {
        let mut tpl = builtin_templates(1)[0].clone();
        tpl.id = "tpl_effort".to_string();
        tpl.builtin = false;
        tpl.steps.truncate(1);
        tpl.steps[0].deps.clear();
        tpl.steps[0].review_config = None;
        tpl.steps[0].agent = "codex".to_string();
        tpl.steps[0].effort = Some("max".to_string());

        let err = validate_template(&tpl).unwrap_err();
        assert!(err.contains("unsupported effort"), "unexpected err: {err}");
        assert!(err.contains("codex"), "unexpected err: {err}");

        // Codex xhigh is valid; Claude xhigh is valid; Pi supports off..max.
        tpl.steps[0].effort = Some("xhigh".to_string());
        assert!(validate_template(&tpl).is_ok());
        tpl.steps[0].agent = "claude".to_string();
        tpl.steps[0].effort = Some("xhigh".to_string());
        assert!(validate_template(&tpl).is_ok());
        tpl.steps[0].effort = Some("max".to_string());
        assert!(validate_template(&tpl).is_ok());
        tpl.steps[0].effort = Some("off".to_string());
        assert!(validate_template(&tpl).is_err());
        tpl.steps[0].agent = "pi".to_string();
        tpl.steps[0].effort = Some("off".to_string());
        assert!(validate_template(&tpl).is_ok());

        // Provider/model shape is validated per agent too.
        tpl.steps[0].agent = "claude".to_string();
        tpl.steps[0].provider = Some("anthropic".to_string());
        assert!(validate_template(&tpl).is_err());
        tpl.steps[0].agent = "pi".to_string();
        tpl.steps[0].provider = Some("anthropic".to_string());
        tpl.steps[0].model = None;
        assert!(validate_template(&tpl).is_err());
        tpl.steps[0].model = Some("claude-sonnet".to_string());
        assert!(validate_template(&tpl).is_ok());
    }

    #[test]
    fn start_run_revalidates_overrides_after_merge() {
        let dir = temp_dir("override-validation");
        let host = Arc::new(MockHost::default());
        let engine = WorkflowEngine::new(&dir, host.clone(), false);
        let mut tpl = builtin_templates(1)[0].clone();
        tpl.id = "tpl_override".to_string();
        tpl.builtin = false;
        tpl.steps.truncate(1);
        tpl.steps[0].deps.clear();
        tpl.steps[0].review_config = None;
        tpl.steps[0].provider = None;
        tpl.steps[0].model = None;
        tpl.steps[0].agent = "pi".to_string();
        tpl.steps[0].effort = Some("max".to_string());
        let step_id = tpl.steps[0].id.clone();
        engine.create_template(tpl).unwrap();
        let base = || WorkflowStepOverride {
            step_id: step_id.clone(),
            agent: None,
            provider: None,
            model: None,
            effort: None,
            permission: None,
            skipped: false,
        };

        // Invalid override agent rejected after merge.
        let mut ov = base();
        ov.agent = Some("unknown".to_string());
        let err = engine
            .start_run("tpl_override", "proj_1", None, "work".into(), vec![ov])
            .unwrap_err();
        assert!(err.contains("unsupported agent"), "unexpected err: {err}");

        // Override changing an agent without clearing a now-unsupported effort rejected.
        let ov = base();
        let mut ov_codex = ov.clone();
        ov_codex.agent = Some("codex".to_string());
        let err = engine
            .start_run(
                "tpl_override",
                "proj_1",
                None,
                "work".into(),
                vec![ov_codex],
            )
            .unwrap_err();
        assert!(err.contains("unsupported effort"), "unexpected err: {err}");

        // Invalid override effort rejected.
        let mut ov = base();
        ov.agent = Some("codex".to_string());
        ov.effort = Some("max".to_string());
        let err = engine
            .start_run("tpl_override", "proj_1", None, "work".into(), vec![ov])
            .unwrap_err();
        assert!(err.contains("unsupported effort"), "unexpected err: {err}");

        // Invalid override permission rejected.
        let mut ov = base();
        ov.permission = Some("admin".to_string());
        let err = engine
            .start_run("tpl_override", "proj_1", None, "work".into(), vec![ov])
            .unwrap_err();
        assert!(err.contains("unsupported permission"), "unexpected err: {err}");

        // Valid Claude + xhigh override passes and lands in the launch directive.
        let mut ov = base();
        ov.agent = Some("claude".to_string());
        ov.effort = Some("xhigh".to_string());
        let run = engine
            .start_run("tpl_override", "proj_1", None, "work".into(), vec![ov])
            .unwrap();
        assert_eq!(run.steps_spec[0].agent, "claude");
        assert_eq!(run.steps_spec[0].effort.as_deref(), Some("xhigh"));
        {
            let launches = host.launches.lock().unwrap();
            assert_eq!(launches.len(), 1);
            assert_eq!(launches[0].agent, "claude");
            assert_eq!(launches[0].effort.as_deref(), Some("xhigh"));
        }
        assert!(run.step_runs[0].status == WorkflowStepStatus::Running);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_artifact_path_traversal_and_reserved_names() {
        assert!(WorkflowStore::validate_artifact_name("../secret.txt").is_err());
        assert!(WorkflowStore::validate_artifact_name("C:/windows/win.ini").is_err());
        assert!(WorkflowStore::validate_artifact_name("CON.md").is_err());
        assert!(WorkflowStore::validate_artifact_name("contract.md").is_ok());
        assert!(WorkflowStore::validate_artifact_name("sub/spec.md").is_ok());
    }

    #[test]
    fn full_feature_pipeline_gate_skip_parallel_bounce_and_signoff() {
        let dir = temp_dir("pipeline");
        let host = Arc::new(MockHost::default());
        let engine = WorkflowEngine::new(&dir, host.clone(), false);

        // Start Feature Pipeline with custom model overrides on different agents.
        let run = engine
            .start_run(
                "tpl_feature_pipeline",
                "proj_1",
                Some("Add billing export".to_string()),
                "Implement CSV export endpoint and UI button.".to_string(),
                vec![
                    WorkflowStepOverride {
                        step_id: "plan".to_string(),
                        agent: Some("claude".to_string()),
                        provider: None,
                        model: Some("opus".to_string()),
                        effort: Some("high".to_string()),
                        permission: None,
                        skipped: false,
                    },
                    WorkflowStepOverride {
                        step_id: "backend".to_string(),
                        agent: Some("codex".to_string()),
                        provider: None,
                        model: Some("gpt-5.3-codex".to_string()),
                        effort: Some("medium".to_string()),
                        permission: None,
                        skipped: false,
                    },
                ],
            )
            .unwrap();

        assert_eq!(run.status, WorkflowRunStatus::Running);
        let plan_step = run.step_runs.iter().find(|s| s.step_id == "plan").unwrap();
        assert_eq!(plan_step.status, WorkflowStepStatus::Running);
        let plan_tab = plan_step.active_tab_id.clone().unwrap();

        {
            let launches = host.launches.lock().unwrap();
            assert_eq!(launches.len(), 1);
            assert_eq!(launches[0].agent, "claude");
            assert_eq!(launches[0].model.as_deref(), Some("opus"));
            assert!(!launches[0].resume);
            assert!(mt_host::is_uuid(&launches[0].session_id));
        }

        // Planner writes contract artifact and finishes.
        engine
            .write_artifact(&run.id, "plan", "contract.md", "# Contract v1\nGET /export")
            .unwrap();
        engine.on_step_activity(
            &plan_tab,
            Some(HostStepUsage {
                input_tokens: 100,
                output_tokens: 50,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                total_tokens: 150,
            }),
            Some(0.02),
        );
        engine.on_step_turn_end(&plan_tab, "Plan & contract ready.", false, false);

        // Run should pause at contract_gate!
        let snap = engine.snapshot();
        let cur = snap.runs.iter().find(|r| r.id == run.id).unwrap();
        assert_eq!(cur.status, WorkflowRunStatus::WaitingGate);
        let gate = cur.step_runs.iter().find(|s| s.step_id == "contract_gate").unwrap();
        assert_eq!(gate.status, WorkflowStepStatus::WaitingGate);

        // Approve gate while skipping `tests` branch -> should launch backend & frontend in parallel!
        let after_gate = engine
            .decide_gate(
                &run.id,
                "contract_gate",
                true,
                Some("Contract looks good".to_string()),
                vec!["tests".to_string()],
                vec![],
            )
            .unwrap();
        assert_eq!(after_gate.status, WorkflowRunStatus::Running);
        let be = after_gate.step_runs.iter().find(|s| s.step_id == "backend").unwrap();
        assert!(mt_host::is_uuid(be.session_id.as_deref().unwrap()));
        let fe = after_gate.step_runs.iter().find(|s| s.step_id == "frontend").unwrap();
        let ts = after_gate.step_runs.iter().find(|s| s.step_id == "tests").unwrap();
        assert_eq!(be.status, WorkflowStepStatus::Running);
        assert_eq!(fe.status, WorkflowStepStatus::Running);
        assert_eq!(ts.status, WorkflowStepStatus::Skipped);

        // Verify contract artifact was injected into Backend's prompt.
        let be_tab = be.active_tab_id.clone().unwrap();
        let fe_tab = fe.active_tab_id.clone().unwrap();
        {
            let prompts = host.prompts.lock().unwrap();
            let be_prompt = prompts.iter().find(|(t, _)| t == &be_tab).unwrap();
            assert!(be_prompt.1.contains("# Contract v1"));
            assert!(be_prompt.1.contains("GET /export"));
        }

        // Complete both parallel steps -> Review should auto-launch.
        engine.on_step_turn_end(&be_tab, "Backend done", false, false);
        engine.on_step_turn_end(&fe_tab, "Frontend done", false, false);

        let after_impl = engine
            .snapshot()
            .runs
            .into_iter()
            .find(|r| r.id == run.id)
            .unwrap();
        let rev = after_impl.step_runs.iter().find(|s| s.step_id == "review").unwrap();
        assert_eq!(rev.status, WorkflowStepStatus::Running);
        let rev_tab = rev.active_tab_id.clone().unwrap();
        engine.on_step_turn_end(&rev_tab, "Found 1 bug in backend", false, false);

        // Now bounce ONLY backend back (frontend & tests must stay green/skipped!).
        let bounced = engine
            .bounce_steps(
                &run.id,
                vec!["backend".to_string()],
                "Missing 409 check on duplicate export".to_string(),
                true,
            )
            .unwrap();
        let be2 = bounced.step_runs.iter().find(|s| s.step_id == "backend").unwrap();
        let fe2 = bounced.step_runs.iter().find(|s| s.step_id == "frontend").unwrap();
        let rev2 = bounced.step_runs.iter().find(|s| s.step_id == "review").unwrap();
        assert_eq!(be2.status, WorkflowStepStatus::Running);
        assert_eq!(be2.attempt, 2);
        assert_eq!(fe2.status, WorkflowStepStatus::Completed);
        assert_eq!(rev2.status, WorkflowStepStatus::Pending);

        // Verify resume=true reused original session_id and injected revision feedback.
        let be2_tab = be2.active_tab_id.clone().unwrap();
        {
            let launches = host.launches.lock().unwrap();
            let l = launches.iter().find(|x| x.tab_id == be2_tab).unwrap();
            assert!(l.resume);
            assert_eq!(l.session_id, be.session_id.clone().unwrap());
            let prompts = host.prompts.lock().unwrap();
            let p = prompts.iter().find(|(t, _)| t == &be2_tab).unwrap();
            assert!(p.1.contains("Missing 409 check"));
        }

        // Finish backend v2 -> review v2 -> signoff -> Completed!
        engine.on_step_turn_end(&be2_tab, "Fixed 409 check", false, false);
        let rev2_tab = engine
            .snapshot()
            .runs
            .into_iter()
            .find(|r| r.id == run.id)
            .unwrap()
            .step_runs
            .into_iter()
            .find(|s| s.step_id == "review")
            .unwrap()
            .active_tab_id
            .unwrap();
        engine.on_step_turn_end(&rev2_tab, "LGTM", false, false);

        let before_signoff = engine
            .snapshot()
            .runs
            .into_iter()
            .find(|r| r.id == run.id)
            .unwrap();
        assert_eq!(before_signoff.status, WorkflowRunStatus::WaitingSignoff);

        let done = engine
            .complete_signoff(&run.id, "signoff", Some("Shipped".to_string()), false)
            .unwrap();
        assert_eq!(done.status, WorkflowRunStatus::Completed);
        assert!(done.finished_at.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_bounce_respects_max_bounces_guardrail() {
        let dir = temp_dir("auto-bounce");
        let host = Arc::new(MockHost::default());
        let engine = WorkflowEngine::new(&dir, host.clone(), false);

        let tpl = WorkflowTemplate {
            id: "tpl_auto".to_string(),
            name: "Auto Bounce Test".to_string(),
            description: String::new(),
            builtin: false,
            steps: vec![
                WorkflowStepSpec {
                    id: "impl".to_string(),
                    title: "Implement".to_string(),
                    kind: WorkflowStepKind::Agent,
                    deps: vec![],
                    role_prompt: String::new(),
                    agent: "pi".to_string(),
                    provider: None,
                    model: None,
                    effort: None,
                    permission: "default".to_string(),
                    workspace_mode: WorkflowWorkspaceMode::Shared,
                    input_artifacts: vec![],
                    output_artifacts: vec![],
                    review_config: None,
                    extra: Map::new(),
                },
                WorkflowStepSpec {
                    id: "review".to_string(),
                    title: "Review".to_string(),
                    kind: WorkflowStepKind::Agent,
                    deps: vec!["impl".to_string()],
                    role_prompt: String::new(),
                    agent: "pi".to_string(),
                    provider: None,
                    model: None,
                    effort: None,
                    permission: "default".to_string(),
                    workspace_mode: WorkflowWorkspaceMode::ReadonlyArtifacts,
                    input_artifacts: vec![],
                    output_artifacts: vec!["verdict.json".to_string()],
                    review_config: Some(WorkflowReviewConfig {
                        bounce_targets: vec!["impl".to_string()],
                        mode: WorkflowBounceMode::Auto,
                        max_bounces: 1,
                    }),
                    extra: Map::new(),
                },
            ],
            created_at: 0,
            updated_at: 0,
            extra: Map::new(),
        };
        engine.create_template(tpl).unwrap();

        let run = engine
            .start_run("tpl_auto", "proj_1", None, "Do work".to_string(), vec![])
            .unwrap();
        let impl1 = run.step_runs[0].active_tab_id.clone().unwrap();
        engine.on_step_turn_end(&impl1, "done v1", false, false);

        // Review writes reject verdict -> should auto-bounce impl once!
        engine
            .write_artifact(
                &run.id,
                "review",
                "verdict.json",
                r#"{"decision":"reject","summary":"bad","bounceTo":[{"stepId":"impl","reason":"fix edge case"}]}"#,
            )
            .unwrap();
        let rev1 = engine.snapshot().runs[0].step_runs[1]
            .active_tab_id
            .clone()
            .unwrap();
        engine.on_step_turn_end(&rev1, "rejected", false, false);

        let mid = engine.snapshot().runs[0].clone();
        assert_eq!(mid.step_runs[0].status, WorkflowStepStatus::Running);
        assert_eq!(mid.step_runs[0].attempt, 2);
        assert_eq!(mid.step_runs[1].bounce_count, 1);

        // Second rejection hits max_bounces=1 -> must stop bouncing instead of looping forever!
        let impl2 = mid.step_runs[0].active_tab_id.clone().unwrap();
        engine.on_step_turn_end(&impl2, "done v2", false, false);
        let rev2 = engine.snapshot().runs[0].step_runs[1]
            .active_tab_id
            .clone()
            .unwrap();
        engine.on_step_turn_end(&rev2, "still rejected", false, false);

        let end = engine.snapshot().runs[0].clone();
        assert_eq!(end.status, WorkflowRunStatus::Completed);
        assert_eq!(end.step_runs[0].attempt, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_marks_running_steps_interrupted_without_silent_rerun() {
        let dir = temp_dir("restart");
        let host = Arc::new(MockHost::default());
        let run_id = {
            let engine = WorkflowEngine::new(&dir, host.clone(), false);
            let run = engine
                .start_run(
                    "tpl_bugfix_review",
                    "proj_1",
                    Some("Crash fix".to_string()),
                    "Fix panic".to_string(),
                    vec![],
                )
                .unwrap();
            run.id
        };

        // Reload engine from disk -> running step becomes interrupted, zero automatic launches.
        let host2 = Arc::new(MockHost::default());
        let engine2 = WorkflowEngine::new(&dir, host2.clone(), false);
        assert!(host2.launches.lock().unwrap().is_empty());
        let loaded = engine2
            .snapshot()
            .runs
            .into_iter()
            .find(|r| r.id == run_id)
            .unwrap();
        assert_eq!(loaded.status, WorkflowRunStatus::Interrupted);
        assert_eq!(loaded.step_runs[0].status, WorkflowStepStatus::Interrupted);

        // Explicit retry resumes the interrupted step cleanly.
        let resumed = engine2.retry_step(&run_id, "diagnose", true, None).unwrap();
        assert_eq!(resumed.status, WorkflowRunStatus::Running);
        assert_eq!(resumed.step_runs[0].status, WorkflowStepStatus::Running);
        assert_eq!(host2.launches.lock().unwrap().len(), 1);
        assert!(host2.launches.lock().unwrap()[0].resume);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workflow_steps_use_uuid_sessions_and_restart_legacy_non_uuid_claude_ids_fresh() {
        let dir = temp_dir("session-ids");
        let host = Arc::new(MockHost::default());
        let run_id = {
            let engine = WorkflowEngine::new(&dir, host.clone(), false);
            let run = engine
                .start_run(
                    "tpl_bugfix_review",
                    "proj_1",
                    Some("Crash fix".to_string()),
                    "Fix panic".to_string(),
                    vec![WorkflowStepOverride {
                        step_id: "diagnose".to_string(),
                        agent: Some("claude".to_string()),
                        provider: None,
                        model: None,
                        effort: None,
                        permission: None,
                        skipped: false,
                    }],
                )
                .unwrap();
            {
                let launches = host.launches.lock().unwrap();
                assert_eq!(launches.len(), 1);
                assert_eq!(launches[0].agent, "claude");
                assert!(!launches[0].resume);
                assert!(mt_host::is_uuid(&launches[0].session_id));
            }
            run.id
        };

        // Simulate a run saved by the buggy build with a synthetic non-UUID Claude session id.
        let store = WorkflowStore::new(&dir);
        let mut runs = store.load_runs();
        let saved = runs.iter_mut().find(|r| r.id == run_id).unwrap();
        assert_eq!(saved.step_runs[0].step_id, "diagnose");
        saved.step_runs[0].session_id = Some("wfs_run_legacy_diagnose".to_string());
        store.save_run(saved).unwrap();
        drop(runs);

        let host2 = Arc::new(MockHost::default());
        let engine2 = WorkflowEngine::new(&dir, host2.clone(), false);
        let resumed = engine2.retry_step(&run_id, "diagnose", true, None).unwrap();
        let uuid = resumed.step_runs[0].session_id.clone().unwrap();
        assert!(mt_host::is_uuid(&uuid));
        assert_ne!(uuid, "wfs_run_legacy_diagnose");
        {
            let launches = host2.launches.lock().unwrap();
            assert_eq!(launches.len(), 1);
            assert!(!launches[0].resume, "invalid legacy id must start a new session");
            assert_eq!(launches[0].session_id, uuid);
        }
        drop(engine2);

        // A stored valid UUID is still resumed on the next retry.
        let host3 = Arc::new(MockHost::default());
        let engine3 = WorkflowEngine::new(&dir, host3.clone(), false);
        engine3.retry_step(&run_id, "diagnose", true, None).unwrap();
        {
            let launches = host3.launches.lock().unwrap();
            assert_eq!(launches.len(), 1);
            assert!(launches[0].resume);
            assert_eq!(launches[0].session_id, uuid);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn review_verdict_persists_and_signoff_merges_worktrees() {
        let dir = temp_dir("signoff-merge");
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init"]);
        run_git(&["config", "user.name", "Test User"]);
        run_git(&["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("app.txt"), "base\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "initial"]);

        let host = Arc::new(MockHost {
            project_path: Some(repo.to_string_lossy().to_string()),
            ..Default::default()
        });
        let engine = WorkflowEngine::new(&dir.join("data"), host.clone(), false);

        let tpl = WorkflowTemplate {
            id: "tpl_wt_signoff".to_string(),
            name: "Worktree Signoff Test".to_string(),
            description: String::new(),
            builtin: false,
            steps: vec![
                WorkflowStepSpec {
                    id: "impl".to_string(),
                    title: "Implement".to_string(),
                    kind: WorkflowStepKind::Agent,
                    deps: vec![],
                    role_prompt: String::new(),
                    agent: "pi".to_string(),
                    provider: None,
                    model: None,
                    effort: None,
                    permission: "default".to_string(),
                    workspace_mode: WorkflowWorkspaceMode::Worktree,
                    input_artifacts: vec![],
                    output_artifacts: vec![],
                    review_config: None,
                    extra: Map::new(),
                },
                WorkflowStepSpec {
                    id: "review".to_string(),
                    title: "Review".to_string(),
                    kind: WorkflowStepKind::Agent,
                    deps: vec!["impl".to_string()],
                    role_prompt: String::new(),
                    agent: "pi".to_string(),
                    provider: None,
                    model: None,
                    effort: None,
                    permission: "default".to_string(),
                    workspace_mode: WorkflowWorkspaceMode::ReadonlyArtifacts,
                    input_artifacts: vec![],
                    output_artifacts: vec!["verdict.json".to_string()],
                    review_config: Some(WorkflowReviewConfig {
                        bounce_targets: vec!["impl".to_string()],
                        mode: WorkflowBounceMode::Manual,
                        max_bounces: 2,
                    }),
                    extra: Map::new(),
                },
                WorkflowStepSpec {
                    id: "signoff".to_string(),
                    title: "Sign-off".to_string(),
                    kind: WorkflowStepKind::Signoff,
                    deps: vec!["review".to_string()],
                    role_prompt: String::new(),
                    agent: "pi".to_string(),
                    provider: None,
                    model: None,
                    effort: None,
                    permission: "default".to_string(),
                    workspace_mode: WorkflowWorkspaceMode::Shared,
                    input_artifacts: vec![],
                    output_artifacts: vec![],
                    review_config: None,
                    extra: Map::new(),
                },
            ],
            created_at: 0,
            updated_at: 0,
            extra: Map::new(),
        };
        engine.create_template(tpl).unwrap();

        let run = engine
            .start_run("tpl_wt_signoff", "proj_1", None, "Ship feature".to_string(), vec![])
            .unwrap();
        let impl_step = run.step_runs.iter().find(|s| s.step_id == "impl").unwrap();
        let wt_path = impl_step.worktree.as_ref().expect("worktree created").path.clone();
        std::fs::write(PathBuf::from(&wt_path).join("app.txt"), "base\nfeature\n").unwrap();
        engine.on_step_turn_end(impl_step.active_tab_id.as_deref().unwrap(), "done", false, false);

        // Reviewer writes fenced verdict.json with reject in Manual mode -> verdict must persist!
        engine
            .write_artifact(
                &run.id,
                "review",
                "verdict.json",
                "```json\n{\"decision\":\"reject\",\"summary\":\"Needs fix\",\"bounceTo\":[{\"stepId\":\"impl\",\"reason\":\"fix bug\"}]}\n```",
            )
            .unwrap();
        let rev_tab = engine.snapshot().runs[0]
            .step_runs
            .iter()
            .find(|s| s.step_id == "review")
            .unwrap()
            .active_tab_id
            .clone()
            .unwrap();
        engine.on_step_turn_end(&rev_tab, "review done", false, false);

        let waiting = engine.snapshot().runs[0].clone();
        assert_eq!(waiting.status, WorkflowRunStatus::WaitingSignoff);
        let rev_done = waiting.step_runs.iter().find(|s| s.step_id == "review").unwrap();
        let verdict = rev_done.review_verdict.as_ref().expect("review_verdict persisted");
        assert_eq!(verdict.decision, "reject");
        assert_eq!(verdict.bounce_to.len(), 1);
        assert_eq!(verdict.bounce_to[0].step_id, "impl");

        // Dirty main repo -> signoff with merge_worktrees=true must refuse and stay WaitingSignoff!
        std::fs::write(repo.join("untracked.tmp"), "dirty").unwrap();
        let err = engine
            .complete_signoff(&run.id, "signoff", Some("Try merge".to_string()), true)
            .unwrap_err();
        assert!(err.contains("uncommitted changes"), "unexpected err: {err}");
        assert_eq!(engine.snapshot().runs[0].status, WorkflowRunStatus::WaitingSignoff);
        std::fs::remove_file(repo.join("untracked.tmp")).unwrap();

        // Clean main repo -> signoff with merge_worktrees=true merges worktree AND completes run!
        let done = engine
            .complete_signoff(&run.id, "signoff", Some("Merged & shipped".to_string()), true)
            .unwrap();
        assert_eq!(done.status, WorkflowRunStatus::Completed);
        assert!(done.step_runs[0].worktree.as_ref().unwrap().merged);
        assert!(std::fs::read_to_string(repo.join("app.txt"))
            .unwrap()
            .contains("feature"));

        // Clean run also cleans tracked + any orphan agent-created worktree.
        let wt_root = PathBuf::from(&done.run_dir).join("worktrees");
        let orphan_wt = crate::worktree::create_step_worktree(
            &repo.to_string_lossy(),
            &wt_root,
            &run.id,
            "review-merge",
        )
        .unwrap();
        assert!(PathBuf::from(&orphan_wt.path).exists());
        let cleaned = engine.worktree_clean_run(&run.id, false).unwrap();
        assert!(cleaned.step_runs[0].worktree.as_ref().unwrap().cleaned);
        assert!(!PathBuf::from(&orphan_wt.path).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn artifact_delete_removes_file_and_updates_step_list() {
        let dir = temp_dir("artifact-delete");
        let host = Arc::new(MockHost::default());
        let engine = WorkflowEngine::new(&dir, host, false);
        let run = engine
            .start_run(
                "tpl_bugfix_review",
                "proj_1",
                Some("Docs".to_string()),
                "Write docs".to_string(),
                vec![],
            )
            .unwrap();
        engine
            .write_artifact(&run.id, "diagnose", "diagnosis.md", "# Root cause")
            .unwrap();
        assert_eq!(
            engine.list_artifacts(&run.id).unwrap().len(),
            1
        );
        assert!(engine.read_artifact(&run.id, "diagnose", "diagnosis.md").is_ok());

        engine.delete_artifact(&run.id, "diagnose", "diagnosis.md").unwrap();
        assert!(engine.list_artifacts(&run.id).unwrap().is_empty());
        assert!(engine.read_artifact(&run.id, "diagnose", "diagnosis.md").is_err());
        assert!(engine.delete_artifact(&run.id, "diagnose", "../escape.md").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_enabled_false_stops_active_steps_and_blocks_new_runs() {
        let dir = temp_dir("enable-disable");
        let host = Arc::new(MockHost::default());
        let engine = WorkflowEngine::new(&dir, Arc::clone(&host) as Arc<dyn StepSessionHost>, false);
        assert!(engine.is_enabled());

        let run = engine
            .start_run(
                "tpl_bugfix_review",
                "proj_1",
                Some("Disable test".to_string()),
                "Investigate".to_string(),
                vec![],
            )
            .unwrap();
        let tab_id = run.step_runs[0].active_tab_id.clone().expect("running step active_tab_id");

        engine.set_enabled(false);
        assert!(!engine.is_enabled());
        assert!(
            host.stopped.lock().unwrap().iter().any(|t| t == &tab_id),
            "disabling workflows must stop active step sessions"
        );
        let err = engine
            .start_run(
                "tpl_bugfix_review",
                "proj_1",
                Some("Blocked".to_string()),
                "Should fail".to_string(),
                vec![],
            )
            .unwrap_err();
        assert!(err.contains("disabled"), "unexpected err: {err}");

        engine.set_enabled(true);
        assert!(engine.is_enabled());
        assert!(engine
            .start_run(
                "tpl_bugfix_review",
                "proj_1",
                Some("Re-enabled".to_string()),
                "Should work".to_string(),
                vec![],
            )
            .is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn global_init_registers_step_observer_and_emits_changed_on_step_turn_end() {
        struct RecordingEmitter(Arc<Mutex<Vec<(String, String, Value)>>>);
        impl mt_host::host_spi::PluginEventEmitter for RecordingEmitter {
            fn emit(&self, plugin_id: &str, event: &str, payload: Value) {
                self.0
                    .lock()
                    .unwrap()
                    .push((plugin_id.to_string(), event.to_string(), payload));
            }
        }

        let dir = temp_dir("global-init-observer");
        let events = Arc::new(Mutex::new(Vec::new()));
        let host = Arc::new(MockHost::default());
        mt_host::host_spi::register_plugin_event_emitter(Arc::new(RecordingEmitter(Arc::clone(
            &events,
        ))));
        mt_host::host_spi::register_step_session_host(
            Arc::clone(&host) as Arc<dyn StepSessionHost>,
        );

        // Initialize disabled first, then live-enable via init / set_enabled to
        // verify the single process-global engine & observer stay registered.
        crate::init(dir.clone(), false);
        assert!(!crate::is_enabled());
        crate::set_enabled(true);
        assert!(crate::is_enabled());

        let engine = crate::engine().expect("global workflow engine registered");
        let run = engine
            .start_run(
                "tpl_bugfix_review",
                "proj_1",
                Some("Live observer test".to_string()),
                "Fix bug".to_string(),
                vec![],
            )
            .unwrap();
        let tab_id = run.step_runs[0]
            .active_tab_id
            .clone()
            .expect("first step tab_id");

        mt_host::host_spi::on_step_turn_end(&tab_id, "Root cause found.", false, false);

        let snap = engine.snapshot();
        let updated_run = snap.runs.iter().find(|r| r.id == run.id).expect("run exists");
        let diagnose = updated_run
            .step_runs
            .iter()
            .find(|s| s.step_id == "diagnose")
            .expect("diagnose step");
        assert_eq!(diagnose.status, WorkflowStepStatus::Completed);

        let recorded = events.lock().unwrap();
        assert!(
            recorded
                .iter()
                .any(|(p, e, _)| p == "workflows" && e == "changed"),
            "expected workflows:changed plugin event, got: {recorded:?}"
        );

        crate::shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_store_quarantines_corrupt_files_and_preserves_historical_json_compat() {
        let dir = temp_dir("json-store-compat");
        let store = WorkflowStore::new(&dir);

        // 1. Corrupt templates.json is quarantined to templates.json.bad-* and recovers builtins.
        let tpl_path = store.templates_path();
        std::fs::create_dir_all(tpl_path.parent().unwrap()).unwrap();
        std::fs::write(&tpl_path, "{ not valid json").unwrap();

        let host = Arc::new(MockHost::default());
        let engine = WorkflowEngine::new(&dir, Arc::clone(&host) as Arc<dyn StepSessionHost>, false);
        assert!(engine.snapshot().templates.len() >= 3);
        let quarantined_tpl = std::fs::read_dir(tpl_path.parent().unwrap())
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("templates.json.bad-"));
        assert!(quarantined_tpl, "expected corrupt templates.json to be quarantined");

        // 2. Historical envelope with one malformed template entry + unknown extra field stays compatible.
        let historical = json!({
            "version": 1,
            "templates": [
                { "bad": true },
                {
                    "id": "tpl_legacy",
                    "name": "Legacy Flow",
                    "description": "From older build",
                    "builtin": false,
                    "steps": [{
                        "id": "step_a",
                        "title": "Step A",
                        "kind": "agent",
                        "deps": [],
                        "rolePrompt": "Do work",
                        "agent": "pi",
                        "permission": "default",
                        "workspaceMode": "shared",
                        "inputArtifacts": [],
                        "outputArtifacts": [],
                        "legacyStepFlag": 42
                    }],
                    "createdAt": 100,
                    "updatedAt": 200,
                    "legacyTopFlag": "kept"
                }
            ]
        });
        std::fs::write(&tpl_path, serde_json::to_string_pretty(&historical).unwrap()).unwrap();
        let loaded = store.load_templates();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "tpl_legacy");
        assert_eq!(loaded[0].extra.get("legacyTopFlag").and_then(Value::as_str), Some("kept"));
        assert_eq!(loaded[0].steps[0].extra.get("legacyStepFlag").and_then(Value::as_i64), Some(42));

        // 3. Corrupt run.json is quarantined without dropping valid sibling runs.
        let bad_run_file = store.run_file("wfr_corrupt");
        std::fs::create_dir_all(bad_run_file.parent().unwrap()).unwrap();
        std::fs::write(&bad_run_file, "{broken").unwrap();
        let valid_run = engine
            .start_run("tpl_bugfix_review", "proj_1", Some("Valid".into()), "Brief".into(), vec![])
            .unwrap();
        let loaded_runs = store.load_runs();
        assert_eq!(loaded_runs.len(), 1);
        assert_eq!(loaded_runs[0].id, valid_run.id);
        let quarantined_run = std::fs::read_dir(bad_run_file.parent().unwrap())
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("run.json.bad-"));
        assert!(quarantined_run, "expected corrupt run.json to be quarantined");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
