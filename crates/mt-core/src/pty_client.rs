//! The app's side of the terminal daemon — ported from the Electron main process at
//! the Tauri cutover.
//!
//! The pty processes do NOT live here (see `daemon/`). That is the whole
//! point of the daemon: closing the window must mean "detach", not "kill", so a
//! `claude` in the middle of a task survives the app being closed and is picked up
//! again by the next launch.
//!
//! # What is not a translation
//!
//! **One event loop becomes threads.** The TypeScript client is a single object with
//! promises; here a connection owns a reader thread, and every request is answered by
//! that thread through a channel. The two invariants that replaces:
//!
//!   - `conn` is the connection's identity, not just a handle. The reader thread hands
//!     its own `Arc<Conn>` back to `handle_close`, and a close that is not the current
//!     connection (a dying socket from a reconnect that already succeeded) is ignored.
//!     In TypeScript that was `if (this.sock !== sock) return`.
//!   - every lock is taken for one read or one write and never held across a call that
//!     can block. `received` is always cloned out of, never nested.
//!
//! **Timeouts are the caller's.** TypeScript armed a `setTimeout` per pending request;
//! here the caller waits on its own channel with `recv_timeout`, which means a timeout
//! cannot leave a timer behind and cannot resolve a request twice.
//!
//! Everything else — the discovery file, the version gate, `since` bookkeeping,
//! re-attach after a reconnect, the four recovery attempts — is the same logic in the
//! same order, because it is the part that is already known to be correct.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde_json::Value;

use multiterminals_protocol as proto;
use proto::{AttachResult, DaemonMessage, DaemonRecord, Request, SessionInfo, SessionTitle};

use crate::lock::LockOrRecover;
use crate::log;
use crate::pipe_client::{self, Pipe};
use crate::runtime::{self, DaemonRuntime};
use crate::types::{PtyDataEvent, PtyExitEvent};

/// How long a request may take before the client gives up on the daemon.
const REQUEST_TIMEOUT_MS: u64 = 15_000;
/// Connect + handshake budget for one attempt at an existing pipe.
const CONNECT_TIMEOUT_MS: u64 = 2_000;
/// How long a freshly spawned daemon gets to come up and answer.
const SPAWN_WAIT_MS: u64 = 15_000;
/// How often the spawn path looks for the daemon's discovery file.
const SPAWN_POLL_MS: u64 = 150;
/// Reconnect attempts before the terminals are declared lost.
const RECOVER_ATTEMPTS: u32 = 4;
/// Gap between those attempts.
const RECOVER_DELAY_MS: u64 = 400;
/// How long a reader's read may sit before it looks at its own exit flag again.
const READ_POLL_MS: u64 = 500;

/// Where the client hands terminal traffic to the app.
///
/// A callback rather than a reference to `state::App`: this module is the protocol
/// client and knows nothing about windows, channels or the renderer's shape. The
/// event types are the seam's (`types.rs`), not this file's invention.
pub enum PtyEvent {
    Data(PtyDataEvent),
    Exit(PtyExitEvent),
}

pub type Sink = Arc<dyn Fn(PtyEvent) + Send + Sync>;

/// One terminal to create — `PtyCreateOptions` in `ptyClient.ts`, minus what main
/// resolves before calling (the shell path, its args, and the validated command).
pub struct PtyCreateOptions {
    pub id: String,
    pub cwd: String,
    pub title: String,
    pub shell: String,
    pub args: Vec<String>,
    pub command: Option<String>,
    pub cols: u16,
    pub rows: u16,
}

/// One live connection: the pipe, plus the lock that makes writes safe.
///
/// The write lock is here rather than in `Pipe` because it is a property of how this
/// client uses the pip: the reader owns reads, and any number of command threads may
/// write. Two writers sharing `write_event` would wait for each other's completions.
struct Conn {
    pipe: Pipe,
    write_lock: Mutex<()>,
    /// Set by `disconnect` before it cancels the reader's read.
    ///
    /// The cancel alone is not enough: `CancelIoEx` aborts what is OUTSTANDING, so a
    /// reader that happened to be between two reads when it ran would issue a fresh
    /// one and park there for the life of the daemon. The flag is what that reader
    /// checks before every read, and the timeout below is what bounds how long it can
    /// stay parked in one.
    closed: AtomicBool,
}

