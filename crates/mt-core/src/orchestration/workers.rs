//! Worker lifecycle, circuit breaker, stall detection, idle process reaping, and auto-resume.

use std::time::{Duration, Instant};

use mt_host::loopback_http::HttpErr;

use super::tasks::sync_task_after_worker_change;
use super::types::{
    CircuitBreakerSnapshot, OrchEvent, Registry, TaskStatus, WakeItem, WakeKind, WorkerLaunch,
    WorkerRecord, WorkerStatus, WorkerUsage, DISPATCH_CIRCUIT_BREAK_FAILURES,
    MAX_ACTIVE_WORKERS_PER_PARENT,
};
use super::wake::{format_implicit_summary, truncate_tail};
use super::{now_ms, trim_opt, OrchestrationService};
use crate::lock::LockOrRecover;

pub(super) const IDLE_REAP_REASON: &str = "idle-after-complete";

pub(super) type CompletionBundle =
    (WorkerRecord, Option<CircuitBreakerSnapshot>, Option<(String, Option<String>)>);

impl OrchestrationService {
    pub fn list_workers(&self, parent_session_id: &str) -> Vec<WorkerRecord> {
        let mut list: Vec<_> = self.registry.lock_or_recover().workers.values()
            .filter(|w| w.parent_session_id == parent_session_id).cloned().collect();
        list.sort_by_key(|w| (w.created_at, w.id.clone()));
        list
    }

    pub fn list_all_workers(&self) -> Vec<WorkerRecord> {
        let mut list: Vec<_> = self.registry.lock_or_recover().workers.values().cloned().collect();
        list.sort_by_key(|w| (w.created_at, w.id.clone()));
        list
    }

    pub fn stop_worker_from_ui(&self, worker_id: &str) -> Result<WorkerRecord, String> {
        let (stopped, changes) = {
            let mut reg = self.registry.lock_or_recover();
            let (list, changes) = cancel_workers_locked(&mut reg, &[worker_id.to_string()], now_ms());
            (list.into_iter().next().ok_or_else(|| format!("unknown worker: {worker_id}"))?, changes)
        };
        self.finalize_stopped_workers(std::slice::from_ref(&stopped), changes);
        Ok(stopped)
    }

    pub fn stop_all_for_parent_from_ui(&self, parent_session_id: &str) -> Vec<WorkerRecord> {
        let (stopped, changes) = {
            let mut reg = self.registry.lock_or_recover();
            let ids: Vec<_> = reg.workers.values()
                .filter(|w| w.parent_session_id == parent_session_id && w.status.is_active())
                .map(|w| w.id.clone()).collect();
            cancel_workers_locked(&mut reg, &ids, now_ms())
        };
        self.finalize_stopped_workers(&stopped, changes);
        stopped
    }

    /// Close a sidebar group: stop live worker processes and permanently remove
    /// every requested worker so snapshots and restarts never revive them.
    pub fn close_workers_from_ui(&self, worker_ids: &[String]) -> usize {
        let (removed, live, changes) = {
            let mut reg = self.registry.lock_or_recover();
            let live: Vec<String> = worker_ids.iter().filter(|id| reg.workers.get(*id).is_some_and(|_| !reg.reaped_workers.contains(*id))).cloned().collect();
            let (removed, changes) = cancel_workers_locked(&mut reg, worker_ids, now_ms());
            for w in &removed {
                reg.workers.remove(&w.id);
                reg.by_session.remove(&w.session_id);
                reg.by_session.remove(&w.tab_id);
                reg.reaped_workers.remove(&w.id);
                reg.send_keys.retain(|_, id| id != &w.id);
            }
            (removed, live, changes)
        };
        if removed.is_empty() { return 0; }
        self.persist_state();
        for (pid, rid) in changes { self.emit_tasks_changed(&pid, &rid); }
        for w in &removed {
            crate::orchestration_bot_sync::sync_event(&OrchEvent::WorkerStopped { worker: w.clone() });
            if live.contains(&w.id) { self.runtime.stop_worker_process(&w.tab_id, "closed"); }
        }
        removed.len()
    }

