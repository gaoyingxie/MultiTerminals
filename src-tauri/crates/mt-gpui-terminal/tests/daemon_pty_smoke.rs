//! Real daemon/PTY end-to-end smoke for the GPUI terminal stack.
//!
//! Starts an isolated `multiterminals-daemon` (its own temp data directory, so the
//! developer's live daemon and sessions are untouched), connects
//! [`mt_core::pty_client::PtyClient`], creates a shell in a temp cwd, writes a
//! command, verifies the bytes arrive and parse into the expected grid line,
//! exercises resize + ack, then exits the shell and shuts the daemon down.
//!
//! The test auto-discovers `target/debug/multiterminals-daemon.exe` (or
//! `MT_DAEMON_EXE`). When neither exists it prints a clear SKIP line and returns,
//! so `cargo test -p mt-gpui-terminal` still works in a tree where the daemon was
//! not built. `scripts/gpui-pty-smoke.ps1` builds the daemon and sets
//! `MT_DAEMON_REQUIRE=1` so a missing binary is a failure there.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mt_core::pty_client::{PtyClient, PtyCreateOptions, PtyEvent, Sink};
use mt_gpui_terminal::{TermColors, Terminal, TerminalEvent};

const SESSION_ID: &str = "gpui-pty-smoke";
const MARKER: &str = "GPUI_PTY_OK";
const RESIZE_MARKER: &str = "GPUI_PTY_RESIZED";
const START_COLS: u16 = 100;
const START_ROWS: u16 = 30;
const END_COLS: u16 = 120;
const END_ROWS: u16 = 32;

#[cfg(not(windows))]
#[test]
fn daemon_pty_smoke_skips_outside_windows() {
    println!("GPUI_PTY_SMOKE_SKIP: the terminal daemon is Windows-only");
}

