//! Authenticated request dispatch and session lifecycle RPCs.

use std::io::BufReader;
use std::net::TcpStream;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::host_spi::{SingleTurnEvent, SingleTurnSink};
use crate::lock::LockOrRecover;

use super::protocol::{
    encode_line, ClientRole, LaunchEnvelope, Request, Response,
};
use super::server::{is_http_method_line, HostShared};
use super::server_conn::{read_poll_line, send_reply, ConnHandle};
use super::server_orch_ops;
use super::session_host::SessionHost;
pub(super) fn serve_requests(
    reader: &mut BufReader<TcpStream>,
    shared: &Arc<HostShared>,
    conn: &Arc<ConnHandle>,
    role: ClientRole,
) {
    let mut partial = Vec::new();
    loop {
        let line = match read_poll_line(reader, &mut partial, shared, conn) {
            Ok(line) => line,
            Err(()) => return,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_http_method_line(trimmed) || !trimmed.starts_with('{') {
            return;
        }
        let Ok(request) = serde_json::from_str::<Request>(trimmed) else {
            return;
        };
        match request {
            Request::Hello(_) => return,
            Request::Ping { rid } => {
                if !send_reply(conn, Response::ok(rid, json!({ "pong": true }))) {
                    return;
                }
            }
            Request::Stats { rid } => {
                if !send_reply(conn, Response::ok(rid, shared.stats_value())) {
                    return;
                }
            }
            Request::ListSessions { rid } => {
                let sessions: Vec<Value> =
                    shared.sessions_snapshot().iter().map(|s| s.summary()).collect();
                let result = json!({
                    "hostEpoch": shared.host_epoch,
                    "draining": shared.draining.load(Ordering::SeqCst),
                    "sessions": sessions,
                });
                if !send_reply(conn, Response::ok(rid, result)) {
                    return;
                }
            }
            Request::OpenSession { rid, envelope } => {
                if !is_controller(role) {
                    if !send_reply(conn, Response::err(rid, "forbidden for this client role")) {
                        return;
                    }
                    continue;
                }
                if shared.draining.load(Ordering::SeqCst) {
                    if !send_reply(conn, Response::err(rid, "agent host is draining")) {
                        return;
                    }
                    continue;
                }
                match open_session(shared, &envelope) {
                    Ok((session, reused)) => {
                        let result = session.open_result(reused);
                        if !send_reply(conn, Response::ok(rid, result)) {
                            return;
                        }
                    }
                    Err(error) => {
                        if !send_reply(conn, Response::err(rid, error)) {
                            return;
                        }
                    }
                }
            }
            Request::AttachSession { rid, tab_id, after_seq } => {
                let Some(session) = get_session(shared, &tab_id) else {
                    if !send_reply(conn, Response::err(rid, "This tab has no chat process")) {
                        return;
                    }
                    continue;
                };
                if session.attach(conn, rid, after_seq).is_err() {
                    return;
                }
            }
            Request::SendLine { rid, tab_id, line, client_op_id } => {
                if !matches!(role, ClientRole::Controller | ClientRole::Bridge) {
                    if !send_reply(conn, Response::err(rid, "forbidden for this client role")) {
                        return;
                    }
                    continue;
                }
                let Some(session) = get_session(shared, &tab_id) else {
                    if !send_reply(conn, Response::err(rid, "This tab has no chat process")) {
                        return;
                    }
                    continue;
                };
                let response = match session.send_line(&line, client_op_id.as_deref()) {
                    Ok(result) => Response::ok(rid, result),
                    Err(error) => Response::err(rid, error),
                };
                if !send_reply(conn, response) {
                    return;
                }
            }
            Request::SendPrompt { rid, tab_id, agent, text, client_op_id } => {
                if !matches!(role, ClientRole::Controller | ClientRole::Bridge) {
                    if !send_reply(conn, Response::err(rid, "forbidden for this client role")) {
                        return;
                    }
                    continue;
                }
                let Some(session) = get_session(shared, &tab_id) else {
                    if !send_reply(conn, Response::err(rid, "This tab has no chat process")) {
                        return;
                    }
                    continue;
                };
                let response = match session.send_prompt(&agent, &text, client_op_id.as_deref()) {
                    Ok(result) => Response::ok(rid, result),
                    Err(error) => Response::err(rid, error),
                };
                if !send_reply(conn, response) {
                    return;
                }
            }
            Request::SendPromptImages { rid, tab_id, agent, text, images, client_op_id } => {
                if !matches!(role, ClientRole::Controller | ClientRole::Bridge) {
                    if !send_reply(conn, Response::err(rid, "forbidden for this client role")) {
                        return;
                    }
                    continue;
                }
                let Some(session) = get_session(shared, &tab_id) else {
                    if !send_reply(conn, Response::err(rid, "This tab has no chat process")) {
                        return;
                    }
                    continue;
                };
                let response = match session.send_prompt_images(&agent, &text, &images, client_op_id.as_deref()) {
                    Ok(result) => Response::ok(rid, result),
                    Err(error) => Response::err(rid, error),
                };
                if !send_reply(conn, response) {
                    return;
                }
            }
            Request::CloseSession { rid, tab_id, reason } => {
                if !is_controller(role) {
                    if !send_reply(conn, Response::err(rid, "forbidden for this client role")) {
                        return;
                    }
                    continue;
                }
                let reason = if reason.trim().is_empty() { "user-close" } else { reason.trim() };
                let closed = close_session(shared, &tab_id, reason);
                if !send_reply(conn, Response::ok(rid, json!({ "closed": closed }))) {
                    return;
                }
            }
            Request::SoftDrain { rid, reason: _ } => {
                if !is_controller(role) {
                    if !send_reply(conn, Response::err(rid, "forbidden for this client role")) {
                        return;
                    }
                    continue;
                }
                shared.draining.store(true, Ordering::SeqCst);
                shared.mark_discovery_draining();
                let active = shared.has_active_work();
                let (live, active_count, pending) = shared.counts();
                let result = json!({
                    "draining": true,
                    "exiting": !active,
                    "activeSessions": active_count,
                    "liveSessions": live,
                    "pendingApprovals": pending,
                });
                if let Ok(line) = encode_line(&Response::ok(rid, result)) {
                    flush_control_reply(conn, &line);
                }
                if !active {
                    shared.shutdown.store(true, Ordering::SeqCst);
                    return;
                }
            }
            Request::ShutdownAll { rid } => {
                if !is_controller(role) {
                    if !send_reply(conn, Response::err(rid, "forbidden for this client role")) {
                        return;
                    }
                    continue;
                }
                shared.shutdown_orchestration();
                shared.close_all_sessions("shutdown-all");                if let Ok(line) = encode_line(&Response::ok(rid, json!({ "shuttingDown": true }))) {
                    flush_control_reply(conn, &line);
                }
                shared.shutdown.store(true, Ordering::SeqCst);
                return;
            }
            Request::Orch { rid, op, payload } => {
                if !is_controller(role) {
                    if !send_reply(conn, Response::err(rid, "forbidden for this client role")) {
                        return;
                    }
                    continue;
                }
                let response = match server_orch_ops::handle_orch(shared, &op, payload) {
                    Ok(result) => Response::ok(rid, result),
                    Err(error) => Response::err(rid, error),
                };
                if !send_reply(conn, response) {
                    return;
                }
            }
            Request::SubscribeOrchEvents { rid } => {
                if !is_controller(role) {
                    if !send_reply(conn, Response::err(rid, "forbidden for this client role")) {
                        return;
                    }
                    continue;
                }
                shared.subscribe_orch(Arc::clone(conn));
                if !send_reply(conn, Response::ok(rid, json!({ "subscribed": true }))) {
                    return;
                }
            }
            Request::ParentSessionState { rid, session_id } => {
                let result = server_orch_ops::parent_session_state(&session_id);
                if !send_reply(conn, Response::ok(rid, result)) {
                    return;
                }
            }
            Request::RunSingleTurn { rid, request, context } => {
                if !is_controller(role) {
                    if !send_reply(conn, Response::err(rid, "forbidden for this client role")) {
                        return;
                    }
                    continue;
                }
                let run_id = request.run_id.clone();
                shared.begin_automation_run(&run_id);
                let _guard = LiveAutomationGuard {
                    shared: Arc::clone(shared),
                    run_id: run_id.clone(),
                };
                let sink = ConnectionTurnSink {
                    conn: Arc::clone(conn),
                    run_id,
                };
                let response = match crate::chat_process::run_single_turn_resolved(
                    *request,
                    context,
                    &sink,
                ) {
                    Ok(result) => match serde_json::to_value(result) {
                        Ok(value) => Response::ok(rid, value),
                        Err(error) => Response::err(rid, error.to_string()),
                    },
                    Err(error) => Response::err(rid, error),
                };
                if !send_reply(conn, response) {
                    return;
                }
            }
            Request::ShutdownIfIdle { rid } => {
                if !is_controller(role) {
                    if !send_reply(conn, Response::err(rid, "forbidden for this client role")) {
                        return;
                    }
                    continue;
                }
                let idle = shared.is_idle();
                let (live, active, pending) = shared.counts();
                let result = json!({
                    "shuttingDown": idle,
                    "liveSessions": live,
                    "activeTurns": active,
                    "pendingApprovals": pending,
                });
                if let Ok(line) = encode_line(&Response::ok(rid, result)) {
                    flush_control_reply(conn, &line);
                }
                if idle {
                    shared.shutdown.store(true, Ordering::SeqCst);
                    return;
                }
            }
        }
    }
}

/// Wait briefly for a control reply to flush without tearing down a healthy
/// connection when the writer thread is only temporarily behind. Connections
/// whose writer thread died are already marked closed and skipped.
fn flush_control_reply(conn: &ConnHandle, line: &str) {
    if line.is_empty() {
        return;
    }
    if let Err(error) = conn.send_wait(line) {
        crate::log::log(
            "agent-host",
            "control reply flush did not complete",
            Some(&error),
        );
    }
}

struct LiveAutomationGuard {
    shared: Arc<HostShared>,
    run_id: String,
}

impl Drop for LiveAutomationGuard {
    fn drop(&mut self) {
        self.shared.end_automation_run(&self.run_id);
    }
}

struct ConnectionTurnSink {
    conn: Arc<ConnHandle>,
    run_id: String,
}

impl SingleTurnSink for ConnectionTurnSink {
    fn on_event(&self, event: SingleTurnEvent) {
        let Ok(line) = encode_line(&Response::TurnEvent {
            run_id: self.run_id.clone(),
            event,
        }) else {
            return;
        };
        let _ = self.conn.try_send_line(&line);
    }
}

fn is_controller(role: ClientRole) -> bool {
    matches!(role, ClientRole::Controller)
}

fn get_session(shared: &HostShared, tab_id: &str) -> Option<Arc<SessionHost>> {
    shared.sessions.lock_or_recover().get(tab_id).cloned()
}

fn open_session(
    shared: &Arc<HostShared>,
    envelope: &LaunchEnvelope,
) -> Result<(Arc<SessionHost>, bool), String> {
    let _open_work = shared.open_work_guard();
    let _open_guard = shared.open_lock.lock_or_recover();
    let tab_id = envelope.spec.tab_id.clone();
    if let Some(existing) = get_session(shared, &tab_id) {
        if existing.is_running() && existing.matches_spec(&envelope.spec) {
            return Ok((existing, true));
        }
        let removed = {
            let mut map = shared.sessions.lock_or_recover();
            if map
                .get(&tab_id)
                .is_some_and(|current| Arc::ptr_eq(current, &existing))
            {
                map.remove(&tab_id)
            } else {
                None
            }
        };
        if let Some(old) = removed {
            old.shutdown("replaced");
        }
    }
    let session = SessionHost::spawn(&shared.data_dir, envelope, shared.config.log_config)?;
    shared
        .sessions
        .lock_or_recover()
        .insert(tab_id, Arc::clone(&session));
    Ok((session, false))
}

fn close_session(shared: &HostShared, tab_id: &str, reason: &str) -> bool {
    let session = shared.sessions.lock_or_recover().remove(tab_id);
    if let Some(session) = session {
        session.shutdown(reason);
        true
    } else {
        false
    }
}