    pub(super) fn finalize_stopped_workers(&self, stopped: &[WorkerRecord], changes: Vec<(String, String)>) {
        if !stopped.is_empty() { self.persist_state(); }
        for worker in stopped {
            self.runtime.stop_worker_process(&worker.tab_id, "stopped");
            self.runtime.emit_event(OrchEvent::WorkerStopped { worker: worker.clone() });
        }
        for (pid, rid) in changes { self.emit_tasks_changed(&pid, &rid); }
    }

    /// Reap child processes for `Completed`/`Failed` workers whose idle grace window has elapsed.
    /// Keeps worker status (`Completed`/`Failed`), disk history, and Bot thread intact; emits no
    /// `WorkerStopped` event so follow-up `send` calls transparently resume the original session.
    pub fn reap_idle_workers(&self, now: Instant) -> Vec<String> {
        let due_ids: Vec<_> = self.registry.lock_or_recover().pending_reaps.iter()
            .filter(|(_, (deadline, _))| *deadline <= now)
            .map(|(id, _)| id.clone())
            .collect();
        let mut reaped = Vec::new();
        for worker_id in due_ids {
            let _lifecycle = self.process_lifecycle_lock.lock_or_recover();
            let tab_to_stop = {
                let mut reg = self.registry.lock_or_recover();
                let Some(&(deadline, expected_gen)) = reg.pending_reaps.get(&worker_id) else { continue };
                if deadline > now { continue; }
                reg.pending_reaps.remove(&worker_id);
                let cur_gen = reg.worker_generations.get(&worker_id).copied().unwrap_or(0);
                if cur_gen != expected_gen || reg.reaped_workers.contains(&worker_id) { continue; }
                let Some(w) = reg.workers.get(&worker_id) else { continue };
                if !matches!(w.status, WorkerStatus::Completed | WorkerStatus::Failed) { continue; }
                let tab_id = w.tab_id.clone();
                reg.reaped_workers.insert(worker_id.clone());
                Some(tab_id)
            };
            if let Some(tab_id) = tab_to_stop {
                self.runtime.stop_worker_process(&tab_id, IDLE_REAP_REASON);
                reaped.push(worker_id);
            }
        }
        reaped
    }

    /// Send a follow-up message to a worker, transparently resuming its process if reaped/exited.
    pub fn send_to_worker(&self, worker_id: &str, message: &str) -> Result<WorkerRecord, String> {
        let (worker_id, message) = (worker_id.trim(), message.trim());
        if worker_id.is_empty() || message.is_empty() {
            return Err("workerId and message are required".into());
        }
        self.deliver_send(worker_id, message).map_err(|e| e.message)
    }

    pub(super) fn deliver_send(&self, worker_id: &str, message: &str) -> Result<WorkerRecord, HttpErr> {
        let _lifecycle = self.process_lifecycle_lock.lock_or_recover();
        let (launch, was_reaped, was_non_active) = {
            let mut reg = self.registry.lock_or_recover();
            let w = reg.workers.get(worker_id).cloned()
                .ok_or_else(|| HttpErr::not_found(format!("unknown worker: {worker_id}")))?;
            if w.status == WorkerStatus::Cancelled {
                return Err(HttpErr::conflict(format!("cannot send to worker in {:?} state", w.status)));
            }
            bump_generation(&mut reg, worker_id);
            reg.pending_reaps.remove(worker_id);
            (build_resume_launch(&w), reg.reaped_workers.contains(worker_id), !w.status.is_active())
        };

        let send_res = if was_reaped {
            self.respawn_and_send(&launch, message, "send-resume-failed")
        } else {
            match self.runtime.send_prompt(&launch.tab_id, &launch.agent, message) {
                Ok(()) => Ok(()),
                Err(err) if is_process_not_running_error(&err) => {
                    self.respawn_and_send(&launch, message, "send-resume-failed")
                }
                Err(err) => Err(err),
            }
        };
        if let Err(err) = send_res {
            return Err(HttpErr::internal(format!("failed to deliver message to worker: {err}")));
        }

        let updated = {
            let mut reg = self.registry.lock_or_recover();
            let w = reg.workers.get_mut(worker_id)
                .ok_or_else(|| HttpErr::not_found(format!("unknown worker: {worker_id}")))?;
            let snap = activate_worker_locked(w, now_ms(), false);
            mark_worker_live_locked(&mut reg, &snap);
            snap
        };
        drop(_lifecycle);

        self.runtime.emit_event(OrchEvent::WorkerUpdated { worker: updated.clone() });
        if was_non_active || was_reaped { self.persist_state(); }
        Ok(updated)
    }

