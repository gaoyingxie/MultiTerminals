//! The terminal daemon. Owns every pty so they outlive the window.
//!
//! See `docs/tauri-migration.md` phase 1. It speaks the wire protocol defined in the
//! `protocol` crate (version 6, newline-delimited JSON over a named pipe) — the same
//! format the Node daemon it replaced spoke, which is what let the rewrite be judged
//! one end at a time against the then-unmodified Electron app.
//!
//! Why a separate process at all: a pty lives exactly as long as the process that
//! spawned it. ConPTY tears the console down when its host dies, so as long as the
//! ptys belonged to the app's main process, closing the window killed every
//! terminal — including a `claude` in the middle of a long task. Moving ownership
//! out here makes "close the window" mean "detach", and reopening the app
//! reattaches to the same processes and replays their scrollback.
//!
//! Usage: `multiterminals-daemon --dir <userDataDir> --pipe <name> --token <secret>`

mod job;
mod osc;
mod pipe;
mod repaint;
mod sessions;

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use multiterminals_protocol::{
    encode, iso_now, ClientMessage, DaemonMessage, LineDecoder, Request,
    DAEMON_FILE, DAEMON_LOG, PROTOCOL_VERSION,
};
use sessions::{CreateOptions, SessionManager};

/// Exit once there has been nothing to own and nobody to talk to for this long.
const IDLE_EXIT_MS: u64 = 10 * 60 * 1000;
/// Truncate the log once it passes this, so it cannot grow without bound.
const LOG_MAX_BYTES: u64 = 1024 * 1024;

const USAGE: &str = "usage: multiterminals-daemon --dir <dir> --pipe <name> --token <secret>";

#[derive(Debug)]
struct Args {
    dir: String,
    pipe: String,
    token: String,
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    // Same shape as the Node daemon's parser: a flag is followed by its value, and
    // a value that starts with `--` is not one.
    let get = |flag: &str| -> Option<String> {
        let at = argv.iter().position(|a| a == flag)?;
        let value = argv.get(at + 1)?;
        if value.starts_with("--") {
            None
        } else {
            Some(value.clone())
        }
    };

    let dir = get("--dir");
    let pipe = get("--pipe");
    let token = get("--token");
    match (dir, pipe, token) {
        (Some(dir), Some(pipe), Some(token)) => Ok(Args { dir, pipe, token }),
        _ => Err(USAGE.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Logging
// ---------------------------------------------------------------------------

pub(crate) struct Logger {
    file: String,
}

impl Logger {
    pub(crate) fn log(&self, message: &str) {
        let line = format!("{} [{}] {}\n", iso_now(), std::process::id(), message);
        let too_big = std::fs::metadata(&self.file)
            .map(|m| m.len() > LOG_MAX_BYTES)
            .unwrap_or(false);
        let write = if too_big {
            std::fs::write(&self.file, format!("{line}--- log truncated ---\n"))
        } else {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.file)
                .and_then(|mut f| f.write_all(line.as_bytes()))
        };
        // A daemon that cannot log must still run.
        let _ = write;

        // Handy when started by hand for debugging; the app spawns it with stdio
        // ignored, so this is normally invisible.
        print!("{line}");
        let _ = std::io::stdout().flush();
    }
}

/// Which ConPTY this daemon's sessions will get, for the log.
///
/// `portable-pty` loads `conpty.dll` from the directory of this executable when one is there
/// (the load is relative to the executable, not the working directory) and uses the system
/// ConPTY otherwise, so this is a check of the two files rather than a load. It is the only
/// place that answers "is the user running MT's ConPTY or Windows'?" without a debugger.
#[cfg(windows)]
fn conpty_flavor() -> &'static str {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()));
    let has = |name: &str| beside.as_deref().is_some_and(|dir| dir.join(name).exists());
    match (has("conpty.dll"), has("OpenConsole.exe")) {
        (true, true) => "bundled (conpty.dll and OpenConsole.exe beside the daemon)",
        (false, false) => "system (no conpty.dll beside the daemon)",
        // Both halves of a broken install: `portable-pty` loads whatever `conpty.dll` it
        // finds, so the first case starts and then fails per session.
        (true, false) => "bundled dll without OpenConsole.exe — every session will fail",
        (false, true) => "OpenConsole.exe is there but conpty.dll is not; the system one is in use",
    }
}

// ---------------------------------------------------------------------------
// Connection handling
// ---------------------------------------------------------------------------

static NEXT_CONN: AtomicU64 = AtomicU64::new(1);

/// One client, from handshake to disconnect.
fn handle_connection(
    stream: File,
    mgr: Arc<SessionManager>,
    token: String,
    log: Arc<Logger>,
    dir: String,
) {
    let conn_id = NEXT_CONN.fetch_add(1, Ordering::Relaxed);

    // Outbound goes through a queue drained by this connection's own writer
    // thread, so emitting never blocks on a slow client. Node's `sock.write`
    // buffering gave that for free; without it the ticker — which serves every
    // session — would stall behind one wedged socket.
    let (tx, rx) = mpsc::channel::<String>();
    mgr.register(conn_id, tx);

    // One handle, used from two threads at once — which is exactly what the pipe
    // has to support and what it did not before. See `pipe.rs` for the measurement:
    // on a SYNCHRONOUS handle the reader's blocking ReadFile and the writer's
    // WriteFile fight over the handle and the write comes back ERROR_NO_DATA, so
    // every client after the first got silence. `PipeIo` is overlapped, which is
    // what makes two outstanding operations on one handle legal.
    let io = match pipe::PipeIo::new(stream) {
        Ok(io) => Arc::new(io),
        Err(e) => {
            log.log(&format!("could not set up the connection's I/O: {e}"));
            mgr.unregister(conn_id);
            return;
        }
    };

    let for_writer = Arc::clone(&io);
    let writer = match std::thread::Builder::new()
        .name(format!("conn-write-{conn_id}"))
        .spawn(move || {
            for line in rx {
                if for_writer.write_all(line.as_bytes()).is_err() {
                    break;
                }
            }
        }) {
        Ok(h) => h,
        Err(e) => {
            // A silent failure here means a connection that answers nothing at
            // all, which is indistinguishable from a protocol bug.
            log.log(&format!("could not start the writer thread: {e}"));
            mgr.unregister(conn_id);
            mgr.detach_all(conn_id);
            return;
        }
    };

    let mut decoder: LineDecoder<ClientMessage> = LineDecoder::new();
    let mut ready_state = false;
    let mut buf = vec![0u8; 64 * 1024];
    let mut shutdown_requested = false;

    'read: loop {
        let n = match io.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };

