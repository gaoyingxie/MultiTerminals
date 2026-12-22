//! Worker HTTP command handlers (`spawn`, `send`, `ask`, `done`, `stop`, `resume`, `reset-breaker`).

use std::path::PathBuf;

use mt_host::agent_kind::AgentKind;
use mt_host::crypto_rand::random_hex;
use mt_host::git_worktree::{clean_path_buf, strip_windows_verbatim_prefix};
use mt_host::loopback_http::{HttpErr, Request};
use serde_json::{json, Value};

use super::http::{
    parse_json, resolve_effort, resolve_provider_and_model, validate_model_token, AskRequest,
    Caller, DoneRequest, ResumeRequest, SendRequest, SpawnRequest, StopRequest,
};
use super::tasks::recompute_run_tasks;
use super::types::{
    OrchEvent, PendingQuestion, Registry, TaskStatus, WakeItem, WakeKind, WorkerLaunch,
    WorkerRecord, WorkerStatus, WorkerUsage, DEFAULT_WORKER_TIMEOUT_SECS,
    DISPATCH_CIRCUIT_BREAK_FAILURES, MAX_ACTIVE_WORKERS_PER_PARENT,
};
use super::workers::{
    cancel_workers_locked, count_active_for_parent, finish_worker_locked, mark_worker_finished,
    record_outcome_for_breaker,
};
use super::worktree::{cleanup_opt_worktree, git_create_worktree};
use super::{derive_title, is_within_any_root, now_ms, trim_opt, OrchestrationService};
use crate::lock::LockOrRecover;

impl OrchestrationService {
    pub(super) fn is_caller_a_worker(&self, reg: &Registry, caller: &Caller) -> bool {
        caller.role_header.as_deref() == Some("worker")
            || caller.worker_id_header.as_deref().is_some_and(|s| !s.is_empty())
            || reg.by_session.contains_key(&caller.session_id)
            || reg.workers.contains_key(&caller.session_id)
    }

    fn caller_owns_worker(&self, reg: &Registry, caller: &Caller, w: &WorkerRecord) -> bool {
        w.parent_session_id == caller.session_id
            || (!self.is_caller_a_worker(reg, caller)
                && crate::orchestration_bot_sync::caller_shares_bot_owner(
                    &caller.session_id, caller.bot_id_header.as_deref(), &w.parent_session_id,
                ))
    }

    fn resolve_worker_for_caller(
        &self,
        reg: &Registry,
        caller: &Caller,
        payload_worker_id: Option<&str>,
    ) -> Result<String, HttpErr> {
        let candidate = trim_opt(payload_worker_id)
            .or_else(|| trim_opt(caller.worker_id_header.as_deref()))
            .or_else(|| reg.by_session.get(&caller.session_id).cloned())
            .ok_or_else(|| HttpErr::forbidden("only a registered worker may call this endpoint"))?;
        let w = reg.workers.get(&candidate)
            .ok_or_else(|| HttpErr::not_found(format!("unknown worker: {candidate}")))?;
        if w.session_id != caller.session_id && w.tab_id != caller.session_id {
            return Err(HttpErr::forbidden("caller session does not match target worker"));
        }
        Ok(w.id.clone())
    }

    fn check_spawn_guardrails(
        &self,
        reg: &Registry,
        caller: &Caller,
        send_key: Option<&str>,
    ) -> Result<Option<WorkerRecord>, HttpErr> {
        if self.is_caller_a_worker(reg, caller) {
            return Err(HttpErr::forbidden("nested worker spawning is disabled (max depth = 1)"));
        }
        if let Some(sk) = send_key {
            if let Some(existing) = reg.send_keys.get(&(caller.session_id.clone(), sk.to_string()))
                .and_then(|id| reg.workers.get(id))
                .filter(|w| !matches!(w.status, WorkerStatus::Failed | WorkerStatus::Cancelled))
            {
                return Ok(Some(existing.clone()));
            }
        }
        let consecutive = reg.consecutive_failures.get(&caller.session_id).copied().unwrap_or(0);
        if consecutive >= DISPATCH_CIRCUIT_BREAK_FAILURES {
            return Err(HttpErr::too_many_requests(format!(
                "circuit breaker open after {consecutive} consecutive worker failures; ask the user to reset the breaker or send a new instruction before spawning more workers"
            )));
        }
        if count_active_for_parent(reg, &caller.session_id) >= MAX_ACTIVE_WORKERS_PER_PARENT {
            return Err(HttpErr::too_many_requests(format!(
                "active worker limit reached (max {MAX_ACTIVE_WORKERS_PER_PARENT} per session)"
            )));
        }
        Ok(None)
    }