    fn respawn_and_send(&self, launch: &WorkerLaunch, message: &str, fail_reason: &str) -> Result<(), String> {
        let res = self.runtime.spawn_worker_process(launch)
            .and_then(|()| self.runtime.send_prompt(&launch.tab_id, &launch.agent, message));
        if res.is_err() { self.runtime.stop_worker_process(&launch.tab_id, fail_reason); }
        res
    }

    pub fn resume_worker(&self, worker_id: &str, message: Option<&str>) -> Result<WorkerRecord, String> {
        let _lifecycle = self.process_lifecycle_lock.lock_or_recover();
        let (launch, prompt, record_after, run_to_emit) = {
            let mut reg = self.registry.lock_or_recover();
            let existing = reg.workers.get(worker_id).cloned().ok_or_else(|| format!("unknown worker: {worker_id}"))?;
            if existing.status.is_active() { return Err(format!("worker {worker_id} is already active")); }
            if !matches!(existing.status, WorkerStatus::Interrupted | WorkerStatus::Failed | WorkerStatus::Cancelled) {
                return Err(format!("worker {worker_id} is {:?}; use send to follow up with a completed worker", existing.status));
            }
            if count_active_for_parent(&reg, &existing.parent_session_id) >= MAX_ACTIVE_WORKERS_PER_PARENT {
                return Err(format!("active worker limit reached (max {MAX_ACTIVE_WORKERS_PER_PARENT} per session)"));
            }
            let now = now_ms();
            let w = reg.workers.get_mut(worker_id).ok_or_else(|| format!("unknown worker: {worker_id}"))?;
            let updated = activate_worker_locked(w, now, true);
            bump_generation(&mut reg, worker_id);
            mark_worker_live_locked(&mut reg, &updated);
            let run_to_emit = updated.task_id.as_ref().and_then(|tid| {
                let task = reg.tasks.get_mut(tid)?;
                task.status = TaskStatus::Running;
                task.worker_id = Some(updated.id.clone());
                task.updated_at = now;
                Some((task.parent_session_id.clone(), task.run_id.clone()))
            });
            let prompt = trim_opt(message).unwrap_or_else(|| format!(
                "MultiTerminals restarted and resumed your worker session. Original task:\n{}\nContinue from where you left off and call done when finished.",
                updated.task
            ));
            (build_resume_launch(&updated), prompt, updated, run_to_emit)
        };

        if let Err(err) = self.respawn_and_send(&launch, &prompt, "resume-failed") {
            {
                let mut reg = self.registry.lock_or_recover();
                reg.reaped_workers.insert(worker_id.to_string());
                if let Some(w) = reg.workers.get_mut(worker_id) {
                    w.status = WorkerStatus::Interrupted;
                    w.summary = Some(format!("Resume failed: {err}"));
                    w.updated_at = now_ms();
                }
            }
            drop(_lifecycle);
            self.persist_state();
            return Err(format!("failed to resume worker: {err}"));
        }
        drop(_lifecycle);

        self.runtime.emit_event(OrchEvent::WorkerUpdated { worker: record_after.clone() });
        if let Some((pid, rid)) = run_to_emit { self.emit_tasks_changed(&pid, &rid); }
        self.persist_state();
        Ok(record_after)
    }