#[cfg(windows)]
#[test]
fn daemon_pty_smoke() {
    let Some(daemon_exe) = resolve_daemon_exe() else {
        let message = "no multiterminals-daemon.exe found (build `cargo build -p multiterminals-daemon` \
                       or point MT_DAEMON_EXE at it)";
        if env_flag("MT_DAEMON_REQUIRE") {
            panic!("GPUI_PTY_SMOKE_FAIL: {message}");
        }
        println!("GPUI_PTY_SMOKE_SKIP: {message}");
        return;
    };
    // `PtyClient::new` resolves the binary through `runtime::resolve`, which reads
    // `MT_DAEMON_EXE` at construction. Set it to whichever binary we discovered so
    // the client does not depend on its own executable sitting beside the daemon.
    std::env::set_var("MT_DAEMON_EXE", &daemon_exe);

    let root = smoke_root();
    let data_dir = root.join("data");
    let cwd = root.join("cwd");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    std::fs::create_dir_all(&cwd).expect("create temp cwd");

    let mut guard = SmokeGuard {
        root: root.clone(),
        data_dir: data_dir.clone(),
        client: None,
    };

    println!(
        "GPUI_PTY_SMOKE: daemon={} data={} cwd={}",
        daemon_exe.display(),
        data_dir.display(),
        cwd.display()
    );

    let (tx, rx): (Sender<PtyEvent>, Receiver<PtyEvent>) = mpsc::channel();
    let sink: Sink = Arc::new(move |event| {
        let _ = tx.send(event);
    });
    let client = Arc::new(PtyClient::new(data_dir.clone(), sink));
    guard.client = Some(Arc::clone(&client));

    let shell = mt_core::shell::default_shell();
    let options = PtyCreateOptions {
        id: SESSION_ID.to_string(),
        cwd: cwd.to_string_lossy().into_owned(),
        title: "GPUI PTY smoke".to_string(),
        args: mt_core::shell::shell_args(&shell),
        shell: shell.clone(),
        command: None,
        cols: START_COLS,
        rows: START_ROWS,
    };

    let pid = client
        .create(&options)
        .expect("daemon should create the smoke shell session");
    assert!(pid > 0, "expected a positive shell pid, got {pid}");
    println!(
        "GPUI_PTY_SMOKE: session {} created pid={pid} shell={shell}",
        SESSION_ID
    );

    let mut harness = Harness {
        session: SESSION_ID.to_string(),
        rx,
        terminal: Terminal::new(START_COLS as usize, START_ROWS as usize),
        raw: String::new(),
        acked_chars: 0,
        exit_code: None,
    };

    // 1. Write a command and wait for its parsed output line.
    client.write(SESSION_ID, &format!("echo {MARKER}\r"));
    let observed =
        harness.wait_for_output_line(&client, MARKER, Duration::from_secs(20));
    assert!(
        observed,
        "terminal never parsed output line {MARKER:?}; screen:\n{}\nraw tail:\n{}\nexit={:?}",
        harness.terminal.screen_text(),
        tail(&harness.raw, 2000),
        harness.exit_code
    );
    assert!(
        harness.raw.contains(MARKER),
        "PTY bytes never contained marker; raw tail:\n{}",
        tail(&harness.raw, 2000)
    );
    assert!(
        harness.acked_chars > 0,
        "no PTY data was acked to the daemon"
    );
    println!(
        "GPUI_PTY_SMOKE: observed parsed line {MARKER}, acked {} UTF-16 chars",
        harness.acked_chars
    );

    // 2. Resize the daemon PTY and the local grid, then prove output still flows.
    client.resize(SESSION_ID, END_COLS, END_ROWS);
    harness.terminal.resize(END_COLS as usize, END_ROWS as usize);
    assert_eq!(
        (harness.terminal.cols(), harness.terminal.rows()),
        (END_COLS as usize, END_ROWS as usize)
    );
    let snapshot = harness.terminal.snapshot(&TermColors::dark());
    assert_eq!(snapshot.cols, END_COLS as usize);
    assert_eq!(snapshot.rows, END_ROWS as usize);
    assert_eq!(
        snapshot.cells.len(),
        END_COLS as usize * END_ROWS as usize,
        "snapshot must always cover the full resized grid"
    );

    client.write(SESSION_ID, &format!("echo {RESIZE_MARKER}\r"));
    let resized_observed =
        harness.wait_for_output_line(&client, RESIZE_MARKER, Duration::from_secs(15));
    assert!(
        resized_observed,
        "terminal did not receive {RESIZE_MARKER:?} after resize; screen:\n{}\nraw tail:\n{}",
        harness.terminal.screen_text(),
        tail(&harness.raw, 2000)
    );
    assert!(
        harness.terminal
            .screen_text()
            .contains(MARKER),
        "pre-resize output disappeared after resize/ack; screen:\n{}",
        harness.terminal.screen_text()
    );
    println!(
        "GPUI_PTY_SMOKE: resize {END_COLS}x{END_ROWS} + ack confirmed ({} chars total)",
        harness.acked_chars
    );

    // 3. Exit the shell; the daemon should report the exit.
    client.write(SESSION_ID, "exit\r");
    harness.wait_for_exit(&client, Duration::from_secs(15));
    let exit_code = harness
        .exit_code
        .expect("daemon never sent PtyEvent::Exit after `exit`");
    assert_eq!(exit_code, 0, "shell exit code");
    println!("GPUI_PTY_SMOKE: shell exited with code {exit_code}");

    // 4. Stop the daemon and prove its discovery file is gone.
    let stopped = stop_client(&client, &data_dir);
    assert!(stopped, "daemon did not shut down and drop daemon.json");
    // The client is done; let the guard own the rest of the teardown.
    guard.client = Some(Arc::clone(&client));
    drop(client);

    // 5. Remove the temp root; fail the test if anything could not be removed.
    guard.cleanup();
    assert!(
        !root.exists(),
        "temp smoke directory was not removed: {}",
        root.display()
    );
    println!("GPUI_PTY_SMOKE_PASS session={SESSION_ID} ack_chars={}", harness.acked_chars);
}

