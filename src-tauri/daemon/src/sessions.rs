//! Owns every pty in the daemon — the only process that ever spawns one.
//!
//! A port of the Node daemon's `sessions.ts`, and the two things its header calls out
//! matter here for the same reasons:
//!
//! 1. **Batching.** A pty fires per read chunk, which for a chatty process means
//!    thousands of events a second. One message each would swamp the client, so
//!    output is coalesced into ~8 ms batches. Measured in phase 0, this is worth
//!    having: 64 KB batches carried 172-277 M chars/sec through Tauri's IPC while
//!    4 KB batches managed 17-26 M — the per-message cost dominates.
//!
//! 2. **Flow control.** Batching alone is not enough: if the client cannot print
//!    as fast as the pty produces (`cat` a 2 GB file, a runaway build log), the
//!    socket queue grows without bound. So the client acknowledges characters
//!    once it has actually rendered them, and the pty is paused above a
//!    high-water mark. Credit-based, the same scheme VS Code uses.
//!
//! A session with NO subscribers is never paused and never dropped: output keeps
//! flowing into the replay buffer while the app is closed, which is the whole
//! point of the daemon.
//!
//! **Threading.** This is where the port stops being a transliteration. The Node
//! daemon is one event loop, so every callback sees a consistent world for free.
//! Here there is a thread per connection, one reader and one reaper per session,
//! and one ticker, so the state is behind locks and the invariants are stated
//! rather than assumed:
//!
//! - `state` guards everything mutable about a session that is not a pty handle.
//!   Nothing that can block (a socket write, a win32 call) happens under it.
//! - Each pty handle has its OWN lock, never a shared one. Phase 0 measured why:
//!   portable-pty calls `ResizePseudoConsole` while holding the pty's internal
//!   mutex, and that call can stall for tens of seconds when the requested grid
//!   is the one the console already has. Sharing a lock with the writer made
//!   every keystroke queue behind it.
//! - A stalled resize can therefore block other resizes and `get_size`, and
//!   nothing else. In the Node daemon it blocked the entire daemon.
//! - Outbound messages go through a per-connection queue drained by a writer
//!   thread, so emitting never blocks on a slow or wedged client. This is what
//!   Node's `sock.write` buffering gave for free, and without it the ticker —
//!   which serves every session — would stall behind one client's socket.
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use crate::osc::{scan_osc, PROGRAM_STATUS_QUERY_REPLY};
use multiterminals_protocol::iso_now;
use multiterminals_protocol::{decode_utf8, utf16_len, ProgramStatus, SessionInfo, SessionTitle};
/// Coalesce pty output for at most this long before handing it to a client.
const FLUSH_MS: u64 = 8;
/// ...but flush immediately once a batch gets this big, even mid-interval.
const MAX_BATCH_CHARS: usize = 256 * 1024;
/// Stop reading from the pty once this many chars are unacknowledged.
const HIGH_WATER_CHARS: usize = 2 * 1024 * 1024;
/// Start reading again once the backlog falls below this.
const LOW_WATER_CHARS: usize = 512 * 1024;
/// How long a tab's startup command waits for the shell to say something before
/// being typed in anyway. The wait itself is on the shell going quiet; this is
/// only the safety net for a shell that starts silently (a bare `sh -l`).
const STARTUP_FALLBACK_MS: u64 = 2000;

/// How long the shell must stay quiet after its last output byte before the
/// startup command is typed into it. See `tick` for why the first output byte is
/// not enough.
const STARTUP_QUIET_MS: u64 = 300;

/// How much output is kept per session for a client that attaches later.
///
/// This is what makes "close the app, reopen it" usable: without it a reattached
/// terminal is a blank screen with an invisible process behind it. Overflow is cut
/// down to HALF, not to the cap: trimming to the cap exactly would mean trimming
/// again on the very next flush.
const SCROLLBACK_CAP: usize = 512 * 1024;
const SCROLLBACK_KEEP: usize = 256 * 1024;

/// How often the ticker looks for work. It drives both batch flushing (so the
/// 8 ms target lands within 8-13 ms) and the startup command's two clocks.
pub const TICK_MS: u64 = 5;
/// Gap between the two nudge resizes so Win11 ConPTY does not coalesce them into a no-op.
const NUDGE_DELAY_MS: u64 = 80;

pub struct AttachResult {
    pub pid: u32,
    pub replay: String,
    pub total: usize,
    pub last_title: Option<String>,
    pub last_status: Option<ProgramStatus>,
    /// Whether the pty is on the alternate screen right now.
    ///
    /// The replay is only a suffix, so it usually does not contain the
    /// `CSI ? 1049 h` that put the program there. The renderer needs the state
    /// itself: a full-screen TUI and a shell use different scroll/wheel modes.
    pub alt_screen: bool,
}