    pub fn list_circuit_breakers(&self) -> Vec<CircuitBreakerSnapshot> {
        let mut out: Vec<_> = self.registry.lock_or_recover().consecutive_failures.iter()
            .filter(|(_, &f)| f > 0)
            .map(|(pid, &failures)| CircuitBreakerSnapshot {
                parent_session_id: pid.clone(), failures, open: failures >= DISPATCH_CIRCUIT_BREAK_FAILURES,
            }).collect();
        out.sort_by(|a, b| a.parent_session_id.cmp(&b.parent_session_id));
        out
    }

    pub fn reset_circuit_breaker(&self, parent_session_id: &str, only_if_open: bool) -> bool {
        let changed = {
            let mut reg = self.registry.lock_or_recover();
            let cur = reg.consecutive_failures.get(parent_session_id).copied().unwrap_or(0);
            if cur == 0 || (only_if_open && cur < DISPATCH_CIRCUIT_BREAK_FAILURES) { false }
            else { reg.consecutive_failures.remove(parent_session_id); true }
        };
        if changed {
            self.runtime.emit_event(OrchEvent::CircuitBreakerChanged {
                parent_session_id: parent_session_id.to_string(), failures: 0, open: false,
            });
        }
        changed
    }

    pub fn on_worker_activity(&self, tab_id: &str, usage_delta: Option<WorkerUsage>, total_cost_usd: Option<f64>) {
        let now = now_ms();
        let updated = {
            let mut reg = self.registry.lock_or_recover();
            let Some(wid) = reg.by_session.get(tab_id).cloned() else { return };
            let Some(w) = reg.workers.get_mut(&wid) else { return };
            w.last_activity_at = now;
            if w.status.is_active() { w.duration_ms = now.saturating_sub(w.started_at); }
            let was_stalled = std::mem::replace(&mut w.stalled, false);
            let mut changed = false;
            if let Some(d) = usage_delta {
                w.usage.input_tokens = w.usage.input_tokens.saturating_add(d.input_tokens);
                w.usage.output_tokens = w.usage.output_tokens.saturating_add(d.output_tokens);
                w.usage.cache_read_tokens = w.usage.cache_read_tokens.saturating_add(d.cache_read_tokens);
                w.usage.cache_write_tokens = w.usage.cache_write_tokens.saturating_add(d.cache_write_tokens);
                if d.total_cost_usd > 0.0 { w.usage.total_cost_usd += d.total_cost_usd; }
                changed = true;
            }
            if let Some(cost) = total_cost_usd.filter(|c| *c > w.usage.total_cost_usd) {
                w.usage.total_cost_usd = cost;
                changed = true;
            }
            (was_stalled || changed).then(|| { w.updated_at = now; w.clone() })
        };
        if let Some(worker) = updated { self.runtime.emit_event(OrchEvent::WorkerUpdated { worker }); }
    }

    pub fn check_stalled_workers(&self, now: u64) -> Vec<WorkerRecord> {
        let newly_stalled: Vec<WorkerRecord> = {
            let mut reg = self.registry.lock_or_recover();
            reg.workers.values_mut().filter_map(|w| {
                if w.status != WorkerStatus::Running || w.waiting_approval || w.stalled || w.timeout_secs == 0
                    || now.saturating_sub(w.last_activity_at) < w.timeout_secs.saturating_mul(1000)
                {
                    return None;
                }
                w.stalled = true;
                w.duration_ms = now.saturating_sub(w.started_at);
                w.updated_at = now;
                Some(w.clone())
            }).collect()
        };
        for w in &newly_stalled {
            self.runtime.emit_event(OrchEvent::WorkerUpdated { worker: w.clone() });
            self.enqueue_wake(&w.parent_session_id, WakeItem {
                worker_id: w.id.clone(), worker_title: w.title.clone(), agent: w.agent.clone(),
                kind: WakeKind::Stalled, status: w.status,
                text: format!(
                    "No output for {}s (timeout threshold {}s). Worker is still running — inspect, send guidance, or stop it.",
                    now.saturating_sub(w.last_activity_at) / 1000, w.timeout_secs
                ),
                options: Vec::new(), artifacts: Vec::new(), created_at: now,
            });
        }
        newly_stalled
    }

