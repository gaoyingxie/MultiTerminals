//! Connection establishment, reader loop, reconnect loop and host discovery.

use std::io::BufReader;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::protocol::{
    self, ClientRole, DiscoveryRecord, HelloRequest, Request, Response, PROTOCOL_VERSION,
};
use super::remote_types::{CallFailure, Conn, RemoteShared};
use super::runtime;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const REFRESH_WAIT: Duration = Duration::from_secs(3);
pub(super) const POLL: Duration = Duration::from_millis(25);

impl RemoteShared {
    pub(super) fn connect_host(&self) -> Result<(), String> {
        let _guard = self.connect_lock.lock_or_recover();
        if self.alive_conn().is_some() {
            return Ok(());
        }
        let deadline = Instant::now() + REFRESH_WAIT;
        let _boot = loop {
            match protocol::acquire_boot_mutex(&self.data_dir) {
                Ok(Some(mutex)) => break mutex,
                Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
                Ok(None) => return Err("timed out waiting for the agent host boot lock".into()),
                Err(error) => return Err(error),
            }
        };
        if let Some(record) = protocol::read_discovery(&self.data_dir) {
            if record.protocol == PROTOCOL_VERSION {
                if let Ok(conn) = self.open_conn(&record) {
                    if record.app_version == env!("CARGO_PKG_VERSION") {
                        self.install_conn(conn);
                        return Ok(());
                    }
                    let stats = conn.request(
                        Request::Stats { rid: self.next_rid() },
                        REQUEST_TIMEOUT,
                    );
                    let idle = stats
                        .as_ref()
                        .map(|value| {
                            value["liveSessions"].as_u64().unwrap_or(0) == 0
                                && value["activeTurns"].as_u64().unwrap_or(0) == 0
                        })
                        .unwrap_or(false);
                    if !idle {
                        self.install_conn(conn);
                        return Ok(());
                    }
                    let _ = conn.request(
                        Request::ShutdownIfIdle { rid: self.next_rid() },
                        REQUEST_TIMEOUT,
                    );
                    conn.kill();
                    self.wait_for_discovery_change(&record, deadline);
                } else if !pid_alive(record.pid) {
                    let _ = std::fs::remove_file(protocol::discovery_path(&self.data_dir));
                }
            } else if record.protocol > PROTOCOL_VERSION {
                return Err(format!(
                    "agent host speaks incompatible protocol {}",
                    record.protocol
                ));
            }
        }
        let runtime = runtime::resolve(&self.data_dir)?;
        runtime::spawn_host(&runtime, &self.data_dir)?;
        let spawn_deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(record) = protocol::read_discovery(&self.data_dir) {
                if record.protocol == PROTOCOL_VERSION {
                    if let Ok(conn) = self.open_conn(&record) {
                        self.install_conn(conn);
                        return Ok(());
                    }
                }
            }
            if Instant::now() >= spawn_deadline {
                return Err("agent host did not become ready in time".into());
            }
            thread::sleep(POLL);
        }
    }

    fn wait_for_discovery_change(&self, old: &DiscoveryRecord, deadline: Instant) {
        while Instant::now() < deadline {
            match protocol::read_discovery(&self.data_dir) {
                None => return,
                Some(record) if record.pid != old.pid => return,
                Some(_) => thread::sleep(POLL),
            }
        }
    }

    pub(super) fn open_conn(&self, record: &DiscoveryRecord) -> Result<Arc<Conn>, String> {
        let addr: SocketAddr = record
            .addr
            .parse()
            .map_err(|e| format!("invalid agent host address '{}': {e}", record.addr))?;
        let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
            .map_err(|e| format!("could not connect to agent host {addr}: {e}"))?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(CONNECT_TIMEOUT));
        let _ = stream.set_write_timeout(Some(CONNECT_TIMEOUT));
        let read_half = stream
            .try_clone()
            .map_err(|e| format!("could not clone agent host socket: {e}"))?;
        let mut reader = BufReader::new(read_half);
        let hello = Request::Hello(HelloRequest {
            protocol: PROTOCOL_VERSION,
            token: record.token.clone(),
            client_id: self.client_id.clone(),
            role: ClientRole::Controller,
        });
        protocol::write_json_line(&mut stream, &hello)?;
        let line = protocol::read_line_bounded(&mut reader, protocol::MAX_LINE_BYTES)?
            .ok_or_else(|| "agent host closed the connection during handshake".to_string())?;
        let ready: Response =
            serde_json::from_str(&line).map_err(|e| format!("invalid hello reply: {e}"))?;
        match &ready {
            Response::Ready { protocol: version, host_epoch, .. } if *version == PROTOCOL_VERSION => {
                self.host_epoch.store(*host_epoch, Ordering::SeqCst);
            }
            Response::Ready { protocol: version, .. } => {
                return Err(format!("agent host speaks incompatible protocol {version}"));
            }
            _ => return Err("agent host did not answer the hello with ready".to_string()),
        }
        let _ = stream.set_read_timeout(None);
        let gen = self.next_gen.fetch_add(1, Ordering::SeqCst);
        let conn = Arc::new(Conn {
            gen,
            writer: std::sync::Mutex::new(stream),
            pending: std::sync::Mutex::new(std::collections::HashMap::new()),
            alive: std::sync::atomic::AtomicBool::new(true),
        });
        let Some(shared) = self.arc() else {
            return Err("agent host client is shutting down".into());
        };
        let thread_conn = Arc::clone(&conn);
        thread::Builder::new()
            .name("mt-agent-reader".into())
            .spawn(move || reader_loop(reader, thread_conn, shared))
            .map_err(|e| format!("could not start agent host reader: {e}"))?;
        Ok(conn)
    }
}