    fn resolve_spawn_cwd(&self, caller: &Caller, raw_cwd: Option<&str>) -> Result<String, HttpErr> {
        let parent_cwd = self.runtime.default_cwd_for_session(&caller.session_id);
        let mut allowed_roots = self.runtime.allowed_project_roots();
        if let Some(pcwd) = &parent_cwd { allowed_roots.push(pcwd.clone()); }
        let target_cwd = match trim_opt(raw_cwd) {
            Some(explicit) => PathBuf::from(explicit),
            None => parent_cwd.ok_or_else(|| HttpErr::bad_request("cwd is required when the parent session has no known working directory"))?,
        };
        if !target_cwd.is_dir() {
            return Err(HttpErr::bad_request(format!("cwd does not exist or is not a directory: {}", target_cwd.display())));
        }
        if allowed_roots.is_empty() || !is_within_any_root(&target_cwd, &allowed_roots) {
            return Err(HttpErr::forbidden(format!("cwd '{}' is outside registered workspace projects", target_cwd.display())));
        }
        Ok(strip_windows_verbatim_prefix(&clean_path_buf(&target_cwd)))
    }

    pub(super) fn handle_spawn(&self, caller: &Caller, req: &Request) -> Result<Value, HttpErr> {
        let body: SpawnRequest = parse_json(req, "spawn")?;
        let task = body.task.trim();
        if task.is_empty() { return Err(HttpErr::bad_request("task must not be empty")); }
        let agent = match trim_opt(body.agent.as_deref()) {
            Some(raw) => AgentKind::parse(&raw).map(|k| k.as_str().to_string())
                .ok_or_else(|| HttpErr::bad_request(format!("unsupported agent '{raw}'; allowed: pi, claude, codex")))?,
            None => self.runtime.default_agent_for_session(&caller.session_id)
                .and_then(|a| AgentKind::parse(&a).map(|k| k.as_str().to_string()))
                .unwrap_or_else(|| "pi".to_string()),
        };
        let permission = match trim_opt(body.permission.as_deref()).as_deref() {
            Some("default") | None => "default".to_string(),
            Some("full") => "full".to_string(),
            Some(o) => return Err(HttpErr::bad_request(format!("unsupported permission '{o}'; allowed: default, full"))),
        };
        let (provider, model) = resolve_provider_and_model(&agent, body.provider.as_deref(), body.model.as_deref())?;
        let effort = resolve_effort(&agent, body.effort.as_deref())?;
        let send_key = trim_opt(body.send_key.as_deref());
        if let Some(sk) = &send_key { validate_model_token("sendKey", sk)?; }
        let timeout_secs = match body.timeout_secs {
            None => DEFAULT_WORKER_TIMEOUT_SECS,
            Some(0) => 0,
            Some(t) if (10..=86_400).contains(&t) => t,
            Some(o) => return Err(HttpErr::bad_request(format!("timeoutSecs must be 0 (disabled) or between 10 and 86400 (got {o})"))),
        };
        let canonical_cwd = self.resolve_spawn_cwd(caller, body.cwd.as_deref())?;
        let title = trim_opt(body.title.as_deref()).unwrap_or_else(|| derive_title(task));
        let requested_task_id = trim_opt(body.task_id.as_deref());
        let requested_run_id = trim_opt(body.run_id.as_deref());

        let resolved_run_id = {
            let reg = self.registry.lock_or_recover();
            if let Some(existing) = self.check_spawn_guardrails(&reg, caller, send_key.as_deref())? {
                return Ok(json!({ "ok": true, "deduplicated": true, "worker": existing }));
            }
            if let Some(tid) = requested_task_id.as_deref() {
                let dt = reg.tasks.get(tid).ok_or_else(|| HttpErr::not_found(format!("unknown task: {tid}")))?;
                if dt.parent_session_id != caller.session_id { return Err(HttpErr::forbidden("task belongs to a different session")); }
                if !matches!(dt.status, TaskStatus::Ready | TaskStatus::Failed) {
                    return Err(HttpErr::conflict(format!(
                        "task {tid} is {:?} and cannot be spawned yet (must be ready; check dependencies or decision gate)", dt.status
                    )));
                }
                Some(dt.run_id.clone())
            } else {
                requested_run_id
            }
        };

        let (worker_id, session_id, now) = (format!("wrk-{}", random_hex(6)), mt_host::mint_uuid_v4(), now_ms());
        let tab_id = format!("orch-{worker_id}");
        let created_worktree = body.worktree
            .then(|| git_create_worktree(&canonical_cwd, &self.worktrees_dir, &worker_id).map_err(HttpErr::bad_request))
            .transpose()?;
        let effective_cwd = created_worktree.as_ref().map(|wt| wt.path.clone()).unwrap_or(canonical_cwd);
        let caller_bot_id = trim_opt(caller.bot_id_header.as_deref())
            .or_else(|| crate::host_spi::resolve_owner_for_session(&caller.session_id));
        let resolved_bot_item_id = match (trim_opt(body.item_id.as_deref()), caller_bot_id.as_deref()) {
            (Some(item_id), Some(bot_id)) => {
                if let Err((status, msg)) = crate::host_spi::validate_item_belongs_to_owner(bot_id, &item_id) {
                    cleanup_opt_worktree(&created_worktree);
                    return Err(HttpErr::new(status, msg));
                }
                Some(item_id)
            }
            _ => None,
        };

        let record = WorkerRecord {
            id: worker_id.clone(), parent_session_id: caller.session_id.clone(), tab_id: tab_id.clone(),
            session_id: session_id.clone(), title, task: task.to_string(), agent: agent.clone(),
            cwd: effective_cwd.clone(), provider: provider.clone(), model: model.clone(),
            effort: effort.clone(), permission: permission.clone(), send_key: send_key.clone(),
            status: WorkerStatus::Running, created_at: now, updated_at: now, started_at: now,
            finished_at: None, duration_ms: 0, timeout_secs, last_activity_at: now, stalled: false,
            usage: WorkerUsage::default(), summary: None, artifacts: Vec::new(), pending_question: None,
            depth: 1, waiting_approval: false, approval_tool: None, worktree: created_worktree.clone(),
            run_id: resolved_run_id.clone(), task_id: requested_task_id.clone(),
            bot_item_id: resolved_bot_item_id.clone(), stop_reason: None,
        };

        let reserve_res: Result<Option<WorkerRecord>, HttpErr> = {
            let mut reg = self.registry.lock_or_recover();
            match self.check_spawn_guardrails(&reg, caller, send_key.as_deref()) {
                Ok(None) => {
                    if let Some(sk) = &send_key { reg.send_keys.insert((caller.session_id.clone(), sk.clone()), worker_id.clone()); }
                    reg.by_session.insert(session_id.clone(), worker_id.clone());
                    reg.by_session.insert(tab_id.clone(), worker_id.clone());
                    reg.worker_generations.insert(worker_id.clone(), 1);
                    reg.reaped_workers.remove(&worker_id);
                    reg.workers.insert(worker_id.clone(), record.clone());
                    if let Some(tid) = &requested_task_id {
                        if let Some(t) = reg.tasks.get_mut(tid) {
                            t.status = TaskStatus::Running;
                            t.worker_id = Some(worker_id.clone());
                            t.updated_at = now;
                        }
                    }
                    Ok(None)
                }
                other => other,
            }
        };
        match reserve_res {
            Ok(Some(existing)) => { cleanup_opt_worktree(&created_worktree); return Ok(json!({ "ok": true, "deduplicated": true, "worker": existing })); }
            Err(err) => { cleanup_opt_worktree(&created_worktree); return Err(err); }
            Ok(None) => {}
        }

        let launch = WorkerLaunch {
            worker_id: worker_id.clone(), parent_session_id: caller.session_id.clone(), tab_id: tab_id.clone(),
            session_id, agent: agent.clone(), cwd: effective_cwd, provider, model, effort, permission, resume: false,
        };
        if let Err(err) = self.runtime.spawn_worker_process(&launch).and_then(|()| self.runtime.send_prompt(&tab_id, &agent, task)) {
            self.runtime.stop_worker_process(&tab_id, "spawn-failed");
            cleanup_opt_worktree(&created_worktree);
            let breaker = {
                let mut reg = self.registry.lock_or_recover();
                let now = now_ms();
                reg.reaped_workers.insert(worker_id.clone());
                if let Some(w) = reg.workers.get_mut(&worker_id) {
                    w.summary = Some(err.clone());
                    if let Some(wt) = w.worktree.as_mut() { wt.cleaned = true; }
                    mark_worker_finished(w, WorkerStatus::Failed, "error", now);
                    if let Some(tid) = &requested_task_id {
                        if let Some(t) = reg.tasks.get_mut(tid) {
                            t.status = TaskStatus::Failed;
                            t.summary = Some(err.clone());
                            t.updated_at = now;
                            let rid = t.run_id.clone();
                            recompute_run_tasks(&mut reg, &rid, now);
                        }
                    }
                }
                record_outcome_for_breaker(&mut reg, &caller.session_id, WorkerStatus::Failed)
            };
            self.emit_breaker_if_some(breaker);
            return Err(HttpErr::internal(format!("failed to launch worker: {err}")));
        }

        self.runtime.emit_event(OrchEvent::WorkerSpawned { worker: record.clone() });
        if let Some(rid) = &resolved_run_id { self.emit_tasks_changed(&caller.session_id, rid); }
        if let (Some(bot_id), Some(item_id)) = (caller_bot_id.as_deref(), resolved_bot_item_id.as_deref()) {
            let _ = crate::host_spi::link_worker_to_item(bot_id, item_id, &worker_id, Some(&record.title));
        }
        self.persist_state();
        Ok(json!({ "ok": true, "worker": record }))
    }

