//! Per-connection socket plumbing: bounded outbound queue, writer thread, framed
//! reads with polls, and slow-client disconnect.

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;


use super::protocol::{self, HelloRequest, Request, Response, PROTOCOL_VERSION};
use super::server::{is_http_method_line, HostShared};
use super::server_ops;

const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);
const WRITER_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const FLUSH_ACK_TIMEOUT: Duration = Duration::from_secs(15);
const SESSION_READ_POLL: Duration = Duration::from_millis(200);
const CLIENT_QUEUE: usize = 512;

pub(super) struct OutFrame {
    line: String,
    ack: Option<mpsc::Sender<()>>,
}

pub(super) struct ConnHandle {
    id: u64,
    out_tx: SyncSender<OutFrame>,
    stream: TcpStream,
    closed: Arc<AtomicBool>,
}

impl ConnHandle {
    pub(super) fn id(&self) -> u64 {
        self.id
    }

    pub(super) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub(super) fn try_send_line(&self, line: &str) -> bool {
        if self.is_closed() {
            return false;
        }
        let frame = OutFrame {
            line: line.to_string(),
            ack: None,
        };
        match self.out_tx.try_send(frame) {
            Ok(()) => true,
            Err(_) => {
                self.kick();
                false
            }
        }
    }

    pub(super) fn send_line(&self, line: &str) -> Result<(), String> {
        if self.is_closed() {
            return Err("connection closed".into());
        }
        self.out_tx
            .send(OutFrame {
                line: line.to_string(),
                ack: None,
            })
            .map_err(|_| "connection writer stopped".to_string())
    }

    pub(super) fn send_wait(&self, line: &str) -> Result<(), String> {
        if self.is_closed() {
            return Err("connection closed".into());
        }
        let (ack_tx, ack_rx) = mpsc::channel();
        if self
            .out_tx
            .send(OutFrame {
                line: line.to_string(),
                ack: Some(ack_tx),
            })
            .is_err()
        {
            // The writer thread is gone: the socket is already unusable.
            self.kick();
            return Err("connection writer stopped".to_string());
        }
        match ack_rx.recv_timeout(FLUSH_ACK_TIMEOUT) {
            Ok(()) => Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // A temporarily starved writer is not a dead connection: keep serving
                // instead of dropping the socket and sending an RST to the client.
                crate::log::log(
                    "agent-host",
                    "reply flush confirmation is delayed; keeping connection open",
                    Some(&format!("connId={}", self.id)),
                );
                Err("connection writer flush confirmation timed out".to_string())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.kick();
                Err("connection writer stopped".to_string())
            }
        }
    }

    pub(super) fn kick(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let _ = self.stream.shutdown(Shutdown::Both);
        }
    }
}

pub(super) struct ClientGuard<'a> {
    clients: &'a AtomicUsize,
}

impl<'a> ClientGuard<'a> {
    fn enter(shared: &'a HostShared) -> Self {
        shared.clients.fetch_add(1, Ordering::SeqCst);
        Self {
            clients: &shared.clients,
        }
    }
}