#[cfg(windows)]
#[test]
fn daemon_pty_reconnect() {
    let Some(daemon_exe) = resolve_daemon_exe() else {
        let message = "no multiterminals-daemon.exe found (build `cargo build -p multiterminals-daemon` \
                       or point MT_DAEMON_EXE at it)";
        if env_flag("MT_DAEMON_REQUIRE") {
            panic!("GPUI_PTY_RECONNECT_FAIL: {message}");
        }
        println!("GPUI_PTY_RECONNECT_SKIP: {message}");
        return;
    };
    std::env::set_var("MT_DAEMON_EXE", &daemon_exe);

    // Under `scripts/gpui-pty-smoke.ps1`, MT_GPUI_SMOKE_TMP names the shared temp
    // root owned by the script. Keep this test in a child directory so its own
    // cleanup never races the original smoke test's root removal.
    let root = smoke_root().join("reconnect");
    let data_dir = root.join("data");
    let cwd = root.join("cwd");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    std::fs::create_dir_all(&cwd).expect("create temp cwd");

    let mut guard = SmokeGuard {
        root: root.clone(),
        data_dir: data_dir.clone(),
        client: None,
    };

    let session = "gpui-pty-reconnect";
    let before_marker = "GPUI_PTY_RECONNECT_BEFORE";
    let after_marker = "GPUI_PTY_RECONNECT_AFTER";
    let shell = mt_core::shell::default_shell();
    let options = PtyCreateOptions {
        id: session.to_string(),
        cwd: cwd.to_string_lossy().into_owned(),
        title: "GPUI PTY reconnect".to_string(),
        args: mt_core::shell::shell_args(&shell),
        shell: shell.clone(),
        command: None,
        cols: START_COLS,
        rows: START_ROWS,
    };

    // First connection: create a real shell and prove it produces parsed output.
    let (tx1, rx1): (Sender<PtyEvent>, Receiver<PtyEvent>) = mpsc::channel();
    let sink1: Sink = Arc::new(move |event| {
        let _ = tx1.send(event);
    });
    let client1 = Arc::new(PtyClient::new(data_dir.clone(), sink1));
    guard.client = Some(Arc::clone(&client1));

    let pid = client1
        .create(&options)
        .expect("daemon should create the reconnect smoke shell");
    assert!(pid > 0, "expected a positive shell pid, got {pid}");

    let mut harness1 = Harness {
        session: session.to_string(),
        rx: rx1,
        terminal: Terminal::new(START_COLS as usize, START_ROWS as usize),
        raw: String::new(),
        acked_chars: 0,
        exit_code: None,
    };
    client1.write(session, &format!("echo {before_marker}\r"));
    assert!(
        harness1.wait_for_output_line(&client1, before_marker, Duration::from_secs(20)),
        "first client never parsed {before_marker:?}; screen:\n{}\nraw tail:\n{}",
        harness1.terminal.screen_text(),
        tail(&harness1.raw, 2000)
    );
    println!("GPUI_PTY_RECONNECT: first client saw {before_marker} pid={pid}");

    // Drop the first connection WITHOUT shutdown: the daemon and its shell must
    // stay alive, which is what "closing the window keeps terminals" promises.
    client1.disconnect();
    guard.client = None;
    drop(client1);
    drop(harness1);
    std::thread::sleep(Duration::from_millis(250));

    // Second connection to the same data dir: create() reuses the live session
    // under the same id and attaches its replay stream.
    let (tx2, rx2): (Sender<PtyEvent>, Receiver<PtyEvent>) = mpsc::channel();
    let sink2: Sink = Arc::new(move |event| {
        let _ = tx2.send(event);
    });
    let client2 = Arc::new(PtyClient::new(data_dir.clone(), sink2));
    guard.client = Some(Arc::clone(&client2));
    let pid2 = client2
        .create(&options)
        .expect("reconnected client should attach/reuse the live session");
    assert_eq!(
        pid2, pid,
        "reconnect must reuse the live shell pid, not spawn a new shell"
    );

    let listed = client2.list();
    assert!(
        listed
            .iter()
            .any(|info| info.id == session && info.pid as i64 == pid && info.alive),
        "list() after reconnect did not report live session {session} pid={pid}: {listed:?}"
    );
    let titles = client2.titles();
    assert!(
        titles.iter().any(|title| title.id == session),
        "titles() after reconnect did not include {session}: {titles:?}"
    );
    println!(
        "GPUI_PTY_RECONNECT: list()/titles() see live session {session} pid={pid} titles={}",
        titles.len()
    );

    let mut harness2 = Harness {
        session: session.to_string(),
        rx: rx2,
        terminal: Terminal::new(START_COLS as usize, START_ROWS as usize),
        raw: String::new(),
        acked_chars: 0,
        exit_code: None,
    };
    assert!(
        harness2.pump_until(&client2, Duration::from_secs(10), |h| h
            .raw
            .contains(before_marker)),
        "reconnected client did not replay pre-disconnect output {before_marker:?}; raw tail:\n{}",
        tail(&harness2.raw, 2000)
    );
    // Attach starts a ConPTY repaint / PSReadLine redraw; typing into that race
    // can swallow or duplicate a character in the echo. Drain until the replay
    // has settled before sending new input, like a user would.
    harness2.pump_until(&client2, Duration::from_millis(400), |_| false);
    client2.write(session, &format!("echo {after_marker}\r"));
    assert!(
        harness2.wait_for_output_line(&client2, after_marker, Duration::from_secs(20)),
        "reconnected client never parsed {after_marker:?}; screen:\n{}\nraw tail:\n{}",
        harness2.terminal.screen_text(),
        tail(&harness2.raw, 2000)
    );
    assert!(
        harness2.raw.contains(before_marker),
        "reconnect replay did not include pre-disconnect output {before_marker:?}; raw tail:\n{}",
        tail(&harness2.raw, 2000)
    );
    println!(
        "GPUI_PTY_RECONNECT: reconnected client parsed {after_marker} with replay of {before_marker}"
    );

    // Terminate the reconnected shell, then stop the daemon cleanly. Typing
    // `exit` here is racy with ConPTY's replay nudge (the first keystroke after
    // the redraw can be swallowed), and the exit path itself is already proven
    // by `daemon_pty_smoke`; what this test adds is detach + reattach.
    client2.terminate(session);
    std::thread::sleep(Duration::from_millis(250));
    let stopped = stop_client(&client2, &data_dir);
    assert!(stopped, "daemon did not shut down and drop daemon.json");
    drop(client2);

    guard.cleanup();
    assert!(
        !root.exists(),
        "temp reconnect directory was not removed: {}",
        root.display()
    );
    println!(
        "GPUI_PTY_RECONNECT_PASS session={session} pid={pid} ack_chars={}",
        harness2.acked_chars
    );
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct Harness {
    session: String,
    rx: Receiver<PtyEvent>,
    terminal: Terminal,
    raw: String,
    acked_chars: u32,
    exit_code: Option<i32>,
}

impl Harness {
    /// Mirrors the GPUI shell wiring: feed bytes into the VT parser, ack the
    /// UTF-16 character count, and write terminal replies (DSR/DA queries) back
    /// to the PTY. Without forwarding `PtyWrite` replies, shells that ask for the
    /// cursor position (PSReadLine/ConPTY) block forever waiting for an answer.
    fn ingest(&mut self, client: &PtyClient, data: &str, replay: bool) {
        self.raw.push_str(data);
        if replay {
            // Attach history only paints; see `Terminal::feed_replay`.
            self.terminal.feed_replay(data.as_bytes());
        } else {
            self.terminal.feed(data.as_bytes());
        }
        let chars = data.encode_utf16().count() as u32;
        client.ack(&self.session, chars);
        self.acked_chars = self.acked_chars.saturating_add(chars);
        for event in self.terminal.drain_events() {
            if let TerminalEvent::PtyWrite(bytes) = event {
                client.write(&self.session, &String::from_utf8_lossy(&bytes));
            }
        }
    }

    /// Drain daemon events until `predicate` returns true or the deadline passes.
    fn pump_until(
        &mut self,
        client: &PtyClient,
        timeout: Duration,
        mut predicate: impl FnMut(&Self) -> bool,
    ) -> bool {
        if predicate(self) {
            return true;
        }
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return predicate(self);
            }
            let wait = remaining.min(Duration::from_millis(100));
            match self.rx.recv_timeout(wait) {
                Ok(PtyEvent::Data(payload)) => {
                    if payload.id != self.session {
                        continue;
                    }
                    self.ingest(client, &payload.data, payload.replay == Some(true));
                    if predicate(self) {
                        return true;
                    }
                }
                Ok(PtyEvent::Exit(payload)) => {
                    if payload.id == self.session {
                        self.exit_code = Some(payload.exit_code);
                    }
                    if predicate(self) {
                        return true;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if predicate(self) {
                        return true;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return predicate(self),
            }
        }
    }

    fn wait_for_output_line(&mut self, client: &PtyClient, marker: &str, timeout: Duration) -> bool {
        self.pump_until(client, timeout, |h| h.has_output_line(marker))
    }

    fn wait_for_exit(&mut self, client: &PtyClient, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.exit_code.is_some() {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return self.exit_code.is_some();
            }
            match self.rx.recv_timeout(remaining.min(Duration::from_millis(100))) {
                Ok(PtyEvent::Data(payload)) => {
                    if payload.id == self.session {
                        self.ingest(client, &payload.data, payload.replay == Some(true));
                    }
                }
                Ok(PtyEvent::Exit(payload)) => {
                    if payload.id == self.session {
                        self.exit_code = Some(payload.exit_code);
                        return true;
                    }
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return self.exit_code.is_some(),
            }
        }
    }

    fn has_output_line(&self, marker: &str) -> bool {
        (0..self.terminal.rows()).any(|row| {
            let text = self.terminal.row_text(row);
            text.trim() == marker
        })
    }
}

// ---------------------------------------------------------------------------
// Discovery / cleanup
// ---------------------------------------------------------------------------

fn resolve_daemon_exe() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("MT_DAEMON_EXE") {
        let path = PathBuf::from(raw.trim());
        if path.is_file() {
            return Some(path);
        }
    }
    let name = if cfg!(windows) {
        "multiterminals-daemon.exe"
    } else {
        "multiterminals-daemon"
    };

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(target) = std::env::var("CARGO_TARGET_DIR") {
        let target = PathBuf::from(target);
        let base = if target.is_absolute() {
            target
        } else {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join(target)
        };
        candidates.push(base.join("debug").join(name));
        candidates.push(base.join("debug/deps").join(name));
    }
    // Workspace `src-tauri/target/debug` relative to this crate (`crates/mt-gpui-terminal`).
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_dir = manifest_dir.join("..").join("..");
    candidates.push(workspace_dir.join("target").join("debug").join(name));

    // The test executable lives in `target/debug/deps`, so its grandparent is
    // `target/debug` regardless of where the workspace was checked out.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(debug_dir) = exe.parent().and_then(Path::parent) {
            candidates.push(debug_dir.join(name));
        }
    }

    candidates.into_iter().find(|p| p.is_file())
}

