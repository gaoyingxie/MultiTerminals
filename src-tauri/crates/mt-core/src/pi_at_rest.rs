//! The `/` commands of a project that has no pi process running.
//!
//! # Why this exists
//!
//! `get_commands` is a question only a live pi can answer, and a chat tab only
//! gets a live pi once the user sends something. So the one moment the `/` menu
//! is most useful — the empty composer, before the first message — is the one
//! moment it had nothing to list. `docs/chat-mode.md` §10.6 already accepts a
//! fallback for the startup card; this is the same fallback for the menu.
//!
//! # What the probe is allowed to do
//!
//! `pi --mode rpc --no-session`, one `get_commands` request, and a kill. That is
//! the whole of it:
//!
//! - **no session** — `--no-session` means pi writes no session file, so a probe
//!   cannot leave a conversation behind or collide with the one a terminal is
//!   running in the same folder.
//! - **no prompt** — the only line written to stdin is the `get_commands`
//!   request. Nothing reaches a model, nothing is billed, nothing is recorded.
//! - **no trust** — pi's saved project-trust decision picks what loads; the probe
//!   answers no dialog. An `extension_ui_request` is left unanswered on purpose:
//!   pi's command loop handles input lines independently of pending extension
//!   requests (`dist/modes/rpc/rpc-mode.js`, `handleInputLine`), so declining to
//!   speak is a way to grant nothing, and a probe that hangs on a dialog is a
//!   timeout rather than a silent approval.
//! - **no tools limit** — Orca's catalog passes no `--no-tools --no-mcp`
//!   (`rpc-at-rest-commands.ts` builds the launch without a `tools` option), and
//!   neither do we: `--no-tools` disables extension tools, and the commands this
//!   asks for are registered by those same extensions.
//!
//! # Only on an explicit read
//!
//! A probe starts a process, so nothing here runs on a timer or on a render. The
//! renderer asks — a `/` typed into the composer — and that is the only caller.
//!
//! # What a failure means
//!
//! pi refuses to start in RPC mode when it cannot pick a model
//! (`dist/main.js`: `No models available.` on stderr, then `exit(1)`), so the
//! stderr tail is kept and folded into the error text: it is what lets the UI say
//! "pi is not signed in" instead of "the probe timed out".

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::chat_process::{ask_once_in, Agent};
use crate::lock::LockOrRecover;

/// The whole scan: waiting for a slot, starting pi, and the answer.
///
/// Orca's `SCAN_TIMEOUT_MS`. It is larger than [`PROBE_TIMEOUT`] because a caller
/// that queues behind two running probes should get the time that is left, not a
/// fresh probe budget on top of the wait.
const SCAN_TIMEOUT: Duration = Duration::from_secs(20);

/// One probe, from spawn to answer. Orca's `PROBE_TIMEOUT_MS`: a cold `node`
/// start plus loading a project's extensions is seconds, not tens of seconds.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Probes running at once, across every project. Orca's `PrioritySemaphore(2)`.
/// Two is enough for a user flipping between tabs and small enough that a probe
/// storm cannot starve the machine that is also running a chat.
const MAX_CONCURRENT: usize = 2;

/// How long a successful answer stays true. Orca's `AT_REST_COMMANDS_TTL_MS`:
/// the list changes when a project's extensions or skills change, which is a
/// human editing files, not a process ticking.
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);

/// How long a failure is remembered. Orca's `FAILED_SCAN_RETRY_MS`: long enough
/// that holding `/` down does not spawn a process per keystroke, short enough
/// that signing in and typing `/` again works.
const FAILED_RETRY: Duration = Duration::from_secs(10);

/// The one line the probe writes. `id` is what [`parse_commands_record`] matches.
const REQUEST: &str = "{\"id\":\"commands\",\"type\":\"get_commands\"}\n";

/// A row of pi's `get_commands`, shaped like `ChatCommand` in
/// `src/renderer/chat-rpc.ts` so the renderer can use one type for both sources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtRestCommand {
    pub name: String,
    pub description: String,
    pub source: String,
}

/// One project's command list, asking pi if the cache cannot answer.
///
/// `cwd` is the chat's own directory: extensions, prompt templates and skills are
/// discovered per project, so another folder's answer would be wrong.
pub fn commands(cwd: &str) -> Result<Vec<AtRestCommand>, String> {
    let now = Instant::now();
    if let Some(hit) = cached(cwd, now) {
        return hit;
    }

    let deadline = now + SCAN_TIMEOUT;
    let _permit = acquire(gate(), deadline)?;
    // The slot wait came out of the scan budget, so what is left bounds the probe.
    let budget = deadline
        .saturating_duration_since(Instant::now())
        .min(PROBE_TIMEOUT);

    let mut stderr = Vec::new();
    let answer = ask_once_in(
        Agent::Pi,
        &["--mode", "rpc", "--no-session"],
        cwd,
        REQUEST,
        parse_commands_record,
        budget,
        &mut stderr,
    );
    let outcome = match answer {
        Ok(Some(Ok(commands))) => Ok(commands),
        Ok(Some(Err(message))) => Err(refusal(message, &stderr)),
        Ok(None) => Err(refusal(
            format!("pi did not answer within {}s", budget.as_secs()),
            &stderr,
        )),
        Err(error) => Err(refusal(error, &stderr)),
    };
    remember(cwd, Instant::now(), outcome.clone());
    outcome
}

