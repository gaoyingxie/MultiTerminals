//! IPC proxy backing the UI-side `orchestration` surface when the agent host
//! owns the control plane (`--agent-host`). Every call is forwarded to the
//! host's `Request::Orch` RPC; events stream back on a dedicated connection.

use std::io::BufReader;
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::agent_host::protocol::{
    self, ClientRole, HelloRequest, Request, Response, PROTOCOL_VERSION,
};
use crate::agent_host::runtime;
use crate::agent_host::AgentHostClient;
use crate::lock::LockOrRecover;

use super::types::{
    CircuitBreakerSnapshot, LaunchContext, OrchEvent, OrchEventSink, OrchRun, OrchTask,
    ParentNoticeSnapshot, WakeItem, WorkerRecord, WorktreeDiffSnapshot, WorktreeMergeResult,
};


pub(crate) struct RemoteOrch {
    data_dir: PathBuf,
    conn: Mutex<Option<AgentHostClient>>,
    next_rid: AtomicU64,
    shutdown: AtomicBool,
}

impl RemoteOrch {
    pub(crate) fn start(data_dir: PathBuf, events: Arc<dyn OrchEventSink>) -> Arc<Self> {
        let remote = Arc::new(Self {
            data_dir: data_dir.clone(),
            conn: Mutex::new(None),
            next_rid: AtomicU64::new(1),
            shutdown: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&remote);
        let _ = thread::Builder::new()
            .name("mt-orch-remote-events".into())
            .spawn(move || {
                if let Some(remote) = weak.upgrade() {
                    remote.event_loop(data_dir, events);
                }
            });
        remote
    }

    pub(crate) fn disconnect(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        *self.conn.lock_or_recover() = None;
    }

    fn call(&self, op: &str, payload: Value) -> Result<Value, String> {
        let mut guard = self.conn.lock_or_recover();
        let mut last_error = String::new();
        for _ in 0..2 {
            if guard.is_none() {
                let record = runtime::ensure_host_discovery(&self.data_dir)?;
                let client_id = format!("ui-orch-{}", std::process::id());
                let client = AgentHostClient::connect(&record, &client_id, ClientRole::Controller)?;
                *guard = Some(client);
            }
            let rid = self.next_rid.fetch_add(1, Ordering::SeqCst);
            let client = guard
                .as_mut()
                .ok_or_else(|| "agent host client is unavailable".to_string())?;
            let result = client.request(Request::Orch {
                rid,
                op: op.to_string(),
                payload: payload.clone(),
            });
            match result {
                Ok(Response::Reply { ok, result, error, .. }) => {
                    return if ok {
                        Ok(result.unwrap_or(Value::Null))
                    } else {
                        Err(error.unwrap_or_else(|| "orchestration request failed".into()))
                    };
                }
                Ok(other) => {
                    *guard = None;
                    return Err(format!("unexpected orchestration reply: {other:?}"));
                }
                Err(error) => {
                    *guard = None;
                    last_error = error;
                }
            }
        }
        Err(format!("agent host orchestration call failed: {last_error}"))
    }

    fn call_typed<T: DeserializeOwned>(&self, op: &str, payload: Value) -> Result<T, String> {
        let value = self.call(op, payload)?;
        serde_json::from_value(value).map_err(|error| format!("invalid {op} reply: {error}"))
    }

    fn list_or_default<T: DeserializeOwned>(&self, op: &str, payload: Value) -> Vec<T> {
        self.call(op, payload)
            .ok()
            .and_then(|value| serde_json::from_value::<Vec<T>>(value).ok())
            .unwrap_or_default()
    }

    fn event_loop(&self, data_dir: PathBuf, events: Arc<dyn OrchEventSink>) {
        while !self.shutdown.load(Ordering::SeqCst) {
            if self.stream_events_once(&data_dir, &events).is_err() {
                thread::sleep(Duration::from_millis(150));
            }
        }
    }

    fn stream_events_once(
        &self,
        data_dir: &std::path::Path,
        events: &Arc<dyn OrchEventSink>,
    ) -> Result<(), String> {
        let record = runtime::ensure_host_discovery(data_dir)?;
        let addr: SocketAddr = record
            .addr
            .parse()
            .map_err(|error| format!("invalid agent host address: {error}"))?;
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
            .map_err(|error| error.to_string())?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let read_half = stream.try_clone().map_err(|error| error.to_string())?;
        let mut reader = BufReader::new(read_half);
        let hello = Request::Hello(HelloRequest {
            protocol: PROTOCOL_VERSION,
            token: record.token,
            client_id: format!("ui-orch-events-{}", std::process::id()),
            role: ClientRole::Controller,
        });
        protocol::write_json_line(&mut stream, &hello)?;
        let ready_line = protocol::read_line_bounded(&mut reader, protocol::MAX_LINE_BYTES)?
            .ok_or_else(|| "host closed during handshake".to_string())?;
        let ready: Response =
            serde_json::from_str(&ready_line).map_err(|error| error.to_string())?;
        if !matches!(ready, Response::Ready { .. }) {
            return Err("unexpected orchestration event handshake".into());
        }
        protocol::write_json_line(&mut stream, &Request::SubscribeOrchEvents { rid: 1 })?;
        let _ = stream.set_read_timeout(None);
        loop {
            if self.shutdown.load(Ordering::SeqCst) {
                return Ok(());
            }
            let line = match protocol::read_line_bounded(&mut reader, protocol::MAX_LINE_BYTES) {
                Ok(Some(line)) => line,
                _ => return Err("orchestration event stream closed".into()),
            };
            let Ok(response) = serde_json::from_str::<Response>(&line) else {
                continue;
            };
            match response {
                Response::OrchEvent { event } => {
                    if let Ok(event) = serde_json::from_value::<OrchEvent>(event) {
                        crate::orchestration_bot_sync::sync_event(&event);
                        events.emit(event);
                    }
                }
                Response::Reply { ok: false, .. } => {
                    return Err("orchestration event subscription rejected".into());
                }
                _ => {}
            }
        }
    }
}

pub(crate) fn worker_list(remote: &RemoteOrch, parent_session_id: Option<&str>) -> Vec<WorkerRecord> {
    let payload = match parent_session_id {
        Some(parent) => json!({ "parentSessionId": parent }),
        None => Value::Null,
    };
    remote.list_or_default("list_workers", payload)
}

pub(crate) fn list_notices(remote: &RemoteOrch) -> Vec<ParentNoticeSnapshot> {
    remote.list_or_default("list_notices", Value::Null)
}

pub(crate) fn list_breakers(remote: &RemoteOrch) -> Vec<CircuitBreakerSnapshot> {
    remote.list_or_default("list_circuit_breakers", Value::Null)
}

pub(crate) fn list_runs(remote: &RemoteOrch, parent_session_id: Option<&str>) -> Vec<OrchRun> {
    let payload = match parent_session_id {
        Some(parent) => json!({ "parentSessionId": parent }),
        None => Value::Null,
    };
    remote.list_or_default("list_runs", payload)
}

pub(crate) fn list_tasks(
    remote: &RemoteOrch,
    parent_session_id: Option<&str>,
    run_id: Option<&str>,
    ready_only: bool,
) -> Vec<OrchTask> {
    remote.list_or_default(
        "list_tasks",
        json!({
            "parentSessionId": parent_session_id,
            "runId": run_id,
            "readyOnly": ready_only,
        }),
    )
}

pub(crate) fn stop_worker(remote: &RemoteOrch, worker_id: &str) -> Result<WorkerRecord, String> {
    remote.call_typed("stop_worker", json!({ "workerId": worker_id }))
}

pub(crate) fn stop_all(remote: &RemoteOrch, parent_session_id: &str) -> Vec<WorkerRecord> {
    remote.list_or_default("stop_all", json!({ "parentSessionId": parent_session_id }))
}

pub(crate) fn close_workers(remote: &RemoteOrch, worker_ids: &[String]) -> usize {
    remote
        .call("close_workers", json!({ "workerIds": worker_ids }))
        .ok()
        .and_then(|value| value.as_u64())
        .unwrap_or(0) as usize
}

pub(crate) fn dismiss_notices(remote: &RemoteOrch, parent_session_id: &str) -> Vec<WakeItem> {
    remote.list_or_default("dismiss_notices", json!({ "parentSessionId": parent_session_id }))
}

pub(crate) fn reset_breaker(remote: &RemoteOrch, parent_session_id: &str) -> bool {
    remote
        .call("reset_circuit_breaker", json!({ "parentSessionId": parent_session_id }))
        .ok()
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

pub(crate) fn worktree_diff(remote: &RemoteOrch, worker_id: &str) -> Result<WorktreeDiffSnapshot, String> {
    remote.call_typed("worktree_diff", json!({ "workerId": worker_id }))
}

pub(crate) fn worktree_merge(remote: &RemoteOrch, worker_id: &str) -> Result<WorktreeMergeResult, String> {
    remote.call_typed("worktree_merge", json!({ "workerId": worker_id }))
}

pub(crate) fn resume_worker(
    remote: &RemoteOrch,
    worker_id: &str,
    message: Option<&str>,
) -> Result<WorkerRecord, String> {
    remote.call_typed(
        "resume_worker",
        json!({ "workerId": worker_id, "message": message }),
    )
}

pub(crate) fn send_to_worker(
    remote: &RemoteOrch,
    worker_id: &str,
    message: &str,
) -> Result<WorkerRecord, String> {
    remote.call_typed(
        "send_to_worker",
        json!({ "workerId": worker_id, "message": message }),
    )
}

pub(crate) fn decide_gate(
    remote: &RemoteOrch,
    task_id: &str,
    approved: bool,
    note: Option<&str>,
) -> Result<OrchTask, String> {
    remote.call_typed(
        "decide_gate",
        json!({ "taskId": task_id, "approved": approved, "note": note }),
    )
}

pub(crate) fn worktree_clean(
    remote: &RemoteOrch,
    worker_id: &str,
    force: bool,
) -> Result<WorkerRecord, String> {
    remote.call_typed(
        "worktree_clean",
        json!({ "workerId": worker_id, "force": force }),
    )
}

pub(crate) fn env_for_launch(remote: &RemoteOrch, ctx: &LaunchContext) -> Vec<(String, String)> {
    remote
        .call(
            "env_for_launch",
            json!({
                "sessionId": ctx.session_id,
                "role": ctx.role.as_str(),
                "workerId": ctx.worker_id,
            }),
        )
        .ok()
        .and_then(|value| serde_json::from_value::<Vec<(String, String)>>(value).ok())
        .unwrap_or_default()
}

pub(crate) fn http_endpoint(remote: &RemoteOrch) -> Option<(String, String)> {
    let value = remote.call("http_endpoint", Value::Null).ok()?;
    Some((
        value.get("url")?.as_str()?.to_string(),
        value.get("token")?.as_str()?.to_string(),
    ))
}

pub(crate) fn shutdown_orchestration(remote: &RemoteOrch) {
    let _ = remote.call("shutdown_orchestration", Value::Null);
}