        for msg in decoder.push(&buf[..n]) {
            if !ready_state {
                let ClientMessage::Hello { hello } = msg else {
                    send_now(conn_id, &mgr, &DaemonMessage::Denied { reason: "expected hello".into() });
                    break 'read;
                };
                if hello.token != token {
                    log.log("rejected a client with a bad token");
                    send_now(conn_id, &mgr, &DaemonMessage::Denied { reason: "bad token".into() });
                    break 'read;
                }
                if hello.protocol != PROTOCOL_VERSION {
                    log.log(&format!("rejected a client on protocol {}", hello.protocol));
                    send_now(
                        conn_id,
                        &mgr,
                        &DaemonMessage::Denied {
                            reason: format!("protocol mismatch (daemon speaks {PROTOCOL_VERSION})"),
                        },
                    );
                    break 'read;
                }
                ready_state = true;
                log.log(&format!("client connected: {}", hello.client));
                send_now(conn_id, &mgr, &DaemonMessage::Ready { pid: std::process::id() });
                continue;
            }

            let ClientMessage::Req { rid, req } = msg else {
                // A second hello is a protocol error, but not worth a disconnect:
                // the TypeScript side ignores it too.
                continue;
            };

            let shutdown_after = matches!(req, Request::Shutdown);
            match dispatch(&mgr, conn_id, req, &log) {
                Ok(result) => {
                    if let Some(rid) = rid {
                        send_now(conn_id, &mgr, &DaemonMessage::Reply { rid, ok: true, result: Some(result), error: None });
                    }
                }
                // `kill` of an unknown id, `write` to a dead pty and friends are
                // normal races, not failures: the ids come from a client whose
                // picture of the world is always a little stale.
                Err(e) => {
                    if let Some(rid) = rid {
                        send_now(conn_id, &mgr, &DaemonMessage::Reply { rid, ok: false, result: None, error: Some(e) });
                    }
                }
            }
            if shutdown_after {
                shutdown_requested = true;
                break 'read;
            }
        }
    }

    mgr.unregister(conn_id);
    let released = mgr.detach_all(conn_id);
    if released > 0 {
        log.log(&format!(
            "client disconnected ({released} session(s) released)"
        ));
    }
    // Joined BEFORE a requested shutdown, so the reply that acknowledged the
    // request is on its way out before the process ends. Exiting first would work
    // too and would look identical from here — the client would just report a
    // connection reset instead of an answer.
    let _ = writer.join();
    if shutdown_requested {
        shutdown(&mgr, &log, &dir, "requested");
    }
}

/// Queue a message for this connection's writer thread.
///
/// Used for the messages that must go out even though the reader loop is about to
/// end (a `denied`, a `ready`), so it does not need a return value.
fn send_now(conn: u64, mgr: &Arc<SessionManager>, msg: &DaemonMessage) {
    mgr.send_to(conn, &encode(msg));
}

