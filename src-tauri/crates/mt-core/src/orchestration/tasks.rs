//! Orchestration Runs, Task DAG scheduling, cycle detection, and Decision Gates.

use std::collections::HashMap;

use mt_host::crypto_rand::random_hex;
use mt_host::loopback_http::{HttpErr, Request};
use serde_json::{json, Value};

use super::http::{parse_json, Caller, GateDecideRequest, RunCreateRequest, TaskCreateRequest};
use super::types::{
    OrchRun, OrchTask, Registry, RunStatus, TaskStatus, WakeItem, WakeKind,
    WorkerRecord, WorkerStatus,
};
use super::{now_ms, trim_opt, OrchestrationService};
use crate::lock::LockOrRecover;

impl OrchestrationService {
    pub fn list_runs(&self, parent_session_id: Option<&str>) -> Vec<OrchRun> {
        let reg = self.registry.lock_or_recover();
        let mut out: Vec<_> = reg.runs.values()
            .filter(|r| parent_session_id.is_none_or(|pid| r.parent_session_id == pid)).cloned().collect();
        out.sort_by_key(|r| (r.created_at, r.id.clone()));
        out
    }

    pub fn list_tasks(&self, pid: Option<&str>, run_id: Option<&str>, ready_only: bool) -> Vec<OrchTask> {
        let reg = self.registry.lock_or_recover();
        let mut out: Vec<_> = reg.tasks.values()
            .filter(|t| pid.is_none_or(|p| t.parent_session_id == p))
            .filter(|t| run_id.is_none_or(|rid| t.run_id == rid))
            .filter(|t| !ready_only || t.status == TaskStatus::Ready)
            .cloned()
            .collect();
        out.sort_by_key(|t| (t.created_at, t.id.clone()));
        out
    }

    pub fn decide_gate(&self, task_id: &str, approved: bool, note: Option<&str>) -> Result<OrchTask, String> {
        let trimmed_note = trim_opt(note);
        let (updated_task, ready_note) = {
            let mut reg = self.registry.lock_or_recover();
            let now = now_ms();
            let run_id = {
                let task = reg.tasks.get_mut(task_id).ok_or_else(|| format!("unknown task: {task_id}"))?;
                if !task.requires_gate {
                    return Err(format!("task {task_id} does not require a decision gate"));
                }
                if !matches!(task.status, TaskStatus::WaitingGate | TaskStatus::Pending) {
                    return Err(format!("task {task_id} is {:?}, not awaiting gate decision", task.status));
                }
                task.gate_approved = Some(approved);
                task.gate_note = trimmed_note.clone();
                task.updated_at = now;
                task.run_id.clone()
            };
            recompute_run_tasks(&mut reg, &run_id, now);
            let task = reg.tasks.get(task_id).cloned().ok_or_else(|| format!("unknown task: {task_id}"))?;
            (task, format_ready_tasks_note(&reg, &run_id))
        };
        self.emit_tasks_changed(&updated_task.parent_session_id, &updated_task.run_id);
        self.persist_state();

        let verdict = if approved { "APPROVED" } else { "REJECTED" };
        let mut text = format!("Decision gate {verdict} for task `{}` (\"{}\").", updated_task.id, updated_task.title);
        if let Some(n) = trimmed_note { text.push_str(&format!("\nNote: {n}")); }
        if let Some(rn) = ready_note { text.push('\n'); text.push_str(&rn); }
        self.enqueue_wake(&updated_task.parent_session_id, WakeItem {
            worker_id: updated_task.id.clone(), worker_title: updated_task.title.clone(), agent: "gate".into(),
            kind: if approved { WakeKind::GateApproved } else { WakeKind::GateRejected },
            status: WorkerStatus::Completed, text, options: Vec::new(),
            artifacts: Vec::new(), created_at: updated_task.updated_at,
        });
        Ok(updated_task)
    }

    pub(super) fn handle_run_create(&self, caller: &Caller, req: &Request) -> Result<Value, HttpErr> {
        let body: RunCreateRequest = parse_json(req, "run-create")?;
        let title = body.title.trim();
        if title.is_empty() {
            return Err(HttpErr::bad_request("run title must not be empty"));
        }
        let run = {
            let mut reg = self.registry.lock_or_recover();
            if self.is_caller_a_worker(&reg, caller) {
                return Err(HttpErr::forbidden("workers cannot create orchestration runs"));
            }
            let now = now_ms();
            let run = OrchRun {
                id: format!("run-{}", random_hex(5)), parent_session_id: caller.session_id.clone(),
                title: title.to_string(), status: RunStatus::Active, created_at: now, updated_at: now,
            };
            reg.runs.insert(run.id.clone(), run.clone());
            run
        };
        self.emit_tasks_changed(&run.parent_session_id, &run.id);
        self.persist_state();
        Ok(json!({ "ok": true, "run": run }))
    }