/// pi's answer to `get_commands` (request `commands`): `None` for any other line,
/// `Err` for a refusal.
///
/// The `type` is checked before the `id` because the probe deliberately leaves
/// pi's `extension_ui_request` lines unanswered, and those carry an `id` of
/// pi's own choosing. Reading one as a refusal would end the probe on a line
/// that says nothing about `get_commands`.
fn parse_commands_record(line: &str) -> Option<Result<Vec<AtRestCommand>, String>> {
    let record = serde_json::from_str::<Value>(line).ok()?;
    if record.get("type").and_then(Value::as_str) != Some("response") {
        return None;
    }
    if record.get("id").and_then(Value::as_str) != Some("commands") {
        return None;
    }
    if record.get("success").and_then(Value::as_bool) != Some(true) {
        let message = record
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("pi refused to list its commands");
        return Some(Err(message.to_string()));
    }
    let rows = record.pointer("/data/commands").and_then(Value::as_array);
    let mut commands = Vec::new();
    for row in rows.into_iter().flatten() {
        let text = |key: &str| {
            row.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        // pi names an extension command by its invocation name and a skill as
        // `skill:<name>`; the composer completes on the bare name, which is what
        // `ChatRpcSession.commands()` strips the leading slash off.
        let raw = text("name");
        let name = raw.strip_prefix('/').unwrap_or(&raw).to_string();
        if name.is_empty() {
            continue;
        }
        commands.push(AtRestCommand {
            name,
            description: text("description"),
            source: text("source"),
        });
    }
    Some(Ok(commands))
}

/// The error the renderer classifies, with whatever pi said on the way out.
///
/// Without the tail every failure is the same string and the UI cannot tell a
/// missing key from a slow disk.
fn refusal(reason: String, stderr: &[String]) -> String {
    let said: Vec<String> = stderr
        .iter()
        .map(|line| strip_ansi(line).trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    if said.is_empty() {
        return reason;
    }
    format!("{reason} (pi said: {})", said.join(" / "))
}

/// Drop CSI sequences: pi colours its refusals with chalk, and a classification
/// that has to see `No models available.` cannot have `[31m` in the middle.
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(character) = chars.next() {
        if character != '\u{1b}' {
            out.push(character);
            continue;
        }
        if chars.peek() == Some(&'[') {
            chars.next();
            for parameter in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&parameter) {
                    break;
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Cache
// ---------------------------------------------------------------------------

struct Entry {
    at: Instant,
    outcome: Result<Vec<AtRestCommand>, String>,
}

fn cache() -> &'static Mutex<HashMap<String, Entry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached(cwd: &str, now: Instant) -> Option<Result<Vec<AtRestCommand>, String>> {
    let cache = cache().lock_or_recover();
    let entry = cache.get(cwd)?;
    let ttl = if entry.outcome.is_ok() {
        CACHE_TTL
    } else {
        FAILED_RETRY
    };
    (now.saturating_duration_since(entry.at) < ttl).then(|| entry.outcome.clone())
}

fn remember(cwd: &str, at: Instant, outcome: Result<Vec<AtRestCommand>, String>) {
    cache()
        .lock_or_recover()
        .insert(cwd.to_string(), Entry { at, outcome });
}

// ---------------------------------------------------------------------------
// Admission
// ---------------------------------------------------------------------------

/// A counting semaphore, because "at most two probes" has to hold across the
/// tabs of one window, not across one call.
#[derive(Debug)]
struct Gate {
    free: Mutex<usize>,
    changed: Condvar,
}

impl Gate {
    fn new(permits: usize) -> Self {
        Self {
            free: Mutex::new(permits),
            changed: Condvar::new(),
        }
    }
}

fn gate() -> &'static Gate {
    static GATE: OnceLock<Gate> = OnceLock::new();
    GATE.get_or_init(|| Gate::new(MAX_CONCURRENT))
}

/// Held for the length of one probe; the slot goes back when it drops, including
/// on an early return.
#[derive(Debug)]
struct Permit<'a> {
    gate: &'a Gate,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *self.gate.free.lock_or_recover() += 1;
        self.gate.changed.notify_one();
    }
}