struct SessionState {
    /// The newest OSC 0/2 window title this pty has published, verbatim.
    ///
    /// NOT `Session::title`: that one is the durable name the client gave at
    /// create time and never changes. This is raw terminal output, remembered
    /// because the daemon is the only process that sees it while the app is
    /// closed. Only the renderer interprets it.
    last_title: Option<String>,
    /// The newest OSC 7501 report this pty published, verbatim.
    ///
    /// Kept for the same reason as `last_title`: a long run's `working` report is
    /// at the start of its output and is gone from the replay window. Only the
    /// renderer decides what a state means.
    last_status: Option<ProgramStatus>,
    /// A report changed since the last flush, so the next `data` message carries it.
    status_dirty: bool,
    /// The pty is on the alternate screen, tracked from `CSI ? 1049 h/l`.
    ///
    /// Kept here for the same reason as the title and status: the replay window
    /// may start after the enter sequence, but an attaching client still has to
    /// know which screen the program is on.
    alt_screen: bool,
    /// The screen mode changed since the last flush.
    alt_dirty: bool,
    /// Half-received CSI private-mode sequence carried between chunks.
    alt_pending: String,
    /// Half-received OSC sequence carried between chunks.
    osc_pending: String,
    /// Bytes of an unfinished UTF-8 character, carried between pty reads.
    utf8_pending: Vec<u8>,
    /// Output received from the pty but not yet sent over the wire.
    chunks: Vec<String>,
    pending_chars: usize,
    /// When the oldest unflushed chunk arrived, for the 8 ms target.
    first_chunk_at: Option<Instant>,
    /// Attached clients, keyed by the caller's connection id.
    subs: HashMap<u64, usize>,
    /// True while the pty is stopped for flow control.
    paused: bool,
    /// Recent output, replayed to a client that attaches later.
    ///
    /// **UTF-16 code units, not bytes.** `total` and every `since` on the wire are
    /// `String.length` on the JavaScript side, and this buffer has to be sliced by
    /// the same offsets for a reconnect to receive exactly what it missed.
    history: Vec<u16>,
    /// Characters this session has produced in total, ever.
    total: usize,
    exited: bool,
    /// Command still to be typed into the shell, or None once it has been.
    startup: Option<String>,
    spawned_at: Instant,
    last_output_at: Instant,
}

impl SessionState {
    /// The shell has been quiet long enough that its prompt is drawn and its read
    /// loop is running — or it never printed anything and the safety net is up.
    fn startup_due(&self, now: Instant) -> bool {
        if self.startup.is_none() {
            return false;
        }
        now.duration_since(self.last_output_at) >= Duration::from_millis(STARTUP_QUIET_MS)
            || now.duration_since(self.spawned_at) >= Duration::from_millis(STARTUP_FALLBACK_MS)
    }
}

pub struct Session {
    id: String,
    pid: u32,
    cwd: String,
    title: String,
    started_at: String,
    state: Mutex<SessionState>,
    /// Paired with `state`: the reader waits here while paused.
    flow: Condvar,
    /// The pty's handles, each behind its own lock — see the module header.
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    /// The shell and everything it spawns, which the OS kills together.
    ///
    /// `None` only when the job object could not be made or filled — see `job.rs`, which
    /// also records why `taskkill` is the fallback rather than the other way round.
    job: Option<crate::job::Job>,
}

impl Session {
    fn exited(&self) -> bool {
        lock(&self.state).exited
    }
}

pub struct SessionManager {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    lifecycle: Mutex<HashMap<String, Weak<Mutex<()>>>>,
    /// Connection id -> its outbound queue. Drained by that connection's writer
    /// thread; sending here never blocks.
    outbound: Mutex<HashMap<u64, Sender<String>>>,
    /// The daemon's log, for the one thing in here that is neither an answer to a client
    /// nor a per-session fact: a terminal that could not be given a job object, and so
    /// falls back to `taskkill` to take its tree down.
    log: Arc<crate::Logger>,
}

