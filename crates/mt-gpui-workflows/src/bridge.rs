//! Worker-thread bridge for running blocking workflow backend calls off the
//! GPUI foreground thread, built on [`mt_gpui_ui::bridge::ChannelBridge`].

use std::sync::Arc;

use mt_gpui_ui::bridge::{BridgePump, ChannelBridge};

use crate::actions::{execute_action, ActionOutcome, WorkflowsAction};
use crate::backend::WorkflowsBackend;

/// Cloneable receiver for the GPUI pump task.
pub type WorkflowsPump = BridgePump<ActionOutcome>;

/// Thin wrapper over [`ChannelBridge<ActionOutcome>`] adding typed action dispatch.
#[derive(Clone, Default)]
pub struct WorkflowsBridge {
    inner: ChannelBridge<ActionOutcome>,
}

impl WorkflowsBridge {
    pub fn new() -> Self {
        Self { inner: ChannelBridge::new() }
    }

    pub fn pump(&self) -> WorkflowsPump {
        self.inner.pump()
    }

    pub fn sender(&self) -> flume::Sender<ActionOutcome> {
        self.inner.sender()
    }

    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    pub fn close(&self) {
        self.inner.close();
    }

    /// Spawn one action on a worker thread. Returns `false` if closed or the
    /// thread could not be started.
    pub fn spawn_action(
        &self,
        backend: Arc<dyn WorkflowsBackend>,
        action: WorkflowsAction,
    ) -> bool {
        self.inner.spawn_thread("mt-gpui-workflows-action", move || {
            execute_action(backend.as_ref(), &action)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::backend::{EngineBackend, NoopStepHost};
    use crate::state::empty_snapshot;
    use mt_host::host_spi::StepSessionHost;

    struct EmptyBackend;

    impl WorkflowsBackend for EmptyBackend {
        fn snapshot(&self) -> Result<mt_plugin_workflows::types::WorkflowSnapshot, String> {
            Ok(empty_snapshot())
        }
        fn models(&self, _agent: Option<&str>) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({}))
        }
        fn projects(&self) -> Vec<mt_host::host_spi::HostProjectSummary> {
            Vec::new()
        }
        fn create_template(
            &self,
            _t: mt_plugin_workflows::types::WorkflowTemplate,
        ) -> Result<mt_plugin_workflows::types::WorkflowTemplate, String> {
            Err("unused".into())
        }
        fn update_template(
            &self,
            _t: mt_plugin_workflows::types::WorkflowTemplate,
        ) -> Result<mt_plugin_workflows::types::WorkflowTemplate, String> {
            Err("unused".into())
        }
        fn duplicate_template(
            &self,
            _id: &str,
            _name: Option<String>,
        ) -> Result<mt_plugin_workflows::types::WorkflowTemplate, String> {
            Err("unused".into())
        }
        fn delete_template(&self, _id: &str) -> Result<(), String> {
            Err("unused".into())
        }
        fn start_run(
            &self,
            _tpl: &str,
            _proj: &str,
            _title: Option<String>,
            _brief: String,
            _overrides: Vec<mt_plugin_workflows::types::WorkflowStepOverride>,
        ) -> Result<mt_plugin_workflows::types::WorkflowRun, String> {
            Err("unused".into())
        }
        fn cancel_run(&self, _id: &str) -> Result<mt_plugin_workflows::types::WorkflowRun, String> {
            Err("unused".into())
        }
        fn delete_run(&self, _id: &str) -> Result<(), String> {
            Err("unused".into())
        }
        fn decide_gate(
            &self,
            _r: &str,
            _s: &str,
            _a: bool,
            _n: Option<String>,
            _sk: Vec<String>,
            _b: Vec<String>,
        ) -> Result<mt_plugin_workflows::types::WorkflowRun, String> {
            Err("unused".into())
        }
        fn complete_signoff(
            &self,
            _r: &str,
            _s: &str,
            _n: Option<String>,
            _m: bool,
        ) -> Result<mt_plugin_workflows::types::WorkflowRun, String> {
            Err("unused".into())
        }
        fn bounce_steps(
            &self,
            _r: &str,
            _t: Vec<String>,
            _reason: String,
            _resume: bool,
        ) -> Result<mt_plugin_workflows::types::WorkflowRun, String> {
            Err("unused".into())
        }
        fn retry_step(
            &self,
            _r: &str,
            _s: &str,
            _resume: bool,
            _f: Option<String>,
        ) -> Result<mt_plugin_workflows::types::WorkflowRun, String> {
            Err("unused".into())
        }
        fn stop_step(
            &self,
            _r: &str,
            _s: &str,
        ) -> Result<mt_plugin_workflows::types::WorkflowRun, String> {
            Err("unused".into())
        }
        fn list_artifacts(
            &self,
            _id: &str,
        ) -> Result<Vec<mt_plugin_workflows::types::WorkflowArtifactEntry>, String> {
            Ok(Vec::new())
        }
        fn read_artifact(
            &self,
            _r: &str,
            _s: &str,
            _n: &str,
        ) -> Result<mt_plugin_workflows::types::WorkflowArtifactContent, String> {
            Err("unused".into())
        }
        fn write_artifact(
            &self,
            _r: &str,
            _s: &str,
            _n: &str,
            _c: &str,
        ) -> Result<mt_plugin_workflows::types::WorkflowArtifactContent, String> {
            Err("unused".into())
        }
        fn delete_artifact(&self, _r: &str, _s: &str, _n: &str) -> Result<(), String> {
            Err("unused".into())
        }
        fn worktree_diff(
            &self,
            _r: &str,
            _s: &str,
        ) -> Result<mt_plugin_workflows::types::WorkflowWorktreeDiff, String> {
            Err("unused".into())
        }
        fn worktree_merge(
            &self,
            _r: &str,
            _s: &str,
        ) -> Result<mt_plugin_workflows::types::WorkflowWorktreeMergeResult, String> {
            Err("unused".into())
        }
        fn worktree_merge_all(
            &self,
            _r: &str,
        ) -> Result<Vec<mt_plugin_workflows::types::WorkflowWorktreeMergeResult>, String> {
            Ok(Vec::new())
        }
        fn worktree_clean(
            &self,
            _r: &str,
            _s: &str,
            _force: bool,
        ) -> Result<mt_plugin_workflows::types::WorkflowRun, String> {
            Err("unused".into())
        }
        fn worktree_clean_run(
            &self,
            _r: &str,
            _force: bool,
        ) -> Result<mt_plugin_workflows::types::WorkflowRun, String> {
            Err("unused".into())
        }
    }

    #[test]
    fn bridge_delivers_action_outcome_from_worker_thread() {
        let bridge = WorkflowsBridge::new();
        let pump = bridge.pump();
        let backend: Arc<dyn WorkflowsBackend> = Arc::new(EmptyBackend);
        assert!(bridge.spawn_action(backend, WorkflowsAction::Refresh));
        let outcome = futures_lite_block_on(pump.recv_async()).unwrap();
        assert!(matches!(outcome.action, WorkflowsAction::Refresh));
        assert!(matches!(outcome.result, Ok(crate::actions::ActionData::Snapshot(_))));
        assert!(pump.drain().is_empty());
    }

    #[test]
    fn bridge_pump_reports_closed_when_no_senders_remain() {
        let bridge = WorkflowsBridge::new();
        let pump = bridge.pump();
        bridge.close();
        assert!(pump.is_closed());
        // Dropping the bridge's sender copy still leaves no queued work.
        let sender = bridge.sender();
        drop(sender);
        assert!(pump.drain().is_empty());
    }

    fn futures_lite_block_on<F: std::future::Future>(fut: F) -> F::Output {
        // Tiny executor for the test without pulling in tokio.
        use std::task::{Context, Poll, Waker};
        let mut cx = Context::from_waker(Waker::noop());
        let mut fut = std::pin::pin!(fut);
        loop {
            if let Poll::Ready(value) = fut.as_mut().poll(&mut cx) {
                return value;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn bridge_works_with_real_engine_backend_snapshot() {
        let dir = std::env::temp_dir().join(format!(
            "mt-gpui-workflows-bridge-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let host: Arc<dyn StepSessionHost> = Arc::new(NoopStepHost::empty());
        let backend: Arc<dyn WorkflowsBackend> =
            Arc::new(EngineBackend::new(&dir, host, false));
        let bridge = WorkflowsBridge::new();
        let pump = bridge.pump();
        assert!(bridge.spawn_action(backend, WorkflowsAction::Refresh));
        let outcome = futures_lite_block_on(pump.recv_async()).unwrap();
        match outcome.result {
            Ok(crate::actions::ActionData::Snapshot(snap)) => {
                assert!(!snap.templates.is_empty());
            }
            other => panic!("unexpected {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