fn dispatch(
    mgr: &Arc<SessionManager>,
    conn: u64,
    req: Request,
    log: &Arc<Logger>,
) -> Result<serde_json::Value, String> {
    match req {
        Request::Create {
            id,
            cwd,
            title,
            shell,
            args,
            command,
            cols,
            rows,
        } => {
            let created = mgr.create(CreateOptions {
                id: id.clone(),
                cwd,
                title,
                shell,
                args,
                command,
                cols,
                rows,
            })?;
            // `tests/test-daemon.mjs` counts this exact line to prove a restored
            // tab was NOT respawned — so reuse must not say "spawned". It did, and
            // the assertion was therefore unsatisfiable on a daemon that was
            // behaving correctly. See `sessions::Created`.
            match created {
                sessions::Created::Spawned(pid) => {
                    log.log(&format!("session {id} spawned (pid {pid})"))
                }
                sessions::Created::Reused(pid) => log.log(&format!(
                    "session {id} reattached to the live pty (pid {pid})"
                )),
            }
            Ok(serde_json::json!({ "pid": created.pid() }))
        }
        Request::Attach { id, since } => {
            let since = since.unwrap_or(0.0).max(0.0) as usize;
            let result = mgr
                .attach(conn, &id, since)
                .ok_or_else(|| format!("no such session: {id}"))?;
            Ok(serde_json::json!({
                "pid": result.pid,
                "replay": multiterminals_protocol::utf16_len(&result.replay),
                "total": result.total,
            }))
        }
        Request::Write { id, data } => {
            mgr.write(&id, &data);
            Ok(serde_json::Value::Null)
        }
        Request::Resize { id, cols, rows } => {
            mgr.resize(&id, cols, rows);
            Ok(serde_json::Value::Null)
        }
        Request::Ack { id, chars } => {
            mgr.ack(conn, &id, chars.max(0.0) as usize);
            Ok(serde_json::Value::Null)
        }
        Request::Kill { id } => {
            mgr.kill(&id);
            Ok(serde_json::json!({}))
        }
        Request::List => serde_json::to_value(mgr.list()).map_err(|e| e.to_string()),
        Request::Titles => serde_json::to_value(mgr.titles()).map_err(|e| e.to_string()),
        Request::Shutdown => Ok(serde_json::json!({ "stopping": true })),
        Request::Unknown => Err("unknown request".to_string()),
    }
}

// ---------------------------------------------------------------------------
// Named pipe server
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(String::as_str) == Some("--repaint-console") {
        return std::process::ExitCode::from(repaint::run(argv.get(1).and_then(|a| a.parse().ok()).unwrap_or(0)));
    }
    let args = match parse_args(&argv) {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("{msg}");
            return std::process::ExitCode::from(64);
        }
    };

    let _ = std::fs::create_dir_all(&args.dir);
    let log = Arc::new(Logger {
        file: std::path::Path::new(&args.dir)
            .join(DAEMON_LOG)
            .to_string_lossy()
            .into_owned(),
    });

    // Once, at startup: this is what a bug report needs to say which ConPTY was running.
    log.log(&format!("conpty: {}", conpty_flavor()));
    let manager = Arc::new(SessionManager::new(Arc::clone(&log)));

    let address = pipe::full_name(&args.pipe);

    // The ticker: one thread drives batch flushing, the startup command's two
    // clocks, and the idle exit. Five milliseconds, because the batch target is
    // 8 and a tick has to be able to land inside it.
    {
        let (mgr, ticker_log, dir) = (Arc::clone(&manager), Arc::clone(&log), args.dir.clone());
        if let Err(e) = std::thread::Builder::new().name("ticker".into()).spawn(move || {
            let mut idle_since = Instant::now();
            loop {
                std::thread::sleep(Duration::from_millis(sessions::TICK_MS));
                mgr.tick();
                if mgr.size() > 0 || mgr.has_clients() {
                    idle_since = Instant::now();
                    continue;
                }
                if idle_since.elapsed() >= Duration::from_millis(IDLE_EXIT_MS) {
                    ticker_log.log("idle with no sessions and no clients — exiting");
                    shutdown(&mgr, &ticker_log, &dir, "idle");
                }
            }
        }) {
            log.log(&format!("could not start the ticker thread: {e}"));
            return std::process::ExitCode::from(70);
        }
    }

    {
        let mut first = true;
        loop {
            let stream = match pipe::create_instance(&address, first) {
                Ok(s) => s,
                Err(e) => {
                    // A busy pipe means another daemon already owns this name.
                    // That is not fatal for the machine — it is fatal for this
                    // process, and the client reports it rather than silently
                    // running without terminals. Exit codes match the Node
                    // daemon's (73 for EADDRINUSE, 70 otherwise).
                    log.log(&format!("listen failed on {address}: {e}"));
                    let code = if pipe::is_addr_in_use(&e) { 73 } else { 70 };
                    return std::process::ExitCode::from(code);
                }
            };

            if first {
                // Now, and not after the first client arrives: the discovery file
                // is what a client waits for before it connects, so writing it
                // later means each side waits for the other.
                log.log(&format!(
                    "listening on {address} (protocol {PROTOCOL_VERSION})"
                ));
                write_record(&args, &address, &log);
                // The client waits for the record, not this line; it just makes a
                // hand-started daemon usable.
                println!("ready {address}");
                let _ = std::io::stdout().flush();
                first = false;
            }

            if let Err(e) = pipe::wait_for_client(&stream) {
                log.log(&format!("accept failed on {address}: {e}"));
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }

            let mgr = Arc::clone(&manager);
            let token = args.token.clone();
            let log = Arc::clone(&log);
            let dir = args.dir.clone();
            // A panic in here must not take the process down: `panic` is unwind
            // workspace-wide for exactly this reason, and one misbehaving client
            // must not be able to kill every terminal on the machine.
            let _ = std::thread::Builder::new()
                .name("conn".into())
                .spawn(move || handle_connection(stream, mgr, token, log, dir));
        }
    }
}

