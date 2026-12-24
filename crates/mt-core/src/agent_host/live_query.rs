//! Host discovery probes and IPC helpers used by the UI after launch.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

use super::protocol::{self, ClientRole, Request, Response};
use super::{AgentHostClient, SingleTurnRunContext};

static LAUNCH_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Record whether this UI launch selected the agent-host backend.
pub fn set_launch_active(enabled: bool) { LAUNCH_ACTIVE.store(enabled, Ordering::SeqCst); }

pub fn launch_active() -> bool { LAUNCH_ACTIVE.load(Ordering::SeqCst) }

/// Query the running host for orchestration live worker ids and automation run ids.
pub fn live_work(data_dir: &std::path::Path) -> crate::host_spi::HostLiveWork {
    let Some(value) = host_stats_if_running(data_dir) else {
        return crate::host_spi::HostLiveWork::default();
    };
    let parse_ids = |key: &str| -> Vec<String> {
        value
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    crate::host_spi::HostLiveWork {
        worker_ids: parse_ids("liveWorkerIds"),
        automation_run_ids: parse_ids("liveAutomationRunIds"),
    }
}

fn host_stats_if_running(data_dir: &std::path::Path) -> Option<Value> {
    let record = protocol::read_discovery(data_dir)?;
    if record.protocol != protocol::PROTOCOL_VERSION || !host_pid_alive(record.pid) {
        return None;
    }
    let mut client = AgentHostClient::connect(
        &record,
        &format!("ui-stats-{}", std::process::id()),
        ClientRole::Controller,
    )
    .ok()?;
    match client.stats(1).ok()? {
        Response::Reply { ok: true, result, .. } => result,
        _ => None,
    }
}

fn request_existing_host(
    data_dir: &std::path::Path,
    request: Request,
) -> Option<Result<Value, String>> {
    let record = protocol::read_discovery(data_dir)?;
    if record.protocol != protocol::PROTOCOL_VERSION || !host_pid_alive(record.pid) {
        return None;
    }
    let mut client = AgentHostClient::connect(
        &record,
        &format!("ui-helper-{}", std::process::id()),
        ClientRole::Controller,
    )
    .ok()?;
    Some(match client.request(request) {
        Ok(Response::Reply { ok: true, result, .. }) => Ok(result.unwrap_or(Value::Null)),
        Ok(Response::Reply { ok: false, error, .. }) => {
            Err(error.unwrap_or_else(|| "agent host request failed".into()))
        }
        Ok(other) => Err(format!("unexpected agent host reply: {other:?}")),
        Err(error) => Err(error),
    })
}

fn host_pid_alive(pid: u32) -> bool {
    crate::agent_process::read_process_table().iter().any(|row| row.pid == pid)
}

/// Query the host for a parent chat session's busy/idle state, without spawning one.
pub fn remote_parent_session_state(
    data_dir: &std::path::Path,
    session_id: &str,
) -> Option<crate::orchestration::ParentSessionState> {
    let result = request_existing_host(
        data_dir,
        Request::ParentSessionState {
            rid: 1,
            session_id: session_id.to_string(),
        },
    )?
    .ok()?;
    let state = result.get("state")?.as_str()?;
    let tab_id = result
        .get("tabId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let agent = result
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Some(match state {
        "rpc_idle" => crate::orchestration::ParentSessionState::RpcIdle { tab_id, agent },
        "rpc_busy" => crate::orchestration::ParentSessionState::RpcBusy { tab_id, agent },
        _ => crate::orchestration::ParentSessionState::TerminalOrOffline,
    })
}

/// Send a prompt to a host session if the host is running.
pub fn remote_send_prompt(
    data_dir: &std::path::Path,
    tab_id: &str,
    agent: &str,
    text: &str,
) -> Option<Result<(), String>> {
    let request = Request::SendPrompt {
        rid: 1,
        tab_id: tab_id.to_string(),
        agent: agent.to_string(),
        text: text.to_string(),
        client_op_id: None,
    };
    request_existing_host(data_dir, request).map(|result| result.map(|_| ()))
}

/// Close a host session if the host is running.
pub fn remote_close_session(
    data_dir: &std::path::Path,
    tab_id: &str,
    reason: &str,
) -> Option<Result<(), String>> {
    let request = Request::CloseSession {
        rid: 1,
        tab_id: tab_id.to_string(),
        reason: reason.to_string(),
    };
    request_existing_host(data_dir, request).map(|result| result.map(|_| ()))
}

/// Ask a running agent host to stop orchestration and sessions, then exit.
pub fn shutdown_host(data_dir: &std::path::Path) -> Option<Result<(), String>> {
    request_existing_host(data_dir, Request::ShutdownAll { rid: 1 }).map(|result| result.map(|_| ()))
}

/// Run a single-turn automation on the host.
pub fn run_single_turn_on_host(
    data_dir: &std::path::Path,
    request: crate::host_spi::SingleTurnRequest,
    context: SingleTurnRunContext,
    sink: &dyn crate::host_spi::SingleTurnSink,
) -> Result<crate::host_spi::SingleTurnResult, String> {
    super::automation_remote::run_single_turn(data_dir, request, context, sink)
}