impl Conn {
    fn write_line(&self, line: &str) -> Result<(), String> {
        let _guard = self.write_lock.lock_or_recover();
        self.pipe
            .write_all(line.as_bytes())
            .map_err(|e| e.to_string())
    }
}

/// What the daemon binary is called next to the app binary, and why the daemon does not run
/// from there in an installed build: see `runtime.rs`.
pub struct PtyClient {
    /// The data directory: where `daemon.json` and `daemon.log` live.
    dir: PathBuf,
    /// Which binary to start, and whether this build has one at all.
    runtime: Option<DaemonRuntime>,
    sink: Sink,
    /// The live connection, if any.
    conn: Mutex<Option<Arc<Conn>>>,
    /// Requests waiting for their `reply`, by `rid`.
    pending: Mutex<HashMap<u64, Sender<Result<Value, String>>>>,
    next_rid: AtomicU64,
    /// Sessions this app has asked for, keyed by id so they can be re-attached after
    /// a blip; the value is the characters of that session's output already delivered
    /// to this app — sent back as `since` on attach, so a reconnect replays what was
    /// missed instead of printing the whole screen twice. Counted in UTF-16 units,
    /// like the wire. Membership and count are one table: a session this client owns
    /// is exactly a key here.
    received: Mutex<HashMap<String, usize>>,
    /// Serialises connection attempts, so two commands arriving at once cannot start
    /// two daemons.
    connect_lock: Mutex<()>,
    /// Set while the app is deliberately letting go of the daemon.
    closing: AtomicBool,
    /// Set while a recovery loop is running, so a second close does not start another.
    recovering: AtomicBool,
}

impl PtyClient {
    /// `dir` is the data directory; the daemon binary is resolved between `MT_DAEMON_EXE`,
    /// the development build beside this executable, and the sidecar an install ships —
    /// see `runtime.rs`, which is also where the private copy happens.
    pub fn new(dir: PathBuf, sink: Sink) -> PtyClient {
        let runtime = runtime::resolve(&dir);
        if runtime.is_none() {
            log::log(
                "pty",
                "no daemon binary beside this executable and no MT_DAEMON_EXE set; no terminal can start",
                None,
            );
        }
        PtyClient {
            dir,
            runtime,
            sink,
            conn: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            next_rid: AtomicU64::new(1),
            received: Mutex::new(HashMap::new()),
            connect_lock: Mutex::new(()),
            closing: AtomicBool::new(false),
            recovering: AtomicBool::new(false),
        }
    }

    // -------------------------------------------------------------------------
    // The seam
    // -------------------------------------------------------------------------

    /// Ensure a terminal exists and start receiving it.
    ///
    /// The daemon reuses a live session under the same id, so this is also how the app
    /// reattaches to a `claude` that has been running since before it was last closed
    /// — the replay comes back as `data` events.
    pub fn create(self: &Arc<Self>, o: &PtyCreateOptions) -> Result<i64, String> {
        self.ensure_connected()?;

        let created: Value = self.request(Request::Create {
            id: o.id.clone(),
            cwd: o.cwd.clone(),
            title: o.title.clone(),
            shell: o.shell.clone(),
            args: o.args.clone(),
            command: o.command.clone(),
            cols: f64::from(o.cols),
            rows: f64::from(o.rows),
        })?;

        // entry().or_insert(0), not insert: a renderer reload calls create again for
        // a live session, and resetting its count would make a later reconnect skip
        // output it already holds.
        self.received
            .lock_or_recover()
            .entry(o.id.clone())
            .or_insert(0);

        // Attach right away: for a session the daemon already had, this is the replay
        // that makes a restored tab show the terminal it left behind.
        let attached: AttachResult = self.request(Request::Attach {
            id: o.id.clone(),
            since: Some(0.0),
        })?;
        // max(), not assignment: live output can arrive between the replay and this
        // reply, and counting it twice would make a later reconnect skip output.
        self.bump_received(&o.id, attached.total);

        Ok(i64::from(
            created.get("pid").and_then(Value::as_i64).unwrap_or(-1) as i32,
        ))
    }