    #[cfg(test)]
    pub fn on_worker_turn_end(&self, tab_id: &str, text: &str, is_error: bool) {
        self.on_worker_turn_end_with_limit(tab_id, text, is_error, false);
    }

    pub fn on_worker_turn_end_with_limit(&self, tab_id: &str, text: &str, is_error: bool, hit_limit: bool) {
        let (bundle, is_failure) = {
            let mut reg = self.registry.lock_or_recover();
            let Some(wid) = reg.by_session.get(tab_id).cloned() else { return };
            let Some(w) = reg.workers.get(&wid) else { return };
            if w.status != WorkerStatus::Running { return; }
            let empty_no_output = text.trim().is_empty() && w.usage.output_tokens == 0;
            let is_failure = is_error || hit_limit || empty_no_output;
            let summary = if empty_no_output && !is_error && !hit_limit {
                "Worker turn ended without any assistant output.".to_string()
            } else {
                format_implicit_summary(text, is_failure)
            };
            let status = if is_failure { WorkerStatus::Failed } else { WorkerStatus::Completed };
            let stop_reason = if hit_limit { "usage_limit" } else if is_failure { "error" } else { "completed" };
            let Some(bundle) = finish_worker_locked(
                &mut reg, &wid, status, stop_reason, Some(summary), None, now_ms(), Some(self.idle_reap_delay),
            ) else { return };
            (bundle, is_failure)
        };
        let kind = if is_failure { WakeKind::Failed } else { WakeKind::ImplicitDone };
        self.finalize_worker_completion(bundle, kind);
    }

    pub fn on_worker_exit(&self, tab_id: &str, code: Option<i32>, stderr_tail: &str, reason: &str, last_text: &str) {
        if matches!(reason, "asked" | IDLE_REAP_REASON) { return; }
        let bundle = {
            let mut reg = self.registry.lock_or_recover();
            let Some(wid) = reg.by_session.get(tab_id).cloned() else { return };
            reg.pending_reaps.remove(&wid);
            reg.reaped_workers.insert(wid.clone());
            if !reg.workers.get(&wid).is_some_and(|w| w.status.is_active()) { return; }
            let clean = code == Some(0) && !last_text.trim().is_empty();
            let (status, stop_reason, summary) = if clean {
                (WorkerStatus::Completed, "completed", format_implicit_summary(last_text, false))
            } else {
                let code_desc = code.map(|c| c.to_string()).unwrap_or_else(|| "unknown".into());
                let detail = stderr_tail.trim();
                let msg = if detail.is_empty() {
                    format!("Worker process exited unexpectedly (code={code_desc}).")
                } else {
                    format!("Worker process exited unexpectedly (code={code_desc}): {}", truncate_tail(detail, 1000))
                };
                let sr = match reason {
                    "timeout" => "timeout",
                    "stopped" | "cancelled" => "cancelled",
                    "usage_limit" => "usage_limit",
                    _ => "error",
                };
                (WorkerStatus::Failed, sr, msg)
            };
            let Some(bundle) = finish_worker_locked(&mut reg, &wid, status, stop_reason, Some(summary), None, now_ms(), None)
            else { return };
            bundle
        };
        let kind = if bundle.0.status == WorkerStatus::Completed { WakeKind::ImplicitDone } else { WakeKind::Failed };
        self.finalize_worker_completion(bundle, kind);
    }

