//! Host-side orchestration RPC dispatch and parent-session state probe.

use serde_json::{json, Value};

use crate::orchestration::{LaunchContext, OrchRole};

use super::server::HostShared;

fn required_str<'a>(payload: &'a Value, key: &'a str) -> Result<&'a str, String> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("missing {key}"))
}

fn optional_str<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn to_json<T: serde::Serialize>(value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

pub(super) fn handle_orch(shared: &HostShared, op: &str, payload: Value) -> Result<Value, String> {
    if op == "shutdown_orchestration" {
        shared.shutdown_orchestration();
        return Ok(json!({ "ok": true }));
    }
    let service = shared
        .orchestration_service()
        .ok_or_else(|| "orchestration service is not running in this host".to_string())?;
    match op {
        "list_workers" => {
            let workers = match optional_str(&payload, "parentSessionId") {
                Some(parent) => service.list_workers(parent),
                None => service.list_all_workers(),
            };
            to_json(workers)
        }
        "stop_worker" => {
            let worker_id = required_str(&payload, "workerId")?;
            to_json(service.stop_worker_from_ui(worker_id)?)
        }
        "stop_all" => {
            let parent = required_str(&payload, "parentSessionId")?;
            to_json(service.stop_all_for_parent_from_ui(parent))
        }
        "close_workers" => {
            let ids: Vec<String> = payload
                .get("workerIds")
                .cloned()
                .ok_or_else(|| "missing workerIds".to_string())
                .and_then(|value| {
                    serde_json::from_value(value).map_err(|error| error.to_string())
                })?;
            Ok(json!(service.close_workers_from_ui(&ids)))
        }
        "list_notices" => to_json(service.list_manual_notices()),
        "dismiss_notices" => {
            let parent = required_str(&payload, "parentSessionId")?;
            to_json(service.take_manual_notices(parent))
        }
        "list_circuit_breakers" => to_json(service.list_circuit_breakers()),
        "reset_circuit_breaker" => {
            let parent = required_str(&payload, "parentSessionId")?;
            let only_if_open = payload
                .get("onlyIfOpen")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Ok(json!(service.reset_circuit_breaker(parent, only_if_open)))
        }
        "worktree_diff" => to_json(service.worktree_diff(required_str(&payload, "workerId")?)?),
        "worktree_merge" => to_json(service.worktree_merge(required_str(&payload, "workerId")?)?),
        "resume_worker" => {
            let worker_id = required_str(&payload, "workerId")?;
            let message = optional_str(&payload, "message");
            to_json(service.resume_worker(worker_id, message)?)
        }
        "send_to_worker" => {
            let worker_id = required_str(&payload, "workerId")?;
            let message = required_str(&payload, "message")?;
            to_json(service.send_to_worker(worker_id, message)?)
        }
        "list_runs" => to_json(service.list_runs(optional_str(&payload, "parentSessionId"))),
        "list_tasks" => {
            let ready_only = payload
                .get("readyOnly")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            to_json(service.list_tasks(
                optional_str(&payload, "parentSessionId"),
                optional_str(&payload, "runId"),
                ready_only,
            ))
        }
        "decide_gate" => {
            let task_id = required_str(&payload, "taskId")?;
            let approved = payload
                .get("approved")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let note = optional_str(&payload, "note");
            to_json(service.decide_gate(task_id, approved, note)?)
        }
        "worktree_clean" => {
            let worker_id = required_str(&payload, "workerId")?;
            let force = payload.get("force").and_then(Value::as_bool).unwrap_or(false);
            to_json(service.worktree_clean(worker_id, force)?)
        }
        "env_for_launch" => {
            let ctx = LaunchContext {
                session_id: required_str(&payload, "sessionId")?.to_string(),
                role: if payload.get("role").and_then(Value::as_str) == Some("worker") {
                    OrchRole::Worker
                } else {
                    OrchRole::Coordinator
                },
                worker_id: optional_str(&payload, "workerId").map(ToOwned::to_owned),
            };
            to_json(service.env_for_launch(&ctx))
        }
        "http_endpoint" => {
            let (url, token) = service.endpoint();
            Ok(json!({ "url": url, "token": token }))
        }
        other => Err(format!("unknown orchestration op: {other}")),
    }
}

pub(super) fn parent_session_state(session_id: &str) -> Value {
    match crate::chat_process::parent_session_state(session_id) {
        crate::orchestration::ParentSessionState::RpcIdle { tab_id, agent } => {
            json!({ "state": "rpc_idle", "tabId": tab_id, "agent": agent })
        }
        crate::orchestration::ParentSessionState::RpcBusy { tab_id, agent } => {
            json!({ "state": "rpc_busy", "tabId": tab_id, "agent": agent })
        }
        crate::orchestration::ParentSessionState::TerminalOrOffline => {
            json!({ "state": "offline" })
        }
    }
}
