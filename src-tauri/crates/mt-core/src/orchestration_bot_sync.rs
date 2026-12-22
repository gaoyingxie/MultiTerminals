//! Bridges orchestration worker lifecycle events into Bot Task Thread tabs via
//! `mt-host`'s `OrchItemHook::sync_worker_session`.

use crate::orchestration::{OrchEvent, WorkerRecord, WorkerStatus};

pub(crate) fn sync_event(event: &OrchEvent) {
    match event {
        OrchEvent::WorkerSpawned { worker }
        | OrchEvent::WorkerUpdated { worker }
        | OrchEvent::WorkerAsked { worker }
        | OrchEvent::WorkerDone { worker }
        | OrchEvent::WorkerStopped { worker } => sync_worker_to_bot(worker),
        _ => {}
    }
}

fn sync_worker_to_bot(worker: &WorkerRecord) {
    let Some(owner_id) = crate::host_spi::resolve_owner_for_session(&worker.parent_session_id) else {
        return;
    };
    let status = match worker.status {
        WorkerStatus::Running => "running",
        WorkerStatus::WaitingAnswer => "waiting_answer",
        WorkerStatus::Completed => "completed",
        WorkerStatus::Failed => "failed",
        WorkerStatus::Cancelled => "cancelled",
        WorkerStatus::Interrupted => "interrupted",
    };
    crate::host_spi::sync_worker_session(
        &owner_id,
        &crate::host_spi::BotWorkerSessionSync {
            worker_id: worker.id.clone(),
            parent_session_id: worker.parent_session_id.clone(),
            tab_id: worker.tab_id.clone(),
            session_id: worker.session_id.clone(),
            title: worker.title.clone(),
            agent: worker.agent.clone(),
            cwd: worker.cwd.clone(),
            status: status.to_string(),
            worktree_path: worker.worktree.as_ref().map(|w| w.path.clone()),
        },
    );
}

pub(crate) fn caller_shares_bot_owner(
    caller_session_id: &str,
    caller_bot_id: Option<&str>,
    worker_parent_session_id: &str,
) -> bool {
    let caller_bot = caller_bot_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| crate::host_spi::resolve_owner_for_session(caller_session_id));
    let worker_bot = crate::host_spi::resolve_owner_for_session(worker_parent_session_id);
    matches!((caller_bot, worker_bot), (Some(a), Some(b)) if a == b)
}