    pub(super) fn handle_task_create(&self, caller: &Caller, req: &Request) -> Result<Value, HttpErr> {
        let body: TaskCreateRequest = parse_json(req, "task-create")?;
        let (run_id, title) = (body.run_id.trim(), body.title.trim());
        if run_id.is_empty() || title.is_empty() {
            return Err(HttpErr::bad_request("runId and title are required"));
        }
        let mut deps: Vec<String> = Vec::new();
        for dt in body.deps.iter().map(|d| d.trim()).filter(|d| !d.is_empty()) {
            if !deps.iter().any(|x| x == dt) { deps.push(dt.to_string()); }
        }
        let task = {
            let mut reg = self.registry.lock_or_recover();
            if self.is_caller_a_worker(&reg, caller) {
                return Err(HttpErr::forbidden("workers cannot create orchestration tasks"));
            }
            let run = reg.runs.get(run_id).ok_or_else(|| HttpErr::not_found(format!("unknown run: {run_id}")))?;
            if run.parent_session_id != caller.session_id {
                return Err(HttpErr::forbidden("run belongs to a different session"));
            }
            for dep in &deps {
                let dt = reg.tasks.get(dep).ok_or_else(|| HttpErr::bad_request(format!("unknown dependency task: {dep}")))?;
                if dt.run_id != run_id {
                    return Err(HttpErr::bad_request(format!("dependency task {dep} belongs to a different run")));
                }
            }
            let (now, task_id) = (now_ms(), format!("tsk-{}", random_hex(5)));
            reg.tasks.insert(task_id.clone(), OrchTask {
                id: task_id.clone(), run_id: run_id.to_string(), parent_session_id: caller.session_id.clone(),
                title: title.to_string(), description: body.description.unwrap_or_default().trim().to_string(),
                deps, requires_gate: body.requires_gate, gate_approved: None, gate_note: None,
                status: TaskStatus::Pending, worker_id: None, summary: None, created_at: now, updated_at: now,
            });
            if has_dag_cycle(&reg, run_id) {
                reg.tasks.remove(&task_id);
                return Err(HttpErr::bad_request("dependency cycle detected in task DAG"));
            }
            recompute_run_tasks(&mut reg, run_id, now);
            reg.tasks.get(&task_id).cloned().ok_or_else(|| HttpErr::internal(format!("task {task_id} missing after recompute")))?
        };
        self.emit_tasks_changed(&task.parent_session_id, &task.run_id);
        self.persist_state();
        Ok(json!({ "ok": true, "task": task }))
    }

    pub(super) fn handle_tasks_list(&self, caller: &Caller, req: &Request) -> Result<Value, HttpErr> {
        let run_id = req.query_param("runId").or_else(|| req.query_param("run_id")).and_then(|v| trim_opt(Some(&v)));
        let ready_only = req.query_param("ready").is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
        Ok(json!({ "ok": true, "tasks": self.list_tasks(Some(&caller.session_id), run_id.as_deref(), ready_only) }))
    }

    pub(super) fn handle_gate_decide(&self, caller: &Caller, req: &Request) -> Result<Value, HttpErr> {
        let body: GateDecideRequest = parse_json(req, "gate-decide")?;
        let task_id = body.task_id.trim();
        if task_id.is_empty() {
            return Err(HttpErr::bad_request("taskId is required"));
        }
        {
            let reg = self.registry.lock_or_recover();
            let task = reg.tasks.get(task_id).ok_or_else(|| HttpErr::not_found(format!("unknown task: {task_id}")))?;
            if task.parent_session_id != caller.session_id {
                return Err(HttpErr::forbidden("task belongs to a different session"));
            }
        }
        let task = self.decide_gate(task_id, body.approved, body.note.as_deref()).map_err(HttpErr::conflict)?;
        Ok(json!({ "ok": true, "task": task }))
    }
}

pub(super) fn has_dag_cycle(reg: &Registry, run_id: &str) -> bool {
    let mut color: HashMap<&str, u8> = HashMap::new();
    fn dfs<'a>(id: &'a str, reg: &'a Registry, run_id: &str, color: &mut HashMap<&'a str, u8>) -> bool {
        color.insert(id, 1);
        if let Some(task) = reg.tasks.get(id) {
            for dep in &task.deps {
                if reg.tasks.get(dep.as_str()).is_some_and(|dt| dt.run_id == run_id) {
                    match color.get(dep.as_str()).copied().unwrap_or(0) {
                        1 => return true,
                        0 if dfs(dep.as_str(), reg, run_id, color) => return true,
                        _ => {}
                    }
                }
            }
        }
        color.insert(id, 2);
        false
    }
    reg.tasks.values().any(|t| {
        t.run_id == run_id && color.get(t.id.as_str()).copied().unwrap_or(0) == 0
            && dfs(t.id.as_str(), reg, run_id, &mut color)
    })
}