    pub fn on_worker_approval_changed(&self, tab_id: &str, waiting: bool, tool: Option<String>) {
        let updated = {
            let mut reg = self.registry.lock_or_recover();
            let Some(wid) = reg.by_session.get(tab_id).cloned() else { return };
            let Some(w) = reg.workers.get_mut(&wid) else { return };
            if w.waiting_approval == waiting && w.approval_tool == tool { return; }
            w.waiting_approval = waiting;
            w.approval_tool = tool;
            w.updated_at = now_ms();
            w.clone()
        };
        self.runtime.emit_event(OrchEvent::WorkerUpdated { worker: updated });
    }

    pub(super) fn emit_tasks_changed(&self, parent_session_id: &str, run_id: &str) {
        self.runtime.emit_event(OrchEvent::TasksChanged {
            parent_session_id: parent_session_id.to_string(),
            run_id: run_id.to_string(),
        });
    }

    pub(super) fn emit_breaker_if_some(&self, breaker: Option<CircuitBreakerSnapshot>) {
        if let Some(s) = breaker {
            self.runtime.emit_event(OrchEvent::CircuitBreakerChanged {
                parent_session_id: s.parent_session_id, failures: s.failures, open: s.open,
            });
        }
    }

    pub(super) fn finalize_worker_completion(&self, (updated, breaker, dag): CompletionBundle, wake_kind: WakeKind) {
        self.emit_breaker_if_some(breaker);
        self.runtime.emit_event(OrchEvent::WorkerDone { worker: updated.clone() });
        if let Some((ref rid, _)) = dag { self.emit_tasks_changed(&updated.parent_session_id, rid); }
        self.persist_state();
        let mut text = updated.summary.clone().unwrap_or_default();
        if let Some((_, Some(ref note))) = dag {
            if !text.is_empty() { text.push('\n'); }
            text.push_str(note);
        }
        self.enqueue_wake(&updated.parent_session_id, WakeItem {
            worker_id: updated.id.clone(), worker_title: updated.title.clone(), agent: updated.agent.clone(),
            kind: wake_kind, status: updated.status, text, options: Vec::new(),
            artifacts: updated.artifacts.clone(), created_at: updated.updated_at,
        });
    }
}

pub(super) fn finish_worker_locked(
    reg: &mut Registry, worker_id: &str, status: WorkerStatus, stop_reason: &str,
    summary: Option<String>, artifacts: Option<Vec<String>>, now: u64, reap_delay: Option<Duration>,
) -> Option<CompletionBundle> {
    let w = reg.workers.get_mut(worker_id)?;
    if let Some(s) = summary { w.summary = Some(s); }
    if let Some(a) = artifacts { w.artifacts = a; }
    mark_worker_finished(w, status, stop_reason, now);
    let snap = w.clone();
    if let Some(delay) = reap_delay { schedule_idle_reap_locked(reg, &snap.id, delay); }
    let breaker = record_outcome_for_breaker(reg, &snap.parent_session_id, status);
    let dag = sync_task_after_worker_change(reg, &snap, now);
    Some((snap, breaker, dag))
}

pub(super) fn count_active_for_parent(reg: &Registry, parent_session_id: &str) -> usize {
    reg.workers.values().filter(|w| w.parent_session_id == parent_session_id && w.status.is_active()).count()
}

pub(super) fn bump_generation(reg: &mut Registry, worker_id: &str) -> u64 {
    let e = reg.worker_generations.entry(worker_id.to_string()).or_insert(0);
    *e = e.saturating_add(1);
    *e
}

fn schedule_idle_reap_locked(reg: &mut Registry, worker_id: &str, delay: Duration) {
    if !reg.reaped_workers.contains(worker_id) {
        let gen = reg.worker_generations.get(worker_id).copied().unwrap_or(0);
        reg.pending_reaps.insert(worker_id.to_string(), (Instant::now() + delay, gen));
    }
}