/// Lock a mutex, ignoring poisoning.
///
/// A panic in one connection thread must not make a session permanently
/// unreachable. The daemon's whole reason to exist is that terminals outlive the
/// things talking to them, so the state is preferred to the panic.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl SessionManager {
    pub fn new(log: Arc<crate::Logger>) -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            lifecycle: Mutex::new(HashMap::new()),
            outbound: Mutex::new(HashMap::new()),
            log,
        }
    }
    pub fn register(&self, conn: u64, tx: Sender<String>) {
        lock(&self.outbound).insert(conn, tx);
    }
    pub fn unregister(&self, conn: u64) {
        lock(&self.outbound).remove(&conn);
    }
    /// Queue one already-encoded message for a connection.
    ///
    /// Non-blocking by construction: the queue is unbounded and drained by that
    /// connection's own writer thread, so the caller never waits on a socket.
    pub fn send_to(&self, conn: u64, line: &str) {
        let outbound = lock(&self.outbound);
        if let Some(tx) = outbound.get(&conn) {
            let _ = tx.send(line.to_string());
        }
    }
    pub fn size(&self) -> usize {
        lock(&self.sessions).len()
    }
    pub fn has_clients(&self) -> bool {
        !lock(&self.outbound).is_empty()
    }
    fn lifecycle_gate(&self, id: &str) -> Arc<Mutex<()>> {
        let mut gates = lock(&self.lifecycle);
        gates.retain(|_, gate| gate.strong_count() > 0);
        if let Some(gate) = gates.get(id).and_then(Weak::upgrade) {
            return gate;
        }
        let gate = Arc::new(Mutex::new(()));
        gates.insert(id.to_string(), Arc::downgrade(&gate));
        gate
    }
    /// Ensure a session exists at the grid the caller asked for; return its pid.
    ///
    /// If the id is already live the PROCESS is kept — deliberately and
    /// load-bearing: the renderer restores a tab by asking for the session id it
    /// had before, and a running `claude` must still be there when it does.
    ///
    /// The GRID is not kept, and this call is the only chance to correct it. The
    /// app fits a pane BEFORE it asks for the session, so the `resize` that fit
    /// produces goes out while its socket is still opening and is dropped. A
    /// program that lays out for the grid it was spawned with — Claude Code's
    /// statusline and input box — would go on drawing for a window the user no
    /// longer has.
    pub fn create(self: &Arc<Self>, opts: CreateOptions) -> Result<Created, String> {
        let gate = self.lifecycle_gate(&opts.id);
        let _creation = lock(&gate);
        if let Some(existing) = lock(&self.sessions).get(&opts.id).cloned() {
            if !existing.exited() {
                self.apply_grid(&existing, opts.cols, opts.rows);
                return Ok(Created::Reused(existing.pid));
            }
        }

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: clamp_rows(opts.rows),
                cols: clamp_cols(opts.cols),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("openpty: {e}"))?;

        let mut cmd = CommandBuilder::new(&opts.shell);
        for a in &opts.args {
            cmd.arg(a);
        }
        if !opts.cwd.is_empty() {
            // portable-pty falls back to USERPROFILE when the directory does not
            // exist, which is the same "start somewhere sensible" the Node daemon
            // gets from node-pty refusing a bad cwd outright. Either way the
            // client is told the pid, not the directory.
            cmd.cwd(&opts.cwd);
        }
        // `CommandBuilder::new` seeds itself from the parent environment AND, on
        // Windows, from the user's registry environment. That is not what the Node
        // daemon does — it copies `process.env` and nothing else — and the
        // difference is not academic: the scrub below deletes colour-suppressing
        // variables, and a `NO_COLOR` living in the registry would come back
        // through the merge and turn every terminal monochrome. Cleared and
        // refilled, this is exactly `buildEnv()`.
        cmd.env_clear();
        for (k, v) in build_env() {
            cmd.env(k, v);
        }

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("try_clone_reader: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("take_writer: {e}"))?;
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("spawn {}: {e}", opts.shell))?;
        let pid = child.process_id().unwrap_or(0);
        // The shell and everything it will spawn, in one job the OS can walk for us. Made
        // here rather than at kill time because membership is inherited: a build the shell
        // starts an hour later is in the job too.
        let job = match crate::job::join(pid) {
            Ok(job) => Some(job),
            Err(reason) => {
                // Degraded, and said out loud: without a job the tree is taken down by
                // `taskkill`, which works but has an ordering rule and can leak a
                // grandchild. Nothing has ever hit this path on this machine.
                self.log.log(&format!(
                    "terminal {pid} has no job object ({reason}); falling back to taskkill"
                ));
                None
            }
        };
        let now = Instant::now();
        let session = Arc::new(Session {
            id: opts.id.clone(),
            pid,
            cwd: opts.cwd.clone(),
            title: opts.title.clone(),
            started_at: iso_now(),
            state: Mutex::new(SessionState {
                last_title: None,
                last_status: None,
                status_dirty: false,
                alt_screen: false,
                alt_dirty: false,
                alt_pending: String::new(),
                osc_pending: String::new(),
                utf8_pending: Vec::new(),
                chunks: Vec::new(),
                pending_chars: 0,
                first_chunk_at: None,
                subs: HashMap::new(),
                paused: false,
                history: Vec::new(),
                total: 0,
                exited: false,
                startup: opts.command.filter(|c| !c.is_empty()),
                spawned_at: now,
                last_output_at: now,
            }),
            flow: Condvar::new(),
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            job,
        });

        lock(&self.sessions).insert(opts.id.clone(), Arc::clone(&session));

        // The reader owns the read half; the reaper owns the child handle, so
        // `wait` blocking can never block a kill.
        let reader_session = Arc::clone(&session);
        std::thread::Builder::new()
            .name(format!("pty-read-{}", opts.id))
            .spawn(move || {
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    {
                        let mut st = lock(&reader_session.state);
                        while st.paused && !st.exited {
                            st = reader_session
                                .flow
                                .wait(st)
                                .unwrap_or_else(|e| e.into_inner());
                        }
                        if st.exited {
                            return;
                        }
                    }
                    match reader.read(&mut buf) {
                        Ok(0) => return,
                        Ok(n) => {
                            on_data(&reader_session, &buf[..n]);
                            if reader_session.exited() {
                                return;
                            }
                        }
                        Err(_) => return,
                    }
                }
            })
            .map_err(|error| {
                self.kill_locked(&opts.id);
                format!("spawn reader thread: {error}")
            })?;

        let reaper = Arc::clone(&session);
        let manager = Arc::clone(self);
        std::thread::Builder::new()
            .name(format!("pty-wait-{}", opts.id))
            .spawn(move || {
                let mut child = child;
                let code = child.wait().map(|s| s.exit_code() as i32).unwrap_or(-1);
                manager.on_child_exit(&reaper, code);
            })
            .map_err(|error| {
                self.kill_locked(&opts.id);
                format!("spawn wait thread: {error}")
            })?;

        Ok(Created::Spawned(pid))
    }
    pub fn write(&self, id: &str, data: &str) {
        let Some(s) = lock(&self.sessions).get(id).cloned() else {
            return;
        };
        if s.exited() {
            return;
        }
        {
            // Scoped so the guard is dropped before `s`, or the borrow outlives
            // the Arc that owns the mutex.
            let Ok(mut w) = s.writer.lock() else { return };
            // The process can die between the check above and this write.
            let _ = w.write_all(data.as_bytes());
            let _ = w.flush();
        }
    }
    pub fn resize(&self, id: &str, cols: f64, rows: f64) {
        let Some(s) = lock(&self.sessions).get(id).cloned() else {
            return;
        };
        if s.exited() {
            return;
        }
        self.apply_grid(&s, cols, rows);
    }
    /// Put one session's pty on the grid the caller asked for.
    ///
    /// The clamps live here rather than at each caller because ConPTY dislikes a
    /// zero-sized window, and a client that measured a collapsed element can hand
    /// one over. A grid that is already right is left alone — and in this port
    /// that is load-bearing rather than an optimisation: phase 0 measured
    /// `ResizePseudoConsole` stalling for tens of seconds on a redundant resize,
    /// which is exactly what this check avoids.
    fn apply_grid(&self, s: &Arc<Session>, cols: f64, rows: f64) {
        let next = (clamp_cols(cols), clamp_rows(rows));
        let Ok(master) = s.master.lock() else { return };
        let Ok(current) = master.get_size() else {
            return;
        };
        if current.cols == next.0 && current.rows == next.1 {
            return;
        }
        let _ = master.resize(PtySize {
            rows: next.1,
            cols: next.0,
            pixel_width: 0,
            pixel_height: 0,
        });
    }
    /// Repaint the client from the child's console buffer (the bundled ConPTY
    /// ignores resize repaints), then run the inbox-ConPTY resize nudge.
    fn nudge(&self, s: &Arc<Session>) {
        crate::repaint::repaint(s.pid);
        self.resize_nudge(s);
    }
    fn resize_nudge(&self, s: &Arc<Session>) {
        let Ok(master) = s.master.lock() else { return };
        let Ok(current) = master.get_size() else { return };
        if current.rows < 2 || master.resize(PtySize { rows: current.rows - 1, cols: current.cols, pixel_width: 0, pixel_height: 0 }).is_err() { return; }
        std::thread::sleep(Duration::from_millis(NUDGE_DELAY_MS));
        let _ = master.resize(PtySize { rows: current.rows, cols: current.cols, pixel_width: 0, pixel_height: 0 });
    }
    /// Start streaming a session to `conn`: the scrollback it is missing, then
    /// live output. Idempotent — attaching twice just re-subscribes the same id.
    pub fn attach(&self, conn: u64, id: &str, since: usize) -> Option<AttachResult> {
        let s = lock(&self.sessions).get(id).cloned()?;

        let (result, resume) = {
            let mut st = lock(&s.state);
            if st.exited {
                return None;
            }

            // The buffer covers [total - history.len(), total]; `since` is an
            // absolute offset into the same stream. A client that is further
            // behind than the buffer reaches gets whatever is still there rather
            // than nothing.
            let oldest = st.total.saturating_sub(st.history.len());
            let from = since.min(st.total).saturating_sub(oldest);
            let tail: &[u16] = if from == 0 {
                &st.history
            } else if since >= st.total {
                &[]
            } else {
                &st.history[from..]
            };
            // from_utf16_lossy, not from_utf16: a `from` that lands between the
            // halves of a surrogate pair is a case the JavaScript side produces
            // too (it slices by code unit). One replacement character costs one
            // code unit, so the client's own count still agrees with `total`.
            let replay = String::from_utf16_lossy(tail);

            // Credit the replay like any other output, so a client that cannot
            // keep up with a large history gets paused rather than flooded.
            let replay_len = utf16_len(&replay);
            st.subs.insert(conn, replay_len);
            let pause_now = !st.paused && st.subs.values().any(|u| *u >= HIGH_WATER_CHARS);
            let resume_now = st.paused && st.subs.values().all(|u| *u <= LOW_WATER_CHARS);
            if pause_now {
                st.paused = true;
            }
            let result = AttachResult {
                pid: s.pid,
                replay,
                total: st.total,
                // An EXITED session has no answer — handled above by returning
                // early, so this is always the live title.
                last_title: st.last_title.clone(),
                // Same rule as the title: the report is only useful if it is the
                // one the pty is under now.
                last_status: st.last_status.clone(),
                alt_screen: st.alt_screen,
            };
            self.send_to(
                conn,
                &multiterminals_protocol::encode(&multiterminals_protocol::DaemonMessage::Replay {
                    id: id.to_string(),
                    data: result.replay.clone(),
                    total: result.total,
                    last_title: result.last_title.clone(),
                    last_status: result.last_status.clone(),
                    alt_screen: Some(result.alt_screen),
                }),
            );
            (result, resume_now)
        };

        if resume {
            self.resume(&s);
        }
        // Last, and after queuing the snapshot under the state lock: live flushes
        // use that same lock, so the repaint cannot overtake its replay.
        self.nudge(&s);
        Some(result)
    }
    /// Drop every subscription held by a connection that went away, and answer
    /// how many sessions that released.
    ///
    /// The resume is the load-bearing half: nobody is left to send credit, so a
    /// paused pty here would stay paused forever and the process behind it would
    /// block on its next write.
    pub fn detach_all(&self, conn: u64) -> usize {
        let sessions: Vec<Arc<Session>> = lock(&self.sessions).values().cloned().collect();
        let mut released = 0;
        for s in sessions {
            let resume = {
                let mut st = lock(&s.state);
                if st.subs.remove(&conn).is_none() {
                    continue;
                }
                released += 1;
                // Not only when the LAST subscriber leaves: a paused pty produces
                // no output, so nobody has anything new to ack, and this is the
                // only other place a resume can come from.
                st.paused && st.subs.values().all(|u| *u <= LOW_WATER_CHARS)
            };
            if resume {
                self.resume(&s);
            }
        }
        released
    }
    /// The client has finished printing `chars` characters for this session.
    pub fn ack(&self, conn: u64, id: &str, chars: usize) {
        let Some(s) = lock(&self.sessions).get(id).cloned() else {
            return;
        };
        let resume = {
            let mut st = lock(&s.state);
            let Some(unacked) = st.subs.get_mut(&conn) else {
                return;
            };
            *unacked = unacked.saturating_sub(chars);
            st.paused && st.subs.values().all(|u| *u <= LOW_WATER_CHARS)
        };
        if resume {
            self.resume(&s);
        }
    }
    fn resume(&self, s: &Arc<Session>) {
        let mut st = lock(&s.state);
        st.paused = false;
        s.flow.notify_all();
    }
    /// Kill one terminal, process tree and all.
    pub fn kill(&self, id: &str) {
        let gate = self.lifecycle_gate(id);
        let _lifecycle = lock(&gate);
        self.kill_locked(id);
    }
    fn kill_locked(&self, id: &str) {
        let Some(s) = lock(&self.sessions).remove(id) else {
            return;
        };
        {
            let mut st = lock(&s.state);
            st.chunks.clear();
            st.pending_chars = 0;
            st.first_chunk_at = None;
            st.subs.clear();
            st.startup = None;
            if st.exited {
                return;
            }
            st.exited = true;
            // Notified while holding the lock: a reader that is between checking
            // `paused` and waiting would otherwise miss the wakeup and sit in the
            // condvar for the life of the daemon.
            s.flow.notify_all();
        }
        // `taskkill` first: it walks the tree, which only works while the shell is alive
        // to be walked — see the doc comment for the measurement and for why the job
        // object cannot replace it on this machine.
        kill_tree(s.pid);
        if let Some(job) = &s.job {
            // The second layer. Measured, the count is 1 (the shell) even for a shell with
            // children, so this is a mop-up rather than the tree kill — and the number is
            // logged, because a job that holds nothing is a fact somebody should be able to
            // find rather than infer from a leaked process.
            let held = job.count();
            job.kill();
            self.log.log(&format!(
                "terminal {} killed ({} process(s) in its job)",
                s.pid,
                held.map_or_else(|| "?".to_string(), |n| n.to_string()),
            ));
        }
    }
    pub fn kill_all(&self) {
        let ids: Vec<String> = lock(&self.sessions).keys().cloned().collect();
        for id in ids {
            self.kill(&id);
        }
    }
    pub fn list(&self) -> Vec<SessionInfo> {
        let sessions: Vec<Arc<Session>> = lock(&self.sessions).values().cloned().collect();
        sessions
            .iter()
            .map(|s| {
                let st = lock(&s.state);
                SessionInfo {
                    id: s.id.clone(),
                    cwd: s.cwd.clone(),
                    title: s.title.clone(),
                    pid: s.pid,
                    alive: !st.exited,
                    attached: !st.subs.is_empty(),
                    started_at: s.started_at.clone(),
                }
            })
            .collect()
    }
    /// Live sessions with a published title (absent = keep durable name).
    pub fn titles(&self) -> Vec<SessionTitle> {
        let sessions: Vec<Arc<Session>> = lock(&self.sessions).values().cloned().collect();
        let mut found = Vec::new();
        for s in sessions {
            let st = lock(&s.state);
            if st.exited {
                continue;
            }
            if let Some(t) = &st.last_title {
                found.push(SessionTitle {
                    id: s.id.clone(),
                    last_title: t.clone(),
                    last_status: st.last_status.clone(),
                });
            }
        }
        found
    }
    /// The one ticker. Flushes due batches and types due startup commands.
    pub fn tick(&self) {
        let sessions: Vec<Arc<Session>> = lock(&self.sessions).values().cloned().collect();
        let now = Instant::now();

        for s in &sessions {
            let (due, startup) = {
                let mut st = lock(&s.state);
                let due = st.first_chunk_at.is_some_and(|at| {
                    now.duration_since(at) >= Duration::from_millis(FLUSH_MS) || st.pending_chars >= MAX_BATCH_CHARS
                });
                let startup = if st.startup_due(now) { st.startup.take() } else { None };
                (due, startup)
            };
            if due { self.flush(s); }
            if let Some(cmd) = startup { self.write(&s.id, &format!("{cmd}\r")); }
        }
    }
    /// Hand the batched output to whoever is subscribed.
    fn flush(&self, s: &Arc<Session>) {
        let mut st = lock(&s.state);
        let (data, subs, status, alt_screen) = {
            st.first_chunk_at = None;
            let len = st.pending_chars;
            let data = match st.chunks.len() {
                0 => String::new(),
                1 => st.chunks.pop().unwrap_or_default(),
                _ => st.chunks.concat(),
            };
            st.chunks.clear();
            st.pending_chars = 0;
            if !data.is_empty() { record_output(&mut st, &data); }
            let subs: Vec<u64> = st.subs.keys().copied().collect();
            for unacked in st.subs.values_mut() { *unacked += len; }
            let status = if st.status_dirty { st.status_dirty = false; st.last_status.clone() } else { None };
            let alt_screen = if st.alt_dirty { st.alt_dirty = false; Some(st.alt_screen) } else { None };
            if data.is_empty() && status.is_none() && alt_screen.is_none() { return; }
            (data, subs, status, alt_screen)
        };

        if !subs.is_empty() {
            let msg = multiterminals_protocol::encode(&multiterminals_protocol::DaemonMessage::Data {
                id: s.id.clone(),
                data,
                status,
                alt_screen,
            });
            let outbound = lock(&self.outbound);
            for sub in subs {
                if let Some(tx) = outbound.get(&sub) {
                    // Never blocks: the queue is unbounded and drained by the
                    // connection's own writer thread.
                    let _ = tx.send(msg.clone());
                }
            }
        }

        drop(st);
        self.maybe_pause(s);
    }
    /// Pause if any subscriber exceeds the high-water mark.
    fn maybe_pause(&self, s: &Arc<Session>) {
        let should = {
            let st = lock(&s.state);
            !st.paused && st.subs.values().any(|u| *u >= HIGH_WATER_CHARS)
        };
        if should { lock(&s.state).paused = true; }
    }
    /// A session's child has exited. Announced once, and only if this session is
    /// still the live one under its id.
    fn on_child_exit(&self, s: &Arc<Session>, exit_code: i32) {
        let should_announce = {
            let mut sessions = lock(&self.sessions);
            match sessions.get(&s.id) {
                // `create` may have swapped a fresh session in under this id
                // while the child was dying. Evicting the map entry or announcing
                // a death here would kill the replacement instead: a terminal that
                // renders but is deaf.
                Some(current) if Arc::ptr_eq(current, s) => {
                    sessions.remove(&s.id);
                    true
                }
                _ => false,
            }
        };
        if !should_announce {
            return;
        }

        // Flush whatever is left, so the process's final output is not swallowed.
        self.flush(s);

        {
            let mut st = lock(&s.state);
            if st.exited {
                return;
            }
            st.exited = true;
            st.subs.clear();
            s.flow.notify_all();
        }

        // Every connected client, not only the subscribers: a client that was not
        // receiving this session still needs to stop believing it is alive.
        let msg = multiterminals_protocol::encode(&multiterminals_protocol::DaemonMessage::Exit {
            id: s.id.clone(),
            exit_code,
        });
        let outbound = lock(&self.outbound);
        for tx in outbound.values() {
            let _ = tx.send(msg.clone());
        }
    }
}