    pub(super) fn handle_send(&self, caller: &Caller, req: &Request) -> Result<Value, HttpErr> {
        let body: SendRequest = parse_json(req, "send")?;
        let (wid, message) = (body.worker_id.trim(), body.message.trim());
        if wid.is_empty() || message.is_empty() { return Err(HttpErr::bad_request("workerId and message are required")); }
        {
            let reg = self.registry.lock_or_recover();
            let w = reg.workers.get(wid).ok_or_else(|| HttpErr::not_found(format!("unknown worker: {wid}")))?;
            if w.parent_session_id != caller.session_id {
                return Err(HttpErr::forbidden("only the coordinator session that spawned this worker may send messages to it"));
            }
        }
        Ok(json!({ "ok": true, "worker": self.deliver_send(wid, message)? }))
    }

    pub(super) fn handle_ask(&self, caller: &Caller, req: &Request) -> Result<Value, HttpErr> {
        let body: AskRequest = parse_json(req, "ask")?;
        let question = body.question.trim();
        if question.is_empty() { return Err(HttpErr::bad_request("question must not be empty")); }
        let options: Vec<_> = body.options.into_iter().map(|o| o.trim().to_string()).filter(|o| !o.is_empty()).collect();
        let updated = {
            let mut reg = self.registry.lock_or_recover();
            let wid = self.resolve_worker_for_caller(&reg, caller, body.worker_id.as_deref())?;
            let w = reg.workers.get_mut(&wid).ok_or_else(|| HttpErr::not_found(format!("unknown worker: {wid}")))?;
            if matches!(w.status, WorkerStatus::Failed | WorkerStatus::Cancelled) {
                return Err(HttpErr::conflict(format!("worker in {:?} state cannot ask questions", w.status)));
            }
            let now = now_ms();
            w.status = WorkerStatus::WaitingAnswer;
            w.pending_question = Some(PendingQuestion { question: question.to_string(), options, asked_at: now });
            w.updated_at = now;
            w.clone()
        };
        self.runtime.emit_event(OrchEvent::WorkerAsked { worker: updated.clone() });
        if let Some(pq) = &updated.pending_question {
            self.enqueue_wake(&updated.parent_session_id, WakeItem {
                worker_id: updated.id.clone(), worker_title: updated.title.clone(), agent: updated.agent.clone(),
                kind: WakeKind::Ask, status: updated.status, text: pq.question.clone(),
                options: pq.options.clone(), artifacts: Vec::new(), created_at: pq.asked_at,
            });
        }
        Ok(json!({ "ok": true, "worker": updated }))
    }