impl Drop for ClientGuard<'_> {
    fn drop(&mut self) {
        self.clients.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(super) fn send_reply(conn: &ConnHandle, response: Response) -> bool {
    match super::protocol::encode_line(&response) {
        Ok(line) => conn.send_line(&line).is_ok(),
        Err(_) => false,
    }
}

pub(super) fn handle_connection(mut stream: TcpStream, shared: Arc<HostShared>) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(CONNECTION_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CONNECTION_TIMEOUT));
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_half);
    let first = match protocol::read_line_bounded(&mut reader, protocol::MAX_LINE_BYTES) {
        Ok(Some(line)) => line,
        _ => return,
    };
    let trimmed = first.trim();
    if trimmed.is_empty() || is_http_method_line(trimmed) || !trimmed.starts_with('{') {
        return;
    }
    let Ok(Request::Hello(hello)) = serde_json::from_str::<Request>(trimmed) else {
        return;
    };
    if !hello_accepted(&shared, &hello) {
        return;
    }
    let _client = ClientGuard::enter(&shared);
    let ready = Response::ready(
        PROTOCOL_VERSION,
        env!("CARGO_PKG_VERSION"),
        shared.pid,
        shared.host_epoch,
        shared.draining.load(Ordering::SeqCst),
    );
    if protocol::write_json_line(&mut stream, &ready).is_err() {
        return;
    }
    let Ok(write_stream) = stream.try_clone() else {
        return;
    };
    let (out_tx, out_rx) = mpsc::sync_channel::<OutFrame>(CLIENT_QUEUE);
    let conn_id = shared
        .next_conn_id
        .fetch_add(1, Ordering::SeqCst)
        .saturating_add(1);
    let closed = Arc::new(AtomicBool::new(false));
    let Ok(shutdown_stream) = stream.try_clone() else {
        return;
    };
    let conn = Arc::new(ConnHandle {
        id: conn_id,
        out_tx,
        stream: shutdown_stream,
        closed: Arc::clone(&closed),
    });
    let writer_closed = Arc::clone(&closed);
    let writer_shared = Arc::clone(&shared);
    let writer = thread::Builder::new()
        .name("mt-agent-host-writer".into())
        .spawn(move || writer_loop(write_stream, out_rx, writer_closed, writer_shared))
        .ok();
    server_ops::serve_requests(&mut reader, &shared, &conn, hello.role);
    conn.kick();
    shared.detach_connection(conn_id);
    shared.detach_orch_subscriber(conn_id);
    drop(conn);
    let _ = writer;
}

fn writer_loop(
    mut stream: TcpStream,
    out_rx: mpsc::Receiver<OutFrame>,
    closed: Arc<AtomicBool>,
    shared: Arc<HostShared>,
) {
    let _ = stream.set_write_timeout(Some(WRITER_WRITE_TIMEOUT));
    while let Ok(frame) = out_rx.recv() {
        if closed.load(Ordering::SeqCst) {
            break;
        }
        if stream
            .write_all(frame.line.as_bytes())
            .and_then(|()| stream.flush())
            .is_err()
        {
            if !closed.swap(true, Ordering::SeqCst) {
                shared.kicked_clients.fetch_add(1, Ordering::SeqCst);
                let _ = stream.shutdown(Shutdown::Both);
            }
            break;
        }
        if let Some(ack) = frame.ack {
            let _ = ack.send(());
        }
    }
}

fn hello_accepted(shared: &HostShared, hello: &HelloRequest) -> bool {
    hello.protocol == PROTOCOL_VERSION
        && !hello.client_id.trim().is_empty()
        && mt_host::crypto_rand::constant_time_eq(
            shared.token.as_bytes(),
            hello.token.as_bytes(),
        )
}

pub(super) enum FrameRead {
    Line(String),
    Timeout,
}

pub(super) fn read_frame(
    reader: &mut BufReader<TcpStream>,
    buf: &mut Vec<u8>,
    max: usize,
) -> Result<FrameRead, String> {
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Ok(FrameRead::Timeout);
            }
            Err(error) => return Err(error.to_string()),
        };
        if available.is_empty() {
            if buf.is_empty() {
                return Err("connection closed".into());
            }
            break;
        }
        let newline = available.iter().position(|&byte| byte == b'\n');
        let take = newline.map_or(available.len(), |index| index + 1);
        if buf.len().saturating_add(take) > max {
            return Err(format!("frame exceeds {max} bytes"));
        }
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        if newline.is_some() {
            break;
        }
    }
    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    let line = String::from_utf8(std::mem::take(buf))
        .map_err(|error| format!("frame is not UTF-8: {error}"))?;
    Ok(FrameRead::Line(line))
}

pub(super) fn read_poll_line(
    reader: &mut BufReader<TcpStream>,
    partial: &mut Vec<u8>,
    shared: &HostShared,
    conn: &ConnHandle,
) -> Result<String, ()> {
    let _ = reader.get_ref().set_read_timeout(Some(SESSION_READ_POLL));
    loop {
        if shared.shutdown.load(Ordering::SeqCst) || conn.is_closed() {
            return Err(());
        }
        match read_frame(reader, partial, protocol::MAX_LINE_BYTES) {
            Ok(FrameRead::Line(line)) => return Ok(line),
            Ok(FrameRead::Timeout) => continue,
            Err(_) => return Err(()),
        }
    }
}