    pub fn write(&self, id: &str, data: &str) {
        // Dropped while disconnected on purpose: the only reason to be disconnected
        // mid-session is that the daemon died, which means this terminal is gone and
        // its input has nowhere correct to go.
        self.send(Request::Write {
            id: id.to_string(),
            data: data.to_string(),
        });
    }

    /// True while a live, non-closed daemon pipe connection exists.
    pub fn is_connected(&self) -> bool {
        self.conn
            .lock_or_recover()
            .as_ref()
            .is_some_and(|conn| !conn.closed.load(Ordering::SeqCst))
    }

    /// Like [`Self::write`], but returns an error when the daemon is not
    /// connected or writing to the pipe fails, so callers such as review
    /// delivery can surface the error and keep items pending.
    pub fn try_write(&self, id: &str, data: &str) -> Result<(), String> {
        if id.trim().is_empty() {
            return Err("missing terminal id".to_string());
        }
        let conn = self
            .conn
            .lock_or_recover()
            .clone()
            .ok_or_else(|| "not connected to the terminal daemon".to_string())?;
        if conn.closed.load(Ordering::SeqCst) {
            return Err("terminal daemon connection is closed".to_string());
        }
        let req = Request::Write {
            id: id.to_string(),
            data: data.to_string(),
        };
        conn.write_line(&proto::encode(&proto::request(None, &req)))
    }

    pub fn resize(&self, id: &str, cols: u16, rows: u16) {
        self.send(Request::Resize {
            id: id.to_string(),
            cols: f64::from(cols),
            rows: f64::from(rows),
        });
    }

    pub fn ack(&self, id: &str, chars: u32) {
        self.send(Request::Ack {
            id: id.to_string(),
            chars: f64::from(chars),
        });
    }

    /// Ask the daemon to end a terminal without touching the session maps.
    ///
    /// Used by the chat handoff: the reader thread may still be draining output,
    /// and a map lock here would wait on work that only finishes after this
    /// request. The exit event cleans up the maps as usual.
    pub fn terminate(&self, id: &str) {
        if self.conn.lock_or_recover().is_none() {
            return;
        }
        let _ = self.request::<Value>(Request::Kill { id: id.to_string() });
    }

    /// What every live session would be labelled with, WITHOUT attaching to any of
    /// them — see `m: 'titles'` in the protocol.
    ///
    /// For the tabs a restore does not open. Attaching them instead is not the same
    /// thing at all: `create` respawns a session the daemon no longer has, and an
    /// attach pulls a scrollback replay for a terminal nobody is looking at.
    ///
    /// No `ensure_connected()` on purpose: the boot path has already opened the
    /// terminals that are on screen, so a connection that exists here has already
    /// answered. No connection means the daemon died with every pty it held, and those
    /// tabs have no title to restore.
    pub fn titles(&self) -> Vec<SessionTitle> {
        if self.conn.lock_or_recover().is_none() {
            return Vec::new();
        }
        self.request::<Vec<SessionTitle>>(Request::Titles)
            .unwrap_or_default()
    }

    /// Every live session and what the daemon knows about it.
    ///
    /// The one caller is `find_transcript`, which needs the tab's PID: the agent is a
    /// descendant of it and nothing else ties a tab to a process. Empty when the daemon is
    /// not there or does not answer — the caller reads that as "no transcript", which only
    /// greys one row of a dialog.
    pub fn list(&self) -> Vec<SessionInfo> {
        if self.conn.lock_or_recover().is_none() {
            return Vec::new();
        }
        self.request::<Vec<SessionInfo>>(Request::List)
            .unwrap_or_default()
    }

    /// Let go of the daemon WITHOUT touching its terminals.
    ///
    /// Called on app exit: the app going away is a detach, and the whole feature
    /// depends on this not being a kill.
    pub fn disconnect(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.fail_pending("client is shutting down");
        let conn = self.conn.lock_or_recover().take();
        if let Some(conn) = conn {
            // The reader thread is parked in `read`; flags first, then the cancel that
            // wakes it. It drops the last reference on its way out and the handle
            // closes with it.
            conn.closed.store(true, Ordering::SeqCst);
            conn.pipe.cancel();
        }
    }