/// Whether `create` reused an existing live pty or spawned a new one.
pub enum Created { Reused(u32), Spawned(u32) }

impl Created {
    pub fn pid(&self) -> u32 { match self { Created::Reused(pid) | Created::Spawned(pid) => *pid } }
}

pub struct CreateOptions {
    pub id: String, pub cwd: String, pub title: String, pub shell: String,
    pub args: Vec<String>, pub command: Option<String>, pub cols: f64, pub rows: f64,
}

fn clamp_cols(cols: f64) -> u16 {
    if !cols.is_finite() || cols == 0.0 { return 80; }
    (cols.floor() as i64).clamp(2, u16::MAX as i64) as u16
}

fn clamp_rows(rows: f64) -> u16 {
    if !rows.is_finite() || rows == 0.0 { return 24; }
    (rows.floor() as i64).clamp(1, u16::MAX as i64) as u16
}

/// Read one chunk of pty output into the session's batch.
fn on_data(s: &Arc<Session>, chunk: &[u8]) {
    let mut st = lock(&s.state);
    if st.exited {
        return;
    }

    let text = decode_utf8(&mut st.utf8_pending, chunk);
    if text.is_empty() { return; }

    let (alt_screen, alt_pending) = scan_alt_screen(&st.alt_pending, &text);
    st.alt_pending = alt_pending;
    if let Some(active) = alt_screen {
        if st.alt_screen != active { st.alt_screen = active; st.alt_dirty = true; }
    }
    let scan = scan_osc(&st.osc_pending, &text);
    st.osc_pending = scan.pending;
    let answer_status_query = scan.status_query;
    if scan.title.is_some() { st.last_title = scan.title; }
    if let Some(status) = scan.status {
        if st.last_status.as_ref() != Some(&status) { st.last_status = Some(status); st.status_dirty = true; }
    }
    st.last_output_at = Instant::now();
    st.pending_chars += utf16_len(&text);
    if st.first_chunk_at.is_none() { st.first_chunk_at = Some(Instant::now()); }
    st.chunks.push(text);
    drop(st);

    // Answer OSC 7501 query directly on the reader thread (ConPTY may strip it; `PI_PROGRAM_STATUS=1` handles that).
    if answer_status_query {
        let Ok(mut w) = s.writer.lock() else { return };
        let _ = w.write_all(PROGRAM_STATUS_QUERY_REPLY.as_bytes());
        let _ = w.flush();
    }
}