    pub(super) fn handle_done(&self, caller: &Caller, req: &Request) -> Result<Value, HttpErr> {
        let body: DoneRequest = parse_json(req, "done")?;
        let summary = body.summary.trim();
        if summary.is_empty() { return Err(HttpErr::bad_request("summary must not be empty")); }
        let status = match trim_opt(body.status.as_deref()).as_deref() {
            None | Some("completed") => WorkerStatus::Completed,
            Some("failed") => WorkerStatus::Failed,
            Some(o) => return Err(HttpErr::bad_request(format!("unsupported done status '{o}'; allowed: completed, failed"))),
        };
        let artifacts: Vec<_> = body.artifacts.into_iter().map(|a| a.trim().to_string()).filter(|a| !a.is_empty()).collect();
        let bundle = {
            let mut reg = self.registry.lock_or_recover();
            let wid = self.resolve_worker_for_caller(&reg, caller, body.worker_id.as_deref())?;
            if reg.workers.get(&wid).is_some_and(|w| w.status == WorkerStatus::Cancelled) {
                return Err(HttpErr::conflict("cancelled worker cannot report done"));
            }
            let sr = if status == WorkerStatus::Completed { "completed" } else { "error" };
            finish_worker_locked(
                &mut reg, &wid, status, sr, Some(summary.to_string()), Some(artifacts), now_ms(), Some(self.idle_reap_delay),
            ).ok_or_else(|| HttpErr::not_found(format!("unknown worker: {wid}")))?
        };
        let updated = bundle.0.clone();
        let kind = if updated.status == WorkerStatus::Failed { WakeKind::Failed } else { WakeKind::Done };
        self.finalize_worker_completion(bundle, kind);
        Ok(json!({ "ok": true, "worker": updated }))
    }