    /// Kill every session and stop the daemon — the close prompt's other answer.
    ///
    /// The daemon replies to `shutdown` *before* it exits, so when this returns the
    /// shells are already going rather than merely asked to. Not connected is not
    /// an error: a daemon that is gone has no terminals left to end, which is the
    /// state this call is trying to reach.
    pub fn shutdown(&self) {
        if self.conn.lock_or_recover().is_none() {
            return;
        }
        let _ = self.request::<Value>(Request::Shutdown);
    }

    fn bump_received(&self, id: &str, total: usize) {
        let mut map = self.received.lock_or_recover();
        let current = map.get(id).copied().unwrap_or(0);
        map.insert(id.to_string(), current.max(total));
    }

    // -------------------------------------------------------------------------
    // Connection
    // -------------------------------------------------------------------------

    fn ensure_connected(self: &Arc<Self>) -> Result<(), String> {
        if self.conn.lock_or_recover().is_some() {
            return Ok(());
        }
        // One attempt at a time: the lock is held across the connect (and the spawn,
        // which can take seconds), and the double check means the losers of the race
        // return into a connection that now exists instead of starting a second
        // daemon.
        let _guard = self.connect_lock.lock_or_recover();
        if self.conn.lock_or_recover().is_some() {
            return Ok(());
        }
        self.closing.store(false, Ordering::SeqCst);
        self.connect_new()
    }

    fn connect_new(self: &Arc<Self>) -> Result<(), String> {
        if let Some(record) = self.read_record() {
            if record.protocol == proto::PROTOCOL_VERSION {
                if self.try_connect(&record.pipe, &record.token).is_ok() {
                    // Re-attach on this path too, not just after spawning a daemon: the
                    // connection can drop while the daemon is perfectly healthy (and then
                    // this is the branch that runs), and without it every existing
                    // terminal would go silent with no way to notice.
                    self.reattach_all();
                    return Ok(());
                }
                // Stale discovery file (daemon killed, machine rebooted, data directory
                // copied) — or a live daemon that refused us. Fall through and start a
                // fresh one; the daemon overwrites the file when it binds.
            } else {
                // The version gate (see the protocol header). The daemon behind the
                // record is very likely still running: it keeps its terminals until they
                // exit, but this app no longer owns them, and its sessions come back as
                // fresh terminals. From the window that reads as lost sessions, so it
                // goes to the app's log — the one place a packaged build leaves a trace.
                log::log(
                    "pty",
                    &format!(
                        "refusing the daemon on record (pid {} speaks protocol {}, this build speaks {}); starting a new one — the old daemon keeps its terminals but they are no longer owned",
                        record.pid,
                        record.protocol,
                        proto::PROTOCOL_VERSION
                    ),
                    None,
                );
            }
        }

        self.spawn_daemon()?;
        self.reattach_all();
        Ok(())
    }

    fn spawn_daemon(self: &Arc<Self>) -> Result<(), String> {
        let runtime = self.runtime.as_ref().ok_or_else(|| {
            "no terminal daemon to start: no daemon binary beside the app and no MT_DAEMON_EXE set".to_string()
        })?;
        let exe = runtime.exe.clone();

        let name = format!("mt-pty-{}", mt_host::crypto_rand::random_hex(8));
        let token = mt_host::crypto_rand::random_hex(24);

        let mut cmd = Command::new(&exe);
        cmd.args([
            "--dir",
            &self.dir.to_string_lossy(),
            "--pipe",
            &name,
            "--token",
            &token,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        detach(&mut cmd);

        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "could not start the terminal daemon at {}: {e}",
                exe.display()
            )
        })?;