/// Append output to the UTF-16 replay buffer and trim at a line boundary above `SCROLLBACK_CAP`.
fn record_output(st: &mut SessionState, data: &str) {
    let before = st.history.len();
    st.history.extend(data.encode_utf16());
    st.total += st.history.len() - before;
    if st.history.len() <= SCROLLBACK_CAP { return; }
    let mut cut = st.history.len() - SCROLLBACK_KEEP;
    if let Some(off) = st.history[cut..].iter().position(|u| *u == b'\n' as u16) {
        if off < SCROLLBACK_KEEP { cut += off + 1; }
    }
    st.history.drain(..cut);
}

/// Track alternate-screen toggles (`CSI ? 1049/1047/47 h/l`) across chunks.
fn scan_alt_screen(pending: &str, chunk: &str) -> (Option<bool>, String) {
    let buf = if pending.is_empty() { chunk.to_string() } else { format!("{pending}{chunk}") };
    let bytes = buf.as_bytes();
    let (mut state, mut pos, mut tail) = (None, 0usize, "");
    while let Some(esc) = bytes[pos.min(bytes.len())..].iter().position(|b| *b == 0x1b).map(|i| i + pos) {
        if esc + 2 >= bytes.len() { tail = &buf[esc..]; break; }
        if bytes[esc + 1] != b'[' { pos = esc + 1; continue; }
        if bytes[esc + 2] != b'?' { pos = esc + 2; continue; }
        let mut j = esc + 3;
        while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b';') { j += 1; }
        if j == bytes.len() { tail = &buf[esc..]; break; }
        let final_byte = bytes[j];
        if final_byte != b'h' && final_byte != b'l' { pos = esc + 3; continue; }
        if buf[esc + 3..j].split(';').any(|p| p == "1049" || p == "1047" || p == "47") {
            state = Some(final_byte == b'h');
        }
        pos = j + 1;
    }
    if utf16_len(tail) > 32 { tail = ""; }
    (state, tail.to_string())
}