/// Take a slot, or give up at `deadline`.
///
/// A wait that never ends would turn a busy moment into a hung `/` menu, so the
/// deadline is the same one that bounds the whole scan.
fn acquire(gate: &Gate, deadline: Instant) -> Result<Permit<'_>, String> {
    let mut free = gate.free.lock_or_recover();
    while *free == 0 {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return Err(format!(
                "Timed out waiting for a free probe slot ({MAX_CONCURRENT} in use)"
            ));
        };
        let (guard, _) = gate
            .changed
            .wait_timeout(free, left)
            .unwrap_or_else(|error| error.into_inner());
        free = guard;
    }
    *free -= 1;
    Ok(Permit { gate })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_row_keeps_pi_s_own_fields() {
        let line = r#"{"id":"commands","type":"response","success":true,"data":{"commands":[
            {"name":"review","description":"Review a diff","source":"extension"},
            {"name":"skill:brainstorm","description":"","source":"skill"}
        ]}}"#;
        let rows = parse_commands_record(line).unwrap().unwrap();
        assert_eq!(
            rows,
            vec![
                AtRestCommand {
                    name: "review".into(),
                    description: "Review a diff".into(),
                    source: "extension".into(),
                },
                AtRestCommand {
                    name: "skill:brainstorm".into(),
                    description: String::new(),
                    source: "skill".into(),
                },
            ]
        );
    }

    #[test]
    fn a_leading_slash_is_dropped_and_a_nameless_row_is_skipped() {
        let line = r#"{"id":"commands","type":"response","success":true,"data":{"commands":[
            {"name":"/ship","source":"prompt"},
            {"name":"","source":"prompt"},
            {"source":"prompt"}
        ]}}"#;
        let rows = parse_commands_record(line).unwrap().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "ship");
    }

    #[test]
    fn an_answer_without_commands_is_an_empty_list_not_a_failure() {
        let line = r#"{"id":"commands","type":"response","success":true,"data":{}}"#;
        assert_eq!(parse_commands_record(line).unwrap().unwrap(), vec![]);
    }

    #[test]
    fn a_refusal_carries_pi_s_message() {
        let line = r#"{"id":"commands","type":"response","success":false,"error":"Unknown command: get_commands"}"#;
        assert_eq!(
            parse_commands_record(line).unwrap().unwrap_err(),
            "Unknown command: get_commands"
        );
    }

    #[test]
    fn another_request_s_answer_is_not_this_one() {
        assert!(parse_commands_record(r#"{"id":"models","success":true,"data":{}}"#).is_none());
        assert!(parse_commands_record("not json").is_none());
        assert!(parse_commands_record(r#"{"type":"extension_ui_request","id":"commands"}"#)
            .is_none());
    }

    #[test]
    fn a_refusal_repeats_what_pi_wrote_to_stderr() {
        let stderr = vec![
            String::new(),
            "\u{1b}[31mNo models available.\u{1b}[39m Use /login to log into a provider."
                .to_string(),
        ];
        let text = refusal("pi did not answer within 15s".into(), &stderr);
        assert!(text.starts_with("pi did not answer within 15s"));
        assert!(text.contains("No models available."));
        assert!(!text.contains('\u{1b}'));
    }

    #[test]
    fn a_silent_failure_stays_the_bare_reason() {
        assert_eq!(refusal("boom".into(), &[]), "boom");
        assert_eq!(refusal("boom".into(), &["  ".to_string()]), "boom");
    }

    #[test]
    fn a_cached_success_expires_and_a_cached_failure_comes_back_sooner() {
        let cwd = "C:\\cache\\ok";
        let at = Instant::now();
        remember(cwd, at, Ok(vec![]));
        assert!(cached(cwd, at + CACHE_TTL - Duration::from_secs(1)).is_some());
        assert!(cached(cwd, at + CACHE_TTL).is_none());

        let cwd = "C:\\cache\\bad";
        remember(cwd, at, Err("no".into()));
        assert!(cached(cwd, at + FAILED_RETRY - Duration::from_secs(1)).is_some());
        assert!(cached(cwd, at + FAILED_RETRY).is_none());
        // A miss is a miss, not a second probe's worth of nothing.
        assert!(cached("C:\\cache\\never", at).is_none());
    }

    #[test]
    fn the_gate_hands_out_two_slots_and_then_refuses() {
        let gate = Gate::new(MAX_CONCURRENT);
        let deadline = Instant::now() + Duration::from_millis(50);
        let first = acquire(&gate, deadline).expect("first slot");
        let second = acquire(&gate, deadline).expect("second slot");
        let third = acquire(&gate, deadline).expect_err("third slot");
        assert!(third.contains("Timed out waiting for a free probe slot"));
        drop(first);
        // A released slot is available again without waiting for the deadline.
        let _fourth = acquire(&gate, Instant::now()).expect("released slot");
        drop(second);
    }

    #[test]
    fn an_expired_deadline_refuses_without_a_slot() {
        let gate = Gate::new(0);
        let error = acquire(&gate, Instant::now() - Duration::from_secs(1)).unwrap_err();
        assert!(error.contains("Timed out"));
    }
}