    pub(super) fn handle_stop(&self, caller: &Caller, req: &Request) -> Result<Value, HttpErr> {
        let body: StopRequest = parse_json(req, "stop")?;
        let (stopped, changes) = {
            let mut reg = self.registry.lock_or_recover();
            let ids: Vec<String> = if body.all {
                reg.workers.values().filter(|w| self.caller_owns_worker(&reg, caller, w) && w.status.is_active())
                    .map(|w| w.id.clone()).collect()
            } else {
                let wid = trim_opt(body.worker_id.as_deref()).ok_or_else(|| HttpErr::bad_request("specify workerId or all=true"))?;
                let w = reg.workers.get(&wid).ok_or_else(|| HttpErr::not_found(format!("unknown worker: {wid}")))?;
                if !self.caller_owns_worker(&reg, caller, w) {
                    return Err(HttpErr::forbidden("only the coordinator session that spawned this worker may stop it"));
                }
                vec![wid]
            };
            cancel_workers_locked(&mut reg, &ids, now_ms())
        };
        self.finalize_stopped_workers(&stopped, changes);
        Ok(json!({ "ok": true, "stopped": stopped }))
    }

    pub(super) fn handle_reset_breaker(&self, caller: &Caller) -> Result<Value, HttpErr> {
        if self.is_caller_a_worker(&self.registry.lock_or_recover(), caller) {
            return Err(HttpErr::forbidden("workers cannot reset the circuit breaker"));
        }
        Ok(json!({ "ok": true, "reset": self.reset_circuit_breaker(&caller.session_id, false) }))
    }

    pub(super) fn handle_resume(&self, caller: &Caller, req: &Request) -> Result<Value, HttpErr> {
        let body: ResumeRequest = parse_json(req, "resume")?;
        let wid = body.worker_id.trim();
        if wid.is_empty() { return Err(HttpErr::bad_request("workerId is required")); }
        {
            let reg = self.registry.lock_or_recover();
            let w = reg.workers.get(wid).ok_or_else(|| HttpErr::not_found(format!("unknown worker: {wid}")))?;
            if w.parent_session_id != caller.session_id {
                return Err(HttpErr::forbidden("worker belongs to a different session"));
            }
        }
        let resumed = self.resume_worker(wid, body.message.as_deref()).map_err(HttpErr::conflict)?;
        Ok(json!({ "ok": true, "worker": resumed }))
    }
}