fn write_record(args: &Args, address: &str, log: &Arc<Logger>) {
    let record = multiterminals_protocol::DaemonRecord {
        protocol: PROTOCOL_VERSION,
        pipe: address.to_string(),
        token: args.token.clone(),
        pid: std::process::id(),
        started_at: iso_now(),
    };
    let file = std::path::Path::new(&args.dir).join(DAEMON_FILE);
    let tmp = file.with_extension("json.tmp");
    let body = match serde_json::to_string_pretty(&record) {
        Ok(b) => b,
        Err(e) => {
            log.log(&format!("could not serialise {DAEMON_FILE}: {e}"));
            return;
        }
    };
    // Written beside and renamed, so a client reading it never sees half a file.
    if let Err(e) = std::fs::write(&tmp, body).and_then(|_| std::fs::rename(&tmp, &file)) {
        log.log(&format!("could not write {DAEMON_FILE}: {e}"));
    }
}

/// Remove the discovery file, but only if it still describes this process.
fn remove_record(dir: &str, log: &Arc<Logger>) {
    let file = std::path::Path::new(dir).join(DAEMON_FILE);
    let Ok(raw) = std::fs::read_to_string(&file) else {
        return; // absent or unreadable: nothing to clean up
    };
    match serde_json::from_str::<multiterminals_protocol::DaemonRecord>(&raw) {
        Ok(rec) if rec.pid == std::process::id() => {
            let _ = std::fs::remove_file(&file);
        }
        Ok(_) => {}
        Err(e) => log.log(&format!(
            "could not parse {DAEMON_FILE} while shutting down: {e}"
        )),
    }
}

/// Kill every session, drop the record, and exit.
fn shutdown(mgr: &Arc<SessionManager>, log: &Arc<Logger>, dir: &str, reason: &str) -> ! {
    log.log(&format!(
        "shutdown ({reason}): killing {} session(s)",
        mgr.size()
    ));
    mgr.kill_all();
    remove_record(dir, log);
    // The accept loop is blocked in ConnectNamedPipe on another thread and the
    // writer threads are blocked on their queues; nothing here is worth waiting
    // for once the ptys are gone.
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_the_three_flags() {
        let a = parse_args(&argv(&["--dir", "d", "--pipe", "p", "--token", "t"])).unwrap();
        assert_eq!(
            (a.dir.as_str(), a.pipe.as_str(), a.token.as_str()),
            ("d", "p", "t")
        );
    }

    #[test]
    fn flags_are_found_in_any_order() {
        let a = parse_args(&argv(&["--token", "t", "--pipe", "p", "--dir", "d"])).unwrap();
        assert_eq!(a.dir, "d");
    }

    #[test]
    fn a_missing_flag_is_a_usage_error_not_a_panic() {
        assert!(parse_args(&argv(&["--dir", "d", "--pipe", "p"])).is_err());
        assert!(parse_args(&argv(&[])).is_err());
    }

    #[test]
    fn a_value_that_looks_like_a_flag_is_not_taken() {
        // `--dir --pipe` must not yield a dir called "--pipe".
        assert!(parse_args(&argv(&["--dir", "--pipe", "p", "--token", "t"])).is_err());
    }
}