pub(super) fn recompute_run_tasks(reg: &mut Registry, run_id: &str, now: u64) {
    let ids: Vec<String> = reg.tasks.values().filter(|t| t.run_id == run_id).map(|t| t.id.clone()).collect();
    for _ in 0..=ids.len() {
        let mut changed = false;
        let statuses: HashMap<_, _> = ids.iter()
            .filter_map(|id| reg.tasks.get(id).map(|t| (id.clone(), t.status))).collect();
        for id in &ids {
            let Some(task) = reg.tasks.get_mut(id) else { continue };
            if matches!(task.status, TaskStatus::Running | TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled) {
                continue;
            }
            let any_failed = task.deps.iter().any(|d| matches!(statuses.get(d), Some(TaskStatus::Failed | TaskStatus::Cancelled | TaskStatus::Blocked)));
            let all_done = task.deps.iter().all(|d| statuses.get(d) == Some(&TaskStatus::Completed));
            let next = if any_failed {
                TaskStatus::Blocked
            } else if !all_done {
                TaskStatus::Pending
            } else if task.requires_gate {
                match task.gate_approved { Some(true) => TaskStatus::Ready, Some(false) => TaskStatus::Blocked, None => TaskStatus::WaitingGate }
            } else {
                TaskStatus::Ready
            };
            if task.status != next { task.status = next; task.updated_at = now; changed = true; }
        }
        if !changed { break; }
    }
    if !ids.is_empty() {
        let all_terminal = ids.iter().all(|id| matches!(
            reg.tasks.get(id).map(|t| t.status),
            Some(TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Blocked | TaskStatus::Cancelled)
        ));
        let all_done = ids.iter().all(|id| reg.tasks.get(id).map(|t| t.status) == Some(TaskStatus::Completed));
        if let Some(run) = reg.runs.get_mut(run_id) {
            let next = if all_done { RunStatus::Completed } else if all_terminal { RunStatus::Failed } else { RunStatus::Active };
            if run.status != next { run.status = next; run.updated_at = now; }
        }
    }
}

pub(super) fn format_ready_tasks_note(reg: &Registry, run_id: &str) -> Option<String> {
    let mut ready: Vec<&OrchTask> = reg.tasks.values().filter(|t| t.run_id == run_id && t.status == TaskStatus::Ready).collect();
    let mut gates: Vec<&OrchTask> = reg.tasks.values().filter(|t| t.run_id == run_id && t.status == TaskStatus::WaitingGate).collect();
    ready.sort_by_key(|t| (t.created_at, t.id.clone()));
    gates.sort_by_key(|t| (t.created_at, t.id.clone()));
    if ready.is_empty() && gates.is_empty() { return None; }
    let fmt_list = |xs: &[&OrchTask]| xs.iter().map(|t| format!("{} ({})", t.id, t.title)).collect::<Vec<_>>().join(", ");
    let mut lines = Vec::new();
    if !ready.is_empty() { lines.push(format!("Ready next tasks in run `{run_id}`: {}", fmt_list(&ready))); }
    if !gates.is_empty() { lines.push(format!("Tasks awaiting user decision gate in run `{run_id}`: {}", fmt_list(&gates))); }
    Some(lines.join("\n"))
}

pub(super) fn sync_task_after_worker_change(
    reg: &mut Registry,
    worker: &WorkerRecord,
    now: u64,
) -> Option<(String, Option<String>)> {
    let tid = worker.task_id.as_deref()?;
    let run_id = {
        let task = reg.tasks.get_mut(tid)?;
        task.status = match worker.status {
            WorkerStatus::Completed => TaskStatus::Completed,
            WorkerStatus::Failed | WorkerStatus::Interrupted => TaskStatus::Failed,
            WorkerStatus::Cancelled => TaskStatus::Cancelled,
            WorkerStatus::Running | WorkerStatus::WaitingAnswer => TaskStatus::Running,
        };
        task.summary = worker.summary.clone();
        task.updated_at = now;
        task.run_id.clone()
    };
    recompute_run_tasks(reg, &run_id, now);
    Some((run_id.clone(), format_ready_tasks_note(reg, &run_id)))
}