fn activate_worker_locked(w: &mut WorkerRecord, now: u64, reset_started_at: bool) -> WorkerRecord {
    w.status = WorkerStatus::Running;
    if reset_started_at { w.started_at = now; }
    w.pending_question = None;
    w.waiting_approval = false;
    w.approval_tool = None;
    w.stalled = false;
    w.finished_at = None;
    w.stop_reason = None;
    w.last_activity_at = now;
    w.updated_at = now;
    w.clone()
}

fn mark_worker_live_locked(reg: &mut Registry, snap: &WorkerRecord) {
    reg.reaped_workers.remove(&snap.id);
    reg.pending_reaps.remove(&snap.id);
    reg.by_session.insert(snap.session_id.clone(), snap.id.clone());
    reg.by_session.insert(snap.tab_id.clone(), snap.id.clone());
}

fn build_resume_launch(w: &WorkerRecord) -> WorkerLaunch {
    WorkerLaunch {
        worker_id: w.id.clone(), parent_session_id: w.parent_session_id.clone(),
        tab_id: w.tab_id.clone(), session_id: w.session_id.clone(), agent: w.agent.clone(),
        cwd: w.cwd.clone(), provider: w.provider.clone(), model: w.model.clone(),
        effort: w.effort.clone(), permission: w.permission.clone(), resume: true,
    }
}

fn is_process_not_running_error(err: &str) -> bool {
    let l = err.to_ascii_lowercase();
    l.contains("no chat process") || l.contains("process exited") || l.contains("not running")
        || l.contains("failed to write") || l.contains("broken pipe") || l.contains("pipe is being closed")
}

pub(super) fn mark_worker_finished(w: &mut WorkerRecord, status: WorkerStatus, stop_reason: &str, now: u64) {
    w.status = status;
    w.stop_reason = Some(stop_reason.to_string());
    w.finished_at = Some(now);
    w.duration_ms = now.saturating_sub(w.started_at);
    w.pending_question = None;
    w.waiting_approval = false;
    w.approval_tool = None;
    w.stalled = false;
    w.updated_at = now;
}

pub(super) fn cancel_workers_locked(
    reg: &mut Registry,
    worker_ids: &[String],
    now: u64,
) -> (Vec<WorkerRecord>, Vec<(String, String)>) {
    let (mut stopped, mut changes) = (Vec::with_capacity(worker_ids.len()), Vec::new());
    for worker_id in worker_ids {
        let Some(w) = reg.workers.get_mut(worker_id) else { continue };
        mark_worker_finished(w, WorkerStatus::Cancelled, "cancelled", now);
        let rec = w.clone();
        reg.pending_reaps.remove(&rec.id);
        reg.reaped_workers.insert(rec.id.clone());
        for map in [&mut reg.pending_wakes, &mut reg.manual_notices] {
            map.retain(|_, items| { items.retain(|i| i.worker_id != rec.id); !items.is_empty() });
        }
        if let Some((run_id, _)) = sync_task_after_worker_change(reg, &rec, now) {
            changes.push((rec.parent_session_id.clone(), run_id));
        }
        stopped.push(rec);
    }
    (stopped, changes)
}

pub(super) fn record_outcome_for_breaker(
    reg: &mut Registry,
    parent_session_id: &str,
    status: WorkerStatus,
) -> Option<CircuitBreakerSnapshot> {
    match status {
        WorkerStatus::Completed => (reg.consecutive_failures.remove(parent_session_id).unwrap_or(0) > 0)
            .then(|| CircuitBreakerSnapshot { parent_session_id: parent_session_id.to_string(), failures: 0, open: false }),
        WorkerStatus::Failed => {
            let e = reg.consecutive_failures.entry(parent_session_id.to_string()).or_insert(0);
            *e = e.saturating_add(1);
            Some(CircuitBreakerSnapshot {
                parent_session_id: parent_session_id.to_string(), failures: *e, open: *e >= DISPATCH_CIRCUIT_BREAK_FAILURES,
            })
        }
        _ => None,
    }
}