fn reader_loop(
    mut reader: BufReader<TcpStream>,
    conn: Arc<Conn>,
    shared: Arc<RemoteShared>,
) {
    loop {
        let line = match protocol::read_line_bounded(&mut reader, protocol::MAX_LINE_BYTES) {
            Ok(Some(line)) => line,
            _ => break,
        };
        let Ok(response) = serde_json::from_str::<Response>(&line) else {
            continue;
        };
        match response {
            Response::Reply { rid, ok, result, error } => {
                let pending = conn.pending.lock_or_recover().remove(&rid);
                if let Some(tx) = pending {
                    let outcome = if ok {
                        Ok(result.unwrap_or(Value::Null))
                    } else {
                        Err(CallFailure::Server(
                            error.unwrap_or_else(|| "agent host request failed".into()),
                        ))
                    };
                    let _ = tx.send(outcome);
                }
            }
            Response::Event { tab_id, instance_id, replay: _, items } => {
                shared.dispatch_event(&tab_id, &instance_id, items);
            }
            Response::Ready { .. }
            | Response::OrchEvent { .. }
            | Response::TurnEvent { .. } => {}
        }
    }
    conn.alive.store(false, Ordering::SeqCst);
    let pending: Vec<_> = conn
        .pending
        .lock_or_recover()
        .drain()
        .map(|(_, tx)| tx)
        .collect();
    for tx in pending {
        let _ = tx.send(Err(CallFailure::Transport(
            "agent host connection closed".into(),
        )));
    }
    shared.handle_disconnect(conn.gen);
}

pub(super) fn reconnect_loop(shared: Arc<RemoteShared>) {
    while !shared.shutdown.load(Ordering::SeqCst) {
        if shared.alive_conn().is_none() && shared.connect_host().is_err() {
            thread::sleep(POLL);
            continue;
        }
        if shared.alive_conn().is_some() {
            shared.reattach_sessions();
            if shared.alive_conn().is_some() {
                break;
            }
        }
        thread::sleep(POLL);
    }
    shared.state.lock_or_recover().reconnecting = false;
}

fn pid_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        crate::agent_process::read_process_table()
            .iter()
            .any(|row| row.pid == pid)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        true
    }
}

use crate::lock::LockOrRecover;