        let deadline = Instant::now() + Duration::from_millis(SPAWN_WAIT_MS);
        while Instant::now() < deadline {
            // The daemon writes the discovery file only after it is listening, and only it
            // knows the resolved pipe path. Matching on pid is what keeps a stale file from
            // a previous daemon from being mistaken for this one.
            if let Some(record) = self.read_record() {
                if record.pid == child.id() {
                    // Which copy this daemon is running from, recorded before anything else
                    // can be started from it: the sweep in `runtime.rs` deletes directories,
                    // and this is what keeps it off a directory a live daemon is using.
                    runtime.mark_in_use(child.id());
                    return self.try_connect(&record.pipe, &record.token);
                }
            }
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!(
                    "terminal daemon exited during startup (code {:?}){}",
                    status.code(),
                    self.log_tail()
                ));
            }
            std::thread::sleep(Duration::from_millis(SPAWN_POLL_MS));
        }

        let _ = child.kill();
        Err(format!(
            "terminal daemon did not start within {SPAWN_WAIT_MS}ms{}",
            self.log_tail()
        ))
    }

    /// Connect, authenticate, and wait for the daemon's `ready`.
    ///
    /// Returns with the reader thread running and the connection installed, so a
    /// caller that gets `Ok` can send requests.
    fn try_connect(self: &Arc<Self>, pipe_path: &str, token: &str) -> Result<(), String> {
        let pipe = pipe_client::open(pipe_path)
            .map_err(|e| format!("could not open the daemon's pipe {pipe_path}: {e}"))?;
        let conn = Arc::new(Conn {
            pipe,
            write_lock: Mutex::new(()),
            closed: AtomicBool::new(false),
        });

        conn.write_line(&proto::encode(&proto::hello(
            token,
            proto::PROTOCOL_VERSION,
            &format!("app {}", std::process::id()),
        )))?;

        // Carries a half-received character and a half-received line across reads —
        // see `LineDecoder` for what decoding per chunk cost. Built here and MOVED to
        // the reader thread once the handshake is done, because it is stateful and a
        // second one would start as if nothing had been read.
        let mut decoder: proto::LineDecoder<DaemonMessage> = proto::LineDecoder::new();
        let deadline = Instant::now() + Duration::from_millis(CONNECT_TIMEOUT_MS);
        // Anything the daemon sends before `ready` (it does not, in practice) still has
        // to be routed after the connection is installed, or a reply could be lost.
        let mut early: Vec<DaemonMessage> = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];

        loop {
            let budget = deadline.saturating_duration_since(Instant::now());
            if budget.is_zero() {
                return Err("daemon handshake timed out".to_string());
            }
            match conn.pipe.read_timeout(&mut buf, budget) {
                Ok(Some(0)) => {
                    return Err("daemon closed the connection during the handshake".to_string())
                }
                Ok(Some(n)) => {
                    for msg in decoder.push(&buf[..n]) {
                        match &msg {
                            DaemonMessage::Ready { .. } => {
                                *self.conn.lock_or_recover() = Some(Arc::clone(&conn));
                                self.spawn_reader(Arc::clone(&conn), decoder);
                                for msg in early {
                                    self.route(msg);
                                }
                                return Ok(());
                            }
                            DaemonMessage::Denied { reason } => return Err(reason.clone()),
                            _ => early.push(msg),
                        }
                    }
                }
                Ok(None) => return Err("daemon handshake timed out".to_string()),
                Err(e) => return Err(e.to_string()),
            }
        }
    }

    /// The connection's reader: one thread, for the life of the connection.
    fn spawn_reader(
        self: &Arc<Self>,
        conn: Arc<Conn>,
        mut decoder: proto::LineDecoder<DaemonMessage>,
    ) {
        let client = Arc::clone(self);
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                if conn.closed.load(Ordering::SeqCst) {
                    break;
                }
                // A bounded read rather than an open-ended one, because a thread
                // parked in `read` can only be woken by data, a close, or a cancel —
                // and a cancel that lands between two reads wakes nothing. This is
                // the loop's own escape hatch; the deadline is invisible in normal
                // operation, where output keeps it cycling.
                match conn
                    .pipe
                    .read_timeout(&mut buf, Duration::from_millis(READ_POLL_MS))
                {
                    // The daemon closed its end.
                    Ok(Some(0)) => break,
                    Ok(Some(n)) => {
                        for msg in decoder.push(&buf[..n]) {
                            client.route(msg);
                        }
                    }
                    Ok(None) => continue,
                    // A read error and a closed pipe are the same thing here: the
                    // connection is over, and `handle_close` is the one place that
                    // decides what that means.
                    Err(_) => break,
                }
            }
            client.handle_close(&conn);
        });
    }

    /// The daemon went away. Its terminals went with it, most likely.
    fn handle_close(self: &Arc<Self>, conn: &Arc<Conn>) {
        {
            let mut guard = self.conn.lock_or_recover();
            match guard.as_ref() {
                // A connection that is not the current one is a reconnect's leftover
                // dying on its way out. Ignore it.
                Some(current) if Arc::ptr_eq(current, conn) => *guard = None,
                _ => return,
            }
        }

        self.fail_pending("terminal daemon disconnected");
        if self.closing.load(Ordering::SeqCst) {
            return;
        }

        log::log(
            "pty",
            "terminal daemon disconnected, terminals are gone",
            None,
        );
        if self.received.lock_or_recover().is_empty() || self.recovering.load(Ordering::SeqCst) {
            return;
        }
        self.recover();
    }

    fn recover(self: &Arc<Self>) {
        self.recovering.store(true, Ordering::SeqCst);
        let client = Arc::clone(self);
        std::thread::spawn(move || {
            for _ in 0..RECOVER_ATTEMPTS {
                if client.ensure_connected().is_ok() {
                    client.recovering.store(false, Ordering::SeqCst);
                    return;
                }
                std::thread::sleep(Duration::from_millis(RECOVER_DELAY_MS));
            }
            // No daemon came back, so these terminals are genuinely gone. Say so: a tab
            // that silently never prints again is worse than a dead one.
            let ids: Vec<String> = client
                .received
                .lock_or_recover()
                .drain()
                .map(|(id, _)| id)
                .collect();
            for id in ids {
                client.emit(PtyEvent::Exit(PtyExitEvent { id, exit_code: -1 }));
            }
            client.recovering.store(false, Ordering::SeqCst);
        });
    }

    /// Re-subscribe to every known session after a reconnect.
    fn reattach_all(self: &Arc<Self>) {
        let ids: Vec<String> = self.received.lock_or_recover().keys().cloned().collect();

        for id in ids {
            let since = self.received.lock_or_recover().get(&id).copied();
            match self.request::<AttachResult>(Request::Attach {
                id: id.clone(),
                since: Some(since.unwrap_or(0) as f64),
            }) {
                Ok(r) => self.bump_received(&id, r.total),
                Err(_) => {
                    self.received.lock_or_recover().remove(&id);
                    self.emit(PtyEvent::Exit(PtyExitEvent { id, exit_code: -1 }));
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Plumbing
    // -------------------------------------------------------------------------

    /// A request with no `rid`: nothing waits for it, and the daemon answers nothing.
    fn send(&self, req: Request) {
        let conn = self.conn.lock_or_recover().clone();
        let Some(conn) = conn else { return };
        // A write that fails mid-connection is the reader thread's problem, not this
        // caller's: it is about to see the close and take it from there.
        let _ = conn.write_line(&proto::encode(&proto::request(None, &req)));
    }

    fn request<T: DeserializeOwned>(&self, req: Request) -> Result<T, String> {
        let conn = self
            .conn
            .lock_or_recover()
            .clone()
            .ok_or_else(|| "not connected to the terminal daemon".to_string())?;

        let rid = self.next_rid.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        self.pending.lock_or_recover().insert(rid, tx);

        if let Err(e) = conn.write_line(&proto::encode(&proto::request(Some(rid), &req))) {
            self.pending.lock_or_recover().remove(&rid);
            return Err(e);
        }

        match rx.recv_timeout(Duration::from_millis(REQUEST_TIMEOUT_MS)) {
            Ok(Ok(value)) => serde_json::from_value(value).map_err(|e| e.to_string()),
            Ok(Err(e)) => Err(e),
            Err(_) => {
                self.pending.lock_or_recover().remove(&rid);
                Err(format!("daemon request '{}' timed out", kind(&req)))
            }
        }
    }

    fn route(&self, msg: DaemonMessage) {
        match msg {
            DaemonMessage::Reply {
                rid,
                ok,
                result,
                error,
            } => {
                let entry = self.pending.lock_or_recover().remove(&rid);
                if let Some(tx) = entry {
                    let _ = tx.send(if ok { Ok(result.unwrap_or_default()) } else { Err(error.unwrap_or_default()) });
                }
            }
            DaemonMessage::Replay {
                id,
                data,
                total,
                last_title,
                last_status,
                alt_screen,
            } => {
                // The snapshot is authoritative: `total` is how much this session had
                // produced when it was taken, which is exactly what we now hold.
                self.bump_received(&id, total);
                // Emitted even for an empty replay: `lastTitle` is the other half of the
                // snapshot, and a client that has all the bytes still needs it. Marked
                // `replay` so the renderer can tell history from output that just
                // arrived — see `onPtyData`.
                self.emit(PtyEvent::Data(PtyDataEvent {
                    id,
                    data,
                    last_title,
                    status: last_status,
                    alt_screen,
                    replay: Some(true),
                }));
            }
            DaemonMessage::Data {
                id,
                data,
                status,
                alt_screen,
            } => {
                let chars = proto::utf16_len(&data);
                {
                    let mut map = self.received.lock_or_recover();
                    *map.entry(id.clone()).or_insert(0) += chars;
                }
                self.emit(PtyEvent::Data(PtyDataEvent {
                    id,
                    data,
                    last_title: None,
                    status,
                    alt_screen,
                    replay: None,
                }));
            }
            DaemonMessage::Exit { id, exit_code } => {
                self.received.lock_or_recover().remove(&id);
                self.emit(PtyEvent::Exit(PtyExitEvent { id, exit_code }));
            }
            // 'ready'/'denied' are handshake traffic the connect path consumes, and
            // `Unknown` is a message from a newer daemon than this client. Neither is
            // this path's to act on.
            DaemonMessage::Ready { .. } | DaemonMessage::Denied { .. } | DaemonMessage::Unknown => {
            }
        }
    }

    fn fail_pending(&self, reason: &str) {
        let entries: Vec<_> = self
            .pending
            .lock_or_recover()
            .drain()
            .map(|(_, tx)| tx)
            .collect();
        for tx in entries {
            let _ = tx.send(Err(reason.to_string()));
        }
    }

    fn emit(&self, event: PtyEvent) {
        (self.sink)(event);
    }

    fn read_record(&self) -> Option<DaemonRecord> {
        let raw = std::fs::read_to_string(self.dir.join(proto::DAEMON_FILE)).ok()?;
        let record: DaemonRecord = serde_json::from_str(&raw).ok()?;
        Some(record)
    }

    /// The tail of the daemon log, for when startup fails and stderr went nowhere.
    fn log_tail(&self) -> String {
        let Ok(text) = std::fs::read_to_string(self.dir.join(proto::DAEMON_LOG)) else {
            return String::new();
        };
        let lines: Vec<&str> = text.trim_end().lines().collect();
        if lines.is_empty() {
            return String::new();
        }
        format!("\n{}", lines[lines.len().saturating_sub(4)..].join("\n"))
    }
}

/// Start the daemon so it outlives this process.
///
/// `DETACHED_PROCESS` is the load-bearing flag: this app is built as a Windows
/// subsystem binary, and without it a console-subsystem child gets a console of its
/// own — a black window on the user's desktop at every launch. It also detaches the
/// child from this process's console, which is what keeps a Ctrl+C aimed at the app
/// from reaching the daemon and taking every terminal with it.
#[cfg(windows)]
fn detach(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
}

#[cfg(not(windows))]
fn detach(_cmd: &mut Command) {}


/// The request's name, for error messages only.
fn kind(req: &Request) -> &'static str {
    match req {
        Request::Create { .. } => "create",
        Request::Write { .. } => "write",
        Request::Resize { .. } => "resize",
        Request::Ack { .. } => "ack",
        Request::Kill { .. } => "kill",
        Request::Attach { .. } => "attach",
        Request::List => "list",
        Request::Titles => "titles",
        Request::Shutdown => "shutdown",
        Request::Unknown => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn try_write_fails_cleanly_when_disconnected_or_id_empty() {
        let client = PtyClient::new(PathBuf::from("."), Arc::new(|_| {}));
        assert!(!client.is_connected());
        let empty = client.try_write("   ", "hello");
        assert!(empty.is_err());
        let disconnected = client.try_write("t1", "hello");
        assert!(disconnected
            .err()
            .is_some_and(|e| e.contains("not connected")));
    }
}