fn smoke_root() -> PathBuf {
    if let Ok(raw) = std::env::var("MT_GPUI_SMOKE_TMP") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "mt-gpui-pty-smoke-{}-{}",
        std::process::id(),
        n
    ))
}

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

fn tail(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        text.to_string()
    } else {
        chars[chars.len() - max_chars..].iter().collect()
    }
}

fn stop_client(client: &PtyClient, data_dir: &Path) -> bool {
    client.shutdown();
    client.disconnect();
    wait_for_record_gone(data_dir, Duration::from_secs(10))
}

fn wait_for_record_gone(data_dir: &Path, timeout: Duration) -> bool {
    let record = data_dir.join("daemon.json");
    let deadline = Instant::now() + timeout;
    loop {
        if !record.exists() {
            // The daemon removes the record immediately before exiting; give the
            // process a moment to release its log handle before deleting the dir.
            std::thread::sleep(Duration::from_millis(100));
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Read the pid out of a daemon discovery file without pulling serde into this
/// crate just for one integer.
fn daemon_pid_from_record(data_dir: &Path) -> Option<u32> {
    let raw = std::fs::read_to_string(data_dir.join("daemon.json")).ok()?;
    let idx = raw.find("\"pid\"")?;
    let rest = &raw[idx + 5..];
    let colon = rest.find(':')?;
    let digits: String = rest[colon + 1..]
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

fn remove_dir_with_retries(dir: &Path, timeout: Duration) -> bool {
    if !dir.exists() {
        return true;
    }
    let deadline = Instant::now() + timeout;
    loop {
        let _ = std::fs::remove_dir_all(dir);
        if !dir.exists() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

struct SmokeGuard {
    root: PathBuf,
    data_dir: PathBuf,
    client: Option<Arc<PtyClient>>,
}

impl SmokeGuard {
    fn cleanup(&mut self) {
        if let Some(client) = self.client.take() {
            client.shutdown();
            client.disconnect();
        }
        if !wait_for_record_gone(&self.data_dir, Duration::from_secs(5)) {
            // Either shutdown was never reached (an early panic) or the daemon is
            // wedged. Kill the process named by its own discovery file so nothing
            // is left behind.
            if let Some(pid) = daemon_pid_from_record(&self.data_dir) {
                kill_pid_tree(pid);
                let _ = wait_for_record_gone(&self.data_dir, Duration::from_secs(2));
            }
        }
        if !remove_dir_with_retries(&self.root, Duration::from_secs(5)) {
            eprintln!(
                "GPUI_PTY_SMOKE_WARN: could not remove temp dir {}",
                self.root.display()
            );
        }
    }
}

impl Drop for SmokeGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[cfg(windows)]
fn kill_pid_tree(pid: u32) {
    // `taskkill /T` takes the whole shell tree down too, matching what the daemon
    // does; this is only the emergency path when a test panicked before shutdown.
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(not(windows))]
fn kill_pid_tree(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status();
}
