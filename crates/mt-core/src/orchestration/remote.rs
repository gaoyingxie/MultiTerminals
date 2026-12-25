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

use crate::agent_host::client::RequestFailure;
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


/// Pure read queries that produce no side effects and can safely be re-issued
/// after a timeout or dropped connection. Deliberately excludes mutating or
/// state-consuming ops such as `dismiss_notices` (`take_manual_notices`),
/// `send_to_worker`, `worktree_merge`, `resume_worker` and `stop_worker`.
pub(crate) fn is_readonly_idempotent_op(op: &str) -> bool {
    matches!(
        op,
        "list_workers"
            | "list_notices"
            | "list_circuit_breakers"
            | "worktree_diff"
            | "list_runs"
            | "list_tasks"
            | "env_for_launch"
            | "http_endpoint"
    )
}

/// Per-operation client timeouts matched to the host's worst-case execution time
/// (`send_prompt` waits up to 15 s, `worktree_merge` runs `git merge`, `resume_worker`
/// spawns and waits for a thread) instead of a 5 s socket timeout.
pub(crate) fn orch_op_timeout(op: &str) -> Duration {
    match op {
        "worktree_merge" | "resume_worker" => Duration::from_secs(60),
        "send_to_worker" | "stop_all" | "close_workers" => Duration::from_secs(45),
        "worktree_clean" | "worktree_diff" | "stop_worker" | "decide_gate" => Duration::from_secs(30),
        _ => Duration::from_secs(20),
    }
}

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
        let timeout = orch_op_timeout(op);
        let mut last_error = String::new();
        for attempt in 0..2 {
            if guard.is_none() {
                match runtime::ensure_host_discovery(&self.data_dir).and_then(|record| {
                    let client_id = format!("ui-orch-{}", std::process::id());
                    AgentHostClient::connect(&record, &client_id, ClientRole::Controller)
                }) {
                    Ok(client) => *guard = Some(client),
                    Err(error) => {
                        last_error = error;
                        if attempt == 0 {
                            thread::sleep(Duration::from_millis(100));
                            continue;
                        }
                        return Err(format!(
                            "agent host orchestration connect failed: {last_error}"
                        ));
                    }
                }
            }
            let rid = self.next_rid.fetch_add(1, Ordering::SeqCst);
            let client = guard
                .as_mut()
                .ok_or_else(|| "agent host client is unavailable".to_string())?;
            let result = client.request_classified(
                Request::Orch {
                    rid,
                    op: op.to_string(),
                    payload: payload.clone(),
                },
                timeout,
            );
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
                Err(failure) => {
                    *guard = None;
                    last_error = failure.to_string();
                    // Only retry when we know the host never received the request,
                    // or when the operation is a pure read that cannot double-run.
                    let retryable = if failure.was_not_sent() {
                        true
                    } else if is_readonly_idempotent_op(op) {
                        matches!(
                            failure,
                            RequestFailure::TimedOut(_) | RequestFailure::Disconnected(_)
                        )
                    } else {
                        false
                    };
                    if !retryable || attempt == 1 {
                        if !failure.was_not_sent() && !is_readonly_idempotent_op(op) {
                            return Err(format!(
                                "orchestration {op} did not confirm completion ({last_error}); not retried because {op} is not idempotent and may still be executing on the host (re-read worker/task state before retrying)"
                            ));
                        }
                        return Err(format!(
                            "agent host orchestration call failed: {last_error}"
                        ));
                    }
                    thread::sleep(Duration::from_millis(50));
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
        let _ = (stream.set_read_timeout(None), reader.get_ref().set_read_timeout(None));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "mt-orch-remote-{label}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn retry_whitelist_contains_only_pure_reads_and_timeouts_match_host_work() {
        for op in [
            "list_workers", "list_notices", "list_circuit_breakers", "worktree_diff",
            "list_runs", "list_tasks", "env_for_launch", "http_endpoint",
        ] {
            assert!(is_readonly_idempotent_op(op), "{op} should be retried safely");
        }
        for op in [
            "send_to_worker", "worktree_merge", "resume_worker", "stop_worker", "stop_all",
            "close_workers", "dismiss_notices", "decide_gate", "worktree_clean",
            "reset_circuit_breaker", "shutdown_orchestration",
        ] {
            assert!(!is_readonly_idempotent_op(op), "{op} must never be retried after send");
        }
        assert!(orch_op_timeout("worktree_merge") >= Duration::from_secs(60));
        assert!(orch_op_timeout("resume_worker") >= Duration::from_secs(30));
        assert!(orch_op_timeout("send_to_worker") > Duration::from_secs(15));
        assert!(orch_op_timeout("list_workers") >= Duration::from_secs(10));
    }

    fn spawn_stub_host<F>(dir: &std::path::Path, handler: F) -> (Arc<AtomicBool>, std::thread::JoinHandle<()>)
    where
        F: Fn(Request, u64) -> Option<Value> + Send + Sync + 'static,
        // Returns Some(value) to reply ok(value), None to close the connection without replying.
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let token = "ab".repeat(32);
        protocol::write_discovery(
            dir,
            &protocol::DiscoveryRecord {
                protocol: PROTOCOL_VERSION,
                min_compatible_protocol: PROTOCOL_VERSION,
                app_version: env!("CARGO_PKG_VERSION").to_string(),
                addr: addr.to_string(),
                token: token.clone(),
                pid: std::process::id(),
                host_epoch: 42,
                draining: false,
                started_at: "2026-01-01T00:00:00.000Z".to_string(),
            },
        )
        .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let handler = Arc::new(handler);
        let handle = std::thread::spawn(move || {
            let mut conns = Vec::new();
            while !stop_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        let token = token.clone();
                        let handler = Arc::clone(&handler);
                        conns.push(std::thread::spawn(move || {
                            let Ok(read_half) = stream.try_clone() else { return; };
                            let mut reader = BufReader::new(read_half);
                            let mut next_rid = 1u64;
                            loop {
                                let line = match protocol::read_line_bounded(
                                    &mut reader,
                                    protocol::MAX_LINE_BYTES,
                                ) {
                                    Ok(Some(line)) => line,
                                    _ => return,
                                };
                                let Ok(req) = serde_json::from_str::<Request>(&line) else {
                                    return;
                                };
                                match req {
                                    Request::Hello(hello) => {
                                        if hello.token != token {
                                            return;
                                        }
                                        let ready = Response::ready(
                                            PROTOCOL_VERSION,
                                            env!("CARGO_PKG_VERSION"),
                                            std::process::id(),
                                            42,
                                            false,
                                        );
                                        if protocol::write_json_line(&mut stream, &ready).is_err() {
                                            return;
                                        }
                                    }
                                    other => {
                                        let rid = other.rid().unwrap_or(next_rid);
                                        next_rid += 1;
                                        match handler(other, rid) {
                                            Some(value) => {
                                                if protocol::write_json_line(
                                                    &mut stream,
                                                    &Response::ok(rid, value),
                                                )
                                                .is_err()
                                                {
                                                    return;
                                                }
                                            }
                                            None => return,
                                        }
                                    }
                                }
                            }
                        }));
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
            }
            drop(conns);
        });
        (stop, handle)
    }

    fn stub_orch(dir: &std::path::Path) -> RemoteOrch {
        RemoteOrch {
            data_dir: dir.to_path_buf(),
            conn: Mutex::new(None),
            next_rid: AtomicU64::new(1),
            shutdown: AtomicBool::new(false),
        }
    }

    #[test]
    fn non_idempotent_orch_op_is_not_resent_after_connection_drop() {
        let dir = TestDir::new("nonidem");
        let count = Arc::new(AtomicUsize::new(0));
        let count_server = Arc::clone(&count);
        let (stop, handle) = spawn_stub_host(dir.0.as_path(), move |req, _| match req {
            Request::Orch { op, .. } => {
                assert_eq!(op, "send_to_worker");
                count_server.fetch_add(1, Ordering::SeqCst);
                None // close socket after receiving the request, without replying
            }
            _ => Some(Value::Null),
        });
        let orch = stub_orch(&dir.0);
        let error = orch
            .call("send_to_worker", json!({ "workerId": "w1", "message": "hi" }))
            .unwrap_err();
        assert!(error.contains("not retried"), "{error}");
        std::thread::sleep(Duration::from_millis(150));
        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1, "non-idempotent op reached host once");
    }

    #[test]
    fn readonly_orch_op_is_resent_once_after_connection_drop() {
        let dir = TestDir::new("readonly");
        let count = Arc::new(AtomicUsize::new(0));
        let count_server = Arc::clone(&count);
        let (stop, handle) = spawn_stub_host(dir.0.as_path(), move |req, _| match req {
            Request::Orch { op, .. } => {
                assert_eq!(op, "list_workers");
                if count_server.fetch_add(1, Ordering::SeqCst) == 0 {
                    None
                } else {
                    Some(json!([]))
                }
            }
            _ => Some(Value::Null),
        });
        let orch = stub_orch(&dir.0);
        let value = orch.call("list_workers", Value::Null).unwrap();
        assert_eq!(value, json!([]));
        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 2, "read-only op retried on fresh connection");
    }

    #[test]
    fn agent_host_client_request_classified_distinguishes_timeout_and_not_sent() {
        let dir = TestDir::new("classified");
        let (stop, handle) = spawn_stub_host(dir.0.as_path(), |req, _| {
            if matches!(req, Request::Orch { .. }) {
                std::thread::sleep(Duration::from_millis(250));
            }
            Some(json!({"pong": true}))
        });
        let record = protocol::read_discovery(&dir.0).unwrap();
        let mut client = AgentHostClient::connect(&record, "classified-test", ClientRole::Controller)
            .unwrap();
        let not_sent = client
            .request_classified(
                Request::Hello(HelloRequest {
                    protocol: PROTOCOL_VERSION,
                    token: record.token.clone(),
                    client_id: "x".into(),
                    role: ClientRole::Controller,
                }),
                Duration::from_secs(1),
            )
            .unwrap_err();
        assert!(not_sent.was_not_sent(), "{not_sent:?}");
        // Connection is still usable after a NotSent error.
        let pong = client.ping(9).unwrap();
        assert!(matches!(pong, Response::Reply { ok: true, .. }));

        let t0 = std::time::Instant::now();
        let timed_res = client.request_classified(
            Request::Orch { rid: 10, op: "send_to_worker".into(), payload: Value::Null },
            Duration::from_millis(60),
        );
        let elapsed = t0.elapsed();
        let timed_out = timed_res.unwrap_err();
        assert!(matches!(timed_out, RequestFailure::TimedOut(_)), "{timed_out:?} after {elapsed:?}");

        let mut fresh = AgentHostClient::connect(&record, "classified-test-2", ClientRole::Controller)
            .unwrap();
        let ok = fresh
            .request_with_timeout(
                Request::Orch { rid: 11, op: "send_to_worker".into(), payload: Value::Null },
                Duration::from_secs(3),
            )
            .unwrap();
        assert!(matches!(ok, Response::Reply { ok: true, .. }));
        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap();
    }
}


