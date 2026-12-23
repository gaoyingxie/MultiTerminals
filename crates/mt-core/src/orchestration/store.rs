//! JSON persistence for orchestration workers, runs, and DAG tasks via `mt_host::json_store`.

use std::path::Path;

use mt_host::json_store::JsonStore;

use super::now_ms;
use super::types::{
    OrchRun, OrchTask, PersistedOrchState, Registry, TaskStatus, WorkerRecord, WorkerStatus,
};
use super::OrchestrationService;
use crate::lock::LockOrRecover;

const MAX_PERSISTED_TERMINAL_WORKERS: usize = 200;

pub(super) fn load_persisted_state(path: &Path) -> Registry {
    let parsed = JsonStore::<PersistedOrchState>::new(path, "orch").load();
    let now = now_ms();
    let mut reg = Registry::default();
    for mut w in parsed.workers {
        if w.status.is_active() {
            w.status = WorkerStatus::Interrupted;
            w.waiting_approval = false;
            w.approval_tool = None;
            w.stalled = false;
            w.updated_at = now;
        }
        reg.by_session.insert(w.session_id.clone(), w.id.clone());
        reg.by_session.insert(w.tab_id.clone(), w.id.clone());
        if let Some(sk) = &w.send_key {
            reg.send_keys.insert((w.parent_session_id.clone(), sk.clone()), w.id.clone());
        }
        reg.reaped_workers.insert(w.id.clone());
        reg.workers.insert(w.id.clone(), w);
    }
    for r in parsed.runs {
        reg.runs.insert(r.id.clone(), r);
    }
    for mut t in parsed.tasks {
        if t.status == TaskStatus::Running {
            t.status = TaskStatus::Failed;
            t.summary.get_or_insert_with(|| {
                "Interrupted by app restart (resume worker to continue).".into()
            });
            t.updated_at = now;
        }
        reg.tasks.insert(t.id.clone(), t);
    }
    reg
}

pub(super) fn build_persisted_snapshot(reg: &Registry) -> PersistedOrchState {
    let mut workers: Vec<WorkerRecord> = reg.workers.values().cloned().collect();
    workers.sort_by_key(|w| (w.created_at, w.id.clone()));
    if workers.len() > MAX_PERSISTED_TERMINAL_WORKERS {
        let (mut keep, mut prunable) = (Vec::with_capacity(workers.len()), Vec::new());
        for w in workers {
            let live_wt = w.worktree.as_ref().is_some_and(|wt| !wt.cleaned);
            if w.status.is_active() || w.status == WorkerStatus::Interrupted || live_wt || w.run_id.is_some() {
                keep.push(w);
            } else {
                prunable.push(w);
            }
        }
        let tail = prunable.len().saturating_sub(MAX_PERSISTED_TERMINAL_WORKERS);
        keep.extend(prunable.into_iter().skip(tail));
        keep.sort_by_key(|w| (w.created_at, w.id.clone()));
        workers = keep;
    }
    let mut runs: Vec<OrchRun> = reg.runs.values().cloned().collect();
    runs.sort_by_key(|r| (r.created_at, r.id.clone()));
    let mut tasks: Vec<OrchTask> = reg.tasks.values().cloned().collect();
    tasks.sort_by_key(|t| (t.created_at, t.id.clone()));
    PersistedOrchState { version: 1, workers, runs, tasks }
}

impl OrchestrationService {
    pub(super) fn persist_state(&self) {
        let snapshot = build_persisted_snapshot(&self.registry.lock_or_recover());
        if let Err(err) = self.store.save(&snapshot) {
            crate::log::log("orch", "failed to persist orchestration state", Some(&err));
        }
    }
}