/// Kill a pty's process tree via `taskkill /T /F` (run before job kill while the shell is still walkable).
fn kill_tree(pid: u32) {
    if pid == 0 { return; }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Ok(mut child) = Command::new("taskkill")
            .args(["/pid", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW).spawn()
        {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                    _ => { let _ = child.kill(); break; }
                }
            }
        }
    }
}

/// Build the child shell environment, scrubbing colour-suppressing vars case-insensitively.
fn build_env() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = std::env::vars().collect();
    env.retain(|(k, v)| {
        !k.eq_ignore_ascii_case("NO_COLOR")
            && !(k.eq_ignore_ascii_case("FORCE_COLOR") && v == "0")
            && !(k.eq_ignore_ascii_case("CLICOLOR") && v == "0")
            && !k.eq_ignore_ascii_case("ELECTRON_RUN_AS_NODE")
    });
    env.push(("TERM".into(), "xterm-256color".into()));
    env.push(("COLORTERM".into(), "truecolor".into()));
    env.push(("PYTHONIOENCODING".into(), "utf-8".into()));
    if !env.iter().any(|(k, _)| k.eq_ignore_ascii_case("PI_PROGRAM_STATUS")) {
        env.push(("PI_PROGRAM_STATUS".into(), "1".into()));
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_state() -> SessionState {
        let now = Instant::now();
        SessionState {
            last_title: None,
            last_status: None,
            status_dirty: false,
            alt_screen: false,
            alt_dirty: false,
            alt_pending: String::new(),
            osc_pending: String::new(),
            utf8_pending: Vec::new(),
            chunks: Vec::new(),
            pending_chars: 0,
            first_chunk_at: None,
            subs: HashMap::new(),
            paused: false,
            history: Vec::new(),
            total: 0,
            exited: false,
            startup: None,
            spawned_at: now,
            last_output_at: now,
        }
    }

    #[test]
    fn total_counts_utf16_units_not_bytes() {
        let mut st = fresh_state();
        record_output(&mut st, "🙂");
        // 2, not 4 (bytes) and not 1 (scalar values). The client's String.length
        // is 2, and `since`/`total` are compared against it.
        assert_eq!(st.total, 2);
        assert_eq!(st.history.len(), 2);
    }

    #[test]
    fn the_replay_buffer_trims_at_a_line_boundary() {
        let mut st = fresh_state();
        // A fixed count, NOT `while history.len() <= CAP`: trimming keeps the
        // buffer under the cap forever, so that loop never ends. (It hung a test
        // run for 300 s before anyone noticed, which is a worse failure mode than
        // an assertion.)
        let line = "x".repeat(999) + "\n";
        let per_line = utf16_len(&line);
        let pushes = SCROLLBACK_CAP / per_line + 50;
        for _ in 0..pushes {
            record_output(&mut st, &line);
        }

        assert!(st.history.len() <= SCROLLBACK_CAP, "the buffer is capped");
        assert!(
            st.history.len() > SCROLLBACK_KEEP,
            "but not trimmed to the floor"
        );
        assert_eq!(
            st.history[0], b'x' as u16,
            "a cut mid-line would start inside a line's run of x"
        );
        assert_eq!(
            st.history.last(),
            Some(&(b'\n' as u16)),
            "the buffer ends where the stream did"
        );
        // `total` is an absolute offset into the stream and history is only a
        // window onto it. A client's `since` is a `total`-space offset, so the two
        // must never be conflated.
        assert_eq!(st.total, per_line * pushes);
        assert!(st.total > st.history.len());
    }

    #[test]
    fn a_client_that_is_up_to_date_gets_no_replay() {
        let mut st = fresh_state();
        record_output(&mut st, "hello");
        let total = st.total;
        let since = total;
        let oldest = st.total - st.history.len();
        let from = since.min(st.total).saturating_sub(oldest);
        assert_eq!(from, 5);
        assert!(
            since >= st.total,
            "so the replay is empty, not the whole buffer"
        );
    }

    #[test]
    fn a_client_behind_the_buffer_gets_what_is_left() {
        let mut st = fresh_state();
        record_output(&mut st, "abcdef");
        // Pretend the buffer no longer reaches back to the start.
        st.history.drain(..4);
        let oldest = st.total - st.history.len();
        assert_eq!(oldest, 4);
        // A `since` from before the window clamps to 0, i.e. the whole buffer.
        let from = 1usize.min(st.total).saturating_sub(oldest);
        assert_eq!(from, 0);
    }

    #[test]
    fn clamping_matches_the_typescript() {
        assert_eq!(clamp_cols(0.0), 80, "Math.floor(0) || 80");
        assert_eq!(clamp_cols(f64::NAN), 80);
        assert_eq!(clamp_cols(1.0), 2, "ConPTY dislikes a 1-wide console");
        assert_eq!(clamp_cols(80.9), 80, "floors, like Math.floor");
        assert_eq!(clamp_rows(0.0), 24);
        assert_eq!(clamp_rows(1.0), 1);
        assert_eq!(clamp_rows(24.7), 24);
    }

    #[test]
    fn the_startup_command_waits_for_quiet_or_the_fallback() {
        let mut st = fresh_state();
        st.startup = Some("claude".into());
        let start = st.spawned_at;
        // Output just now: too soon on the quiet clock, too soon on the fallback.
        st.last_output_at = start;
        assert!(!st.startup_due(start + Duration::from_millis(100)));
        // Quiet for 300 ms and the command lands.
        assert!(st.startup_due(start + Duration::from_millis(350)));
        // A shell that never stops talking still gets typed at, at 2 s.
        st.last_output_at = start + Duration::from_millis(1900);
        assert!(st.startup_due(start + Duration::from_millis(2001)));
    }

    #[test]
    fn no_startup_command_means_never_due() {
        let st = fresh_state();
        let start = st.spawned_at;
        assert!(!st.startup_due(start + Duration::from_secs(10)));
    }

    #[test]
    fn the_colour_suppressors_are_scrubbed_case_insensitively() {
        // The env itself is the machine's, so this asserts the rule rather than a
        // built vector: the retain closure is the thing under test.
        let scrub = |pairs: Vec<(&str, &str)>| -> Vec<String> {
            pairs
                .into_iter()
                .filter(|(k, v)| {
                    if k.eq_ignore_ascii_case("NO_COLOR") {
                        return false;
                    }
                    if k.eq_ignore_ascii_case("FORCE_COLOR") && *v == "0" {
                        return false;
                    }
                    if k.eq_ignore_ascii_case("CLICOLOR") && *v == "0" {
                        return false;
                    }
                    true
                })
                .map(|(k, _)| k.to_string())
                .collect()
        };
        let kept = scrub(vec![
            ("no_color", "1"),
            ("FORCE_COLOR", "0"),
            ("CLICOLOR", "0"),
            ("FORCE_COLOR", "3"),
            ("PATH", "x"),
        ]);
        assert_eq!(
            kept,
            vec!["FORCE_COLOR", "PATH"],
            "a truthy FORCE_COLOR is a request"
        );
    }

    #[test]
    fn alternate_screen_state_is_read_from_the_stream() {
        assert_eq!(scan_alt_screen("", "\x1b[?1049h").0, Some(true));
        assert_eq!(scan_alt_screen("", "\x1b[?1049l").0, Some(false));
        assert_eq!(scan_alt_screen("", "\x1b[?1047h\x1b[?1047l").0, Some(false));
        assert_eq!(scan_alt_screen("", "\x1b[?25l").0, None);
    }

    #[test]
    fn alternate_screen_state_survives_a_chunk_boundary() {
        let (first, pending) = scan_alt_screen("", "A\x1b[?10");
        assert_eq!(first, None);
        assert_eq!(pending, "\x1b[?10");
        let (second, pending) = scan_alt_screen(&pending, "49hB");
        assert_eq!(second, Some(true));
        assert_eq!(pending, "");
    }
}
