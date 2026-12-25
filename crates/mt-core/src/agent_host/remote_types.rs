//! Shared client state types for `RemoteChatBackend`.

use std::collections::HashMap;
use std::io::Write;
use std::net::{Shutdown, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, Weak};
use std::time::Duration;

use serde_json::Value;

use crate::chat_process::ChatEventSink;
use crate::lock::LockOrRecover;

use super::protocol::{encode_line, Request};

#[derive(Debug)]
pub(super) enum CallFailure {
    Transport(String),
    Server(String),
    /// Local serialization / size-limit failure: nothing was written to the socket.
    Local(String),
    /// Request was written but no reply arrived in time: the host may still run it.
    Timeout(String),
}

pub(super) struct Conn {
    pub(super) gen: u64,
    pub(super) writer: Mutex<TcpStream>,
    pub(super) pending: Mutex<HashMap<u64, mpsc::Sender<Result<Value, CallFailure>>>>,
    pub(super) alive: AtomicBool,
}

impl Conn {
    pub(super) fn kill(&self) {
        if !self.alive.swap(false, Ordering::SeqCst) {
            return;
        }
        if let Ok(stream) = self.writer.lock_or_recover().try_clone() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub(super) fn request(&self, request: Request, timeout: Duration) -> Result<Value, CallFailure> {
        let rid = request
            .rid()
            .ok_or_else(|| CallFailure::Local("hello is not a request".into()))?;
        // Encode before registering or writing so an oversized frame never touches
        // the shared socket and never surfaces as a transport failure.
        let line = encode_line(&request).map_err(CallFailure::Local)?;
        let (tx, rx) = mpsc::channel();
        self.pending.lock_or_recover().insert(rid, tx);
        let write = {
            let mut writer = self.writer.lock_or_recover();
            writer
                .write_all(line.as_bytes())
                .and_then(|()| writer.flush())
                .map_err(|e| e.to_string())
        };
        if let Err(error) = write {
            self.pending.lock_or_recover().remove(&rid);
            return Err(CallFailure::Transport(error));
        }
        match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.pending.lock_or_recover().remove(&rid);
                Err(CallFailure::Timeout("agent host request timed out".into()))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.pending.lock_or_recover().remove(&rid);
                Err(CallFailure::Transport("agent host connection closed".into()))
            }
        }
    }
}

pub(super) struct SessionSub {
    pub(super) sink: ChatEventSink,
    pub(super) last_seq: u64,
    pub(super) instance_id: Option<String>,
    pub(super) running: bool,
    pub(super) pid: u32,
    pub(super) code: Option<i32>,
    pub(super) stderr: Vec<String>,
    pub(super) model: Option<String>,
    pub(super) permission: Option<String>,
}

pub(super) struct ClientState {
    pub(super) conn: Option<Arc<Conn>>,
    pub(super) sessions: HashMap<String, SessionSub>,
    pub(super) reconnecting: bool,
}

pub(super) struct RemoteShared {
    pub(super) data_dir: PathBuf,
    pub(super) client_id: String,
    pub(super) state: Mutex<ClientState>,
    pub(super) connect_lock: Mutex<()>,
    pub(super) next_rid: AtomicU64,
    pub(super) next_op: AtomicU64,
    pub(super) next_gen: AtomicU64,
    pub(super) shutdown: AtomicBool,
    pub(super) host_epoch: AtomicU64,
    pub(super) self_weak: Mutex<Weak<RemoteShared>>,
}

impl RemoteShared {
    pub(super) fn new(data_dir: PathBuf, client_id: String) -> Arc<Self> {
        let shared = Arc::new(Self {
            data_dir,
            client_id,
            state: Mutex::new(ClientState {
                conn: None,
                sessions: HashMap::new(),
                reconnecting: false,
            }),
            connect_lock: Mutex::new(()),
            next_rid: AtomicU64::new(1),
            next_op: AtomicU64::new(1),
            next_gen: AtomicU64::new(1),
            shutdown: AtomicBool::new(false),
            host_epoch: AtomicU64::new(0),
            self_weak: Mutex::new(Weak::new()),
        });
        *shared.self_weak.lock_or_recover() = Arc::downgrade(&shared);
        shared
    }
}
