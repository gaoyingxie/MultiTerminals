//! Synchronous streaming client for host-executed single-turn automations.

use std::io::BufReader;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::host_spi::{SingleTurnRequest, SingleTurnResult, SingleTurnSink};
use crate::agent_host::protocol::{self, ClientRole, HelloRequest, Request, Response, PROTOCOL_VERSION};
use crate::agent_host::runtime;
use super::SingleTurnRunContext;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) fn run_single_turn(
    data_dir: &Path,
    request: SingleTurnRequest,
    context: SingleTurnRunContext,
    sink: &dyn SingleTurnSink,
) -> Result<SingleTurnResult, String> {
    let record = runtime::ensure_host_discovery(data_dir)?;
    let addr: SocketAddr = record
        .addr
        .parse()
        .map_err(|error| format!("invalid agent host address '{}': {error}", record.addr))?;
    let mut stream = TcpStream::connect_timeout(&addr, HANDSHAKE_TIMEOUT)
        .map_err(|error| format!("could not connect to agent host {addr}: {error}"))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT));
    let read_half = stream
        .try_clone()
        .map_err(|error| format!("could not clone agent host socket: {error}"))?;
    let mut reader = BufReader::new(read_half);
    let hello = Request::Hello(HelloRequest {
        protocol: PROTOCOL_VERSION,
        token: record.token,
        client_id: format!("ui-turn-{}", std::process::id()),
        role: ClientRole::Controller,
    });
    protocol::write_json_line(&mut stream, &hello).map_err(|error| format!("agent host hello write {addr}: {error}"))?;
    let ready_line = protocol::read_line_bounded(&mut reader, protocol::MAX_LINE_BYTES)
        .map_err(|error| format!("agent host hello read {addr}: {error}"))?
        .ok_or_else(|| "agent host closed during handshake".to_string())?;
    let ready: Response =
        serde_json::from_str(&ready_line).map_err(|error| error.to_string())?;
    if !matches!(ready, Response::Ready { .. }) {
        return Err("agent host did not answer hello with ready".into());
    }
    let run_id = request.run_id.clone();
    let frame = Request::RunSingleTurn {
        rid: 1,
        request: Box::new(request),
        context,
    };
    protocol::write_json_line(&mut stream, &frame).map_err(|error| format!("agent host turn request write {addr}: {error}"))?;
    let _ = (stream.set_read_timeout(None), reader.get_ref().set_read_timeout(None));
    loop {
        let line = protocol::read_line_bounded(&mut reader, protocol::MAX_LINE_BYTES)
            .map_err(|error| format!("agent host turn stream read {addr}: {error}"))?
            .ok_or_else(|| "agent host closed the single-turn connection".to_string())?;
        let Ok(response) = serde_json::from_str::<Response>(&line) else {
            continue;
        };
        match response {
            Response::TurnEvent { run_id: id, event } if id == run_id => sink.on_event(event),
            Response::Reply { rid: 1, ok: true, result, .. } => {
                let value: Value = result.unwrap_or(Value::Null);
                return serde_json::from_value(value)
                    .map_err(|error| format!("invalid single-turn reply: {error}"));
            }
            Response::Reply { rid: 1, ok: false, error, .. } => {
                return Err(format!("agent host turn failed ({addr}): {}", error.unwrap_or_else(|| "single-turn run failed".into())));
            }
            _ => {}
        }
    }
}
