//! Which pi session a pi tab is having, so a reboot does not take it away.
//!
//! Claude Code answers this question for itself (`agent_session.rs`): every claude
//! process writes `~/.claude/sessions/<pid>.json` naming the conversation it is running.
//! pi writes no such record, and a pi session file carries no pid — with two pi tabs in
//! one folder, nothing on disk says which `~/.pi/agent/sessions/<slug>/*.jsonl` belongs
//! to which tab (`pi_title.rs` reached the same conclusion for the tab's title).
//!
//! So this app's own pi extension answers instead. `pi-title.ts` is loaded into every pi
//! tab this app starts (`-e <data dir>/pi-title.ts`), which means it runs inside exactly
//! one session and knows that session's id. It writes the id down here on every
//! `session_start` — so `/resume`, `/new` and `/fork` inside the tab are followed, and a
//! pi tab that switched conversations is remembered as the one it is actually in — and
//! removes the file on `session_shutdown`.
//!
//! One file per pi PROCESS (`<data dir>/pi-sessions/<pid>.json`), because the pid is the
//! one thing that ties a record back to a tab: `commands.rs::agent_conversations` walks
//! the process table down from the tab's pty and reads the record belonging to whichever
//! descendant has one. There is no image name to match on the way — pi is `node.exe`
//! (measured 2026-11-09) — which is why the record file itself is the identification.
//!
//! # Why `--session-id` and not `--session`
//!
//! Both bring a session back, and only one of them can leave the tab broken
//! (`dist/main.js:288-351`, measured 2026-11-09):
//!
//!   - `--session <id>` resolves an id to a path: exact match in this project, else a
//!     prefix match, else a GLOBAL search that PROMPTS "Fork this session into current
//!     directory?" on stdin, and `process.exit(1)` when nothing matches at all — a tab
//!     that comes back dead, or one that sits waiting for an answer nobody will type.
//!   - `--session-id <id>` opens this project's session with that id, and when there is
//!     none it prints a warning and creates a session with the same id. It never exits
//!     and never prompts, and it keeps the id — so a tab whose session file is gone
//!     (deleted, folder moved) still comes back as a working conversation that can be
//!     resumed by later boots.
//!
//! That last property is why there are no disk checks here, unlike the claude path: a
//! missing transcript there means `--resume` exits, and here it means pi starts a new
//! session — visible, honest, and not a dead terminal.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::chat::ChatSessionSummary;
use crate::paths;

/// The one agent whose sessions this module can name.
pub const AGENT: &str = "pi";

/// The folder inside the app's data directory that the extension writes into.
const RECORD_DIR: &str = "pi-sessions";

/// Longest session id this module will type into a shell.
///
/// pi's own ids are 36 characters (`01a17c10-face-76ed-b4d0-0a0bf6290086`); the cap is
/// here because this string ends up on the user's command line, not because pi accepts
/// anything near it.
const MAX_SESSION_ID_CHARS: usize = 128;

/// How far apart the record's start time and the process's may be before the record is
/// judged to belong to an earlier process that had the same pid.
///
/// The record is written from Node's `process.uptime()`, which is a monotonic clock read
/// a few milliseconds after the process started, against a start time from the kernel —
/// the same clock family, not the same moment. Ten seconds is generous by three orders
/// of magnitude and still refuses a record left behind by a process that is long gone,
/// which is what pid reuse looks like.
const RECORD_START_TOLERANCE_MS: f64 = 10_000.0;

/// Where the pi extension writes, and where this module reads.
pub fn record_dir() -> PathBuf {
    paths::user_data_dir().join(RECORD_DIR)
}

/// The sessions a pi chat can switch to, newest first.
///
/// pi writes one JSONL per conversation under `~/.pi/agent/sessions/<slug>/`.
/// The slug is not documented API, so the folder is scanned and the first line
/// (`{type:"session", cwd}`) is what decides whether a file belongs here.
pub fn sessions(cwd: &str) -> Vec<ChatSessionSummary> {
    sessions_in(&session_root(), cwd)
}

/// Where pi keeps one JSONL per conversation, for every folder it has run in.
fn session_root() -> PathBuf {
    if let Ok(dir) = std::env::var("PI_CODING_AGENT_SESSION_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(dir) = std::env::var("PI_CODING_AGENT_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("sessions");
        }
    }
    PathBuf::from(paths::home_dir())
        .join(".pi")
        .join("agent")
        .join("sessions")
}

fn sessions_in(root: &Path, cwd: &str) -> Vec<ChatSessionSummary> {
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let Ok(dirs) = fs::read_dir(root) else {
        return Vec::new();
    };
    for dir in dirs.flatten() {
        let path = dir.path();
        if !path.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let file = entry.path();
            if file.extension().and_then(|value| value.to_str()) != Some("jsonl") {
                continue;
            }
            let modified = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .unwrap_or(UNIX_EPOCH);
            files.push((modified, file));
        }
    }
    files.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    let mut found = Vec::new();
    for (modified, path) in files {
        if found.len() >= 30 {
            break;
        }
        if let Some(session) = session_at(&path, cwd, modified) {
            found.push(session);
        }
    }
    found
}

fn session_at(path: &Path, cwd: &str, modified: std::time::SystemTime) -> Option<ChatSessionSummary> {
    let file = fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut first = String::new();
    reader.read_line(&mut first).ok()?;
    let head: Value = serde_json::from_str(&first).ok()?;
    let recorded = head.get("cwd").and_then(|value| value.as_str())?;
    if normalize_dir(recorded) != normalize_dir(cwd) {
        return None;
    }
    let id = head
        .get("id")
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .or_else(|| {
            path.file_stem()
                .and_then(|value| value.to_str())
                .and_then(|stem| stem.split_once('_').map(|(_, id)| id.to_string()))
        })?;
    if !is_session_id(&id) {
        return None;
    }
    let title = session_title(&mut reader).unwrap_or_else(|| "Untitled session".to_string());
    let updated_at = modified
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .unwrap_or(0);
    Some(ChatSessionSummary {
        id,
        path: path.to_string_lossy().to_string(),
        title,
        updated_at,
    })
}

/// One conversation's messages, newest last, shaped exactly like `get_messages`.
///
/// A restored chat tab waits for pi to start before anything is on screen, and pi's own
/// boot is ~4 s whatever the session holds (measured 2026-11-16: first answer at 4.2 s
/// with an empty session and 5.0 s with a 900 KB one). The file is the same conversation
/// the RPC will replay, so drawing it first costs milliseconds and buys those seconds.
///
/// The folder is re-checked (`cwd` in the first line) because the slug is not documented
/// API: two sessions with the same id in different folders would otherwise be a coin flip.
pub fn messages(cwd: &str, conversation_id: &str) -> Vec<Value> {
    if !is_session_id(conversation_id) {
        return Vec::new();
    }
    let Some(path) = history_path(&session_root(), cwd, conversation_id) else {
        return Vec::new();
    };
    active_branch(&path)
}

/// Files up to this size are read from start to end; larger sessions (e.g. long
/// pi conversations with many base64 images) tail-read the last `TAIL_HISTORY_BYTES`
/// so restore still renders recent history with bounded memory instead of returning
/// an empty transcript.
const MAX_HISTORY_BYTES: u64 = 32 * 1024 * 1024;

/// Bounded tail window read for sessions larger than `MAX_HISTORY_BYTES`.
/// Matches `chat::read_transcript`'s 16 MB Claude cap: comfortably holds multiple
/// multi-MB image lines plus hundreds of recent turns while keeping restore fast.
const TAIL_HISTORY_BYTES: u64 = 16 * 1024 * 1024;

/// Open a buffered reader over `path`, seeking into the last `tail_bytes` and
/// discarding the partial leading line when the file exceeds `max_bytes`.
fn open_bounded_history_reader(
    path: &Path,
    max_bytes: u64,
    tail_bytes: u64,
) -> Option<BufReader<fs::File>> {
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len > max_bytes {
        let start = len.saturating_sub(tail_bytes);
        if start > 0 {
            file.seek(SeekFrom::Start(start)).ok()?;
            let mut reader = BufReader::new(file);
            let mut discard = Vec::new();
            let _ = reader.read_until(b'\n', &mut discard);
            return Some(reader);
        }
    }
    Some(BufReader::new(file))
}

/// Stream JSONL lines using one reusable byte buffer so invalid UTF-8 bytes or
/// multi-MB lines never require loading the entire file into a single `String`.
fn for_each_jsonl_line(mut reader: BufReader<fs::File>, mut visit: impl FnMut(&str)) {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        let Ok(read) = reader.read_until(b'\n', &mut buf) else {
            break;
        };
        if read == 0 {
            break;
        }
        while matches!(buf.last(), Some(b'\n' | b'\r')) {
            buf.pop();
        }
        if buf.is_empty() {
            continue;
        }
        let line = String::from_utf8_lossy(&buf);
        visit(line.as_ref());
    }
}

fn history_path(root: &Path, cwd: &str, conversation_id: &str) -> Option<PathBuf> {
    let dirs = fs::read_dir(root).ok()?;
    let suffix = format!("_{conversation_id}.jsonl");
    for dir in dirs.flatten() {
        let folder = dir.path();
        if !folder.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let file = entry.path();
            let Some(name) = file.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            if !name.ends_with(&suffix) {
                continue;
            }
            if belongs_to(&file, cwd) {
                return Some(file);
            }
        }
    }
    None
}

fn belongs_to(path: &Path, cwd: &str) -> bool {
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let mut first = String::new();
    BufReader::new(file).read_line(&mut first).ok();
    serde_json::from_str::<Value>(&first)
        .ok()
        .and_then(|head| head.get("cwd").and_then(|value| value.as_str()).map(str::to_string))
        .is_some_and(|recorded| normalize_dir(&recorded) == normalize_dir(cwd))
}

/// The messages pi would replay: the chain from the newest entry back to the session root.
///
/// pi appends a tree — every entry names its `parentId` — so rewind and compaction leave
/// abandoned siblings in the file. `get_messages` returns the live branch; this walks the
/// same chain, which is why a painted transcript matches the one the RPC sends when it
/// arrives. The system preamble is dropped: it is pi's own scaffolding, not the transcript.
fn active_branch(path: &Path) -> Vec<Value> {
    active_branch_with_limit(path, MAX_HISTORY_BYTES, TAIL_HISTORY_BYTES)
}

fn active_branch_with_limit(path: &Path, max_bytes: u64, tail_bytes: u64) -> Vec<Value> {
    let Some(reader) = open_bounded_history_reader(path, max_bytes, tail_bytes) else {
        return Vec::new();
    };
    let mut order: Vec<String> = Vec::new();
    let mut parents: HashMap<String, String> = HashMap::new();
    let mut payload: HashMap<String, Value> = HashMap::new();
    for_each_jsonl_line(reader, |line| {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            return;
        };
        // Every entry joins the tree, message or not: `model_change`, `thinking_level_change`
        // and compaction records sit in the middle of the chain, and a walk that skips them
        // stops at the newest one — the transcript then starts half way down.
        if let (Some(id), Some(parent)) = (
            entry.get("id").and_then(|value| value.as_str()),
            entry.get("parentId").and_then(|value| value.as_str()),
        ) {
            parents.insert(id.to_string(), parent.to_string());
        }
        if entry.get("type").and_then(|value| value.as_str()) != Some("message") {
            return;
        }
        let (Some(id), Some(message)) = (
            entry.get("id").and_then(|value| value.as_str()),
            entry.get("message"),
        ) else {
            return;
        };
        let mut message = message.clone();
        if let (Some(obj), Some(ts)) = (message.as_object_mut(), entry.get("timestamp")) {
            if !obj.contains_key("timestamp") && !obj.contains_key("ts") {
                obj.insert("timestamp".into(), ts.clone());
            }
        }
        payload.insert(id.to_string(), message);
        order.push(id.to_string());
    });
    let mut chain: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut cursor = order.last().cloned();
    while let Some(id) = cursor {
        if !seen.insert(id.clone()) {
            break;
        }
        // A non-message node is a link in the chain, not a row: step through it.
        if let Some(message) = payload.get(&id) {
            if message.get("role").and_then(|value| value.as_str()) != Some("system") {
                chain.push(message.clone());
            }
        }
        cursor = parents.get(&id).cloned();
    }
    chain.reverse();
    chain
}

/// The text of a user message, exactly as the timeline reads it: a string, or the
/// `text` blocks joined with nothing between them. `content_text` flattens
/// whitespace for a title, which would break the row match.
fn prompt_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// One conversation's user prompts, entry id and text, on the active branch.
///
/// `get_entries` over RPC answers with the whole session file: this workspace's own
/// history is 33 MB and takes 6 s to arrive, for 75 prompts. The same chain reads
/// here in milliseconds, which is what lets a chat row carry its entry id before a
/// fork. The newest entry is taken as the leaf — that is what file order means unless
/// the reader rewound inside a terminal. A row that then fails to match stays unbound,
/// and fork falls back to ordered alignment instead of cutting at a guess.
pub fn branch_digest(cwd: &str, conversation_id: &str) -> Value {
    if !is_session_id(conversation_id) {
        return empty_branch();
    }
    let Some(path) = history_path(&session_root(), cwd, conversation_id) else {
        return empty_branch();
    };
    branch_digest_in(&path)
}

fn empty_branch() -> Value {
    serde_json::json!({ "entries": [], "tasks": Value::Null })
}

/// The same chain read from one session file; split out so the walk is testable.
///
/// A `todo` call made from a tool that batches other tools (codemode) leaves a
/// `custom` entry and no tool-result message, so the list is read here, from the
/// newest such entry on the branch, rather than from the transcript.
fn branch_digest_in(path: &Path) -> Value {
    branch_digest_with_limit(path, MAX_HISTORY_BYTES, TAIL_HISTORY_BYTES)
}

fn branch_digest_with_limit(path: &Path, max_bytes: u64, tail_bytes: u64) -> Value {
    let Some(reader) = open_bounded_history_reader(path, max_bytes, tail_bytes) else {
        return empty_branch();
    };
    let mut order: Vec<String> = Vec::new();
    let mut parents: HashMap<String, String> = HashMap::new();
    let mut prompts: HashMap<String, String> = HashMap::new();
    let mut tasks: HashMap<String, Value> = HashMap::new();
    for_each_jsonl_line(reader, |line| {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            return;
        };
        if let Some(parent) = entry.get("parentId").and_then(Value::as_str) {
            parents.insert(id.to_string(), parent.to_string());
        }
        order.push(id.to_string());
        if entry.get("type").and_then(Value::as_str) == Some("custom")
            && entry.get("customType").and_then(Value::as_str) == Some("rpiv-todo-state")
        {
            if let Some(list) = entry
                .get("data")
                .and_then(|data| data.get("tasks"))
                .filter(|list| list.is_array())
            {
                tasks.insert(id.to_string(), list.clone());
            }
        }
        if entry.get("type").and_then(Value::as_str) != Some("message") {
            return;
        }
        let Some(message) = entry.get("message") else {
            return;
        };
        if message.get("role").and_then(Value::as_str) != Some("user") {
            return;
        }
        let prompt = prompt_text(message.get("content"));
        if prompt.is_empty() {
            return;
        }
        prompts.insert(id.to_string(), prompt);
    });
    let mut chain: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut cursor = order.last().cloned();
    while let Some(id) = cursor {
        if !seen.insert(id.clone()) {
            break;
        }
        chain.push(id.clone());
        cursor = parents.get(&id).cloned();
    }
    chain.reverse();
    let entries = chain
        .iter()
        .filter_map(|id| {
            prompts
                .remove(id)
                .map(|prompt| serde_json::json!({ "id": id, "text": prompt }))
        })
        .collect::<Vec<_>>();
    // Newest first: the list pi wrote last is the one a dock should show.
    let tasks = chain
        .iter()
        .rev()
        .find_map(|id| tasks.remove(id))
        .unwrap_or(Value::Null);
    serde_json::json!({ "entries": entries, "tasks": tasks })
}

/// The prompts half of `branch_digest_in`, for the tests that only want those.
#[cfg(test)]
fn branch_user_entries_in(path: &Path) -> Vec<Value> {
    let digest = branch_digest_in(path);
    digest
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn session_title(reader: &mut impl BufRead) -> Option<String> {
    for line in reader.lines().take(600) {
        let Ok(line) = line else { break };
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if value.get("type").and_then(|kind| kind.as_str()) != Some("message") {
            continue;
        }
        let Some(message) = value.get("message") else {
            continue;
        };
        if message.get("role").and_then(|role| role.as_str()) != Some("user") {
            continue;
        }
        let text = content_text(message.get("content")?);
        if !text.is_empty() {
            return Some(text);
        }
    }
    None
}

fn content_text(content: &Value) -> String {
    let raw = mt_host::agent_wire::extract_text_blocks(Some(content), " ");
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut title: String = flat.chars().take(90).collect();
    if flat.chars().count() > 90 {
        title.push('…');
    }
    title
}

fn normalize_dir(path: &str) -> String {
    crate::agent_process::normalize_dir(path)
}

/// The record file for one pi process.
pub fn record_path(dir: &Path, pid: u32) -> PathBuf {
    dir.join(format!("{pid}.json"))
}

/// One pi process's own answer about the session it is in.
pub struct PiSessionRecord {
    pub session_id: String,
}

/// Whether this could be a pi session id at all.
///
/// pi's rule (`assertValidSessionId`): letters, numbers, `.`, `_` and `-`, starting and
/// ending with a letter or number. It is checked here because the id is the one new
/// thing the renderer can name, and it is typed into the user's own shell — a shape that
/// admits nothing a shell would treat as syntax is the whole safety argument.
pub fn is_session_id(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_SESSION_ID_CHARS {
        return false;
    }
    let bytes = value.as_bytes();
    let alnum = |b: u8| b.is_ascii_alphanumeric();
    if !alnum(bytes[0]) || !alnum(bytes[bytes.len() - 1]) {
        return false;
    }
    bytes
        .iter()
        .all(|b| alnum(*b) || matches!(b, b'.' | b'_' | b'-'))
}

/// The record for `pid`, or `None`.
///
/// `process_started_at` is the process's own start time from the process table, and
/// passing it is what makes the answer safe: a pid is reused, and a record still lying
/// around from the process that had this number before must not be read as this one's.
pub fn read_record(
    dir: &Path,
    pid: u32,
    process_started_at: Option<i64>,
) -> Option<PiSessionRecord> {
    if pid == 0 {
        return None;
    }
    let raw = std::fs::read_to_string(record_path(dir, pid)).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    let record = value.as_object()?;

    if let Some(started) = process_started_at {
        let recorded = record.get("startedAt").and_then(Value::as_f64)?;
        if !recorded.is_finite() || (recorded - started as f64).abs() > RECORD_START_TOLERANCE_MS {
            return None;
        }
    }

    let session_id = record.get("sessionId").and_then(Value::as_str)?;
    if !is_session_id(session_id) {
        return None;
    }
    Some(PiSessionRecord {
        session_id: session_id.to_string(),
    })
}

/// Outcome of branching a pi session file before a user entry.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiForkResult {
    pub session_id: String,
    pub path: Option<String>,
    pub has_conversation: bool,
}

fn utc_now_iso() -> (String, String) {
    let now = time::OffsetDateTime::now_utc();
    let iso = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        now.year(),
        now.month() as u8,
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.millisecond()
    );
    let file_stamp = iso.replace([':', '.'], "-");
    (iso, file_stamp)
}

fn fresh_entry_id(used: &mut HashSet<String>, seed: &str, counter: &mut usize) -> String {
    loop {
        let idx = *counter;
        *counter += 1;
        let bytes = seed.as_bytes();
        let mut h: u32 = 0x811c_9dc5 ^ (idx as u32);
        for &b in bytes {
            h ^= b as u32;
            h = h.wrapping_mul(0x0100_0193);
        }
        let candidate = format!("{h:08x}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
}

/// Branch a pi session file just before `entry_id` into `new_session_id`.
///
/// Mirrors pi's `SessionManager.createBranchedSession(entry.parentId)`: walks
/// `parentId` from `entry_id`'s parent to the session root, strips inline
/// `label` entries while re-chaining `parentId` (and `compaction.firstKeptEntryId`),
/// and re-attaches active labels for kept entries at the tail.
///
/// Returns `Ok(None)` when the source file or `entry_id` is not on disk under
/// `session_root()` (so callers can fall back to the live RPC `fork` verb).
/// When the retained prefix contains no `user`/`assistant` messages (for example
/// cutting before the first prompt), no file is written (`has_conversation: false`).
pub fn fork_transcript(
    cwd: &str,
    conversation_id: &str,
    entry_id: &str,
    new_session_id: &str,
) -> Result<Option<PiForkResult>, String> {
    if !is_session_id(conversation_id) || !is_session_id(new_session_id) {
        return Err("invalid pi session id".into());
    }
    if entry_id.trim().is_empty() {
        return Err("entryId cannot be empty".into());
    }
    let Some(source_path) = history_path(&session_root(), cwd, conversation_id) else {
        return Ok(None);
    };
    fork_transcript_in(&source_path, cwd, entry_id, new_session_id)
}

fn fork_transcript_in(
    source_path: &Path,
    cwd: &str,
    entry_id: &str,
    new_session_id: &str,
) -> Result<Option<PiForkResult>, String> {
    let Ok(meta) = fs::metadata(source_path) else {
        return Ok(None);
    };
    if meta.len() > MAX_HISTORY_BYTES {
        return Ok(None);
    }
    let text = fs::read_to_string(source_path).map_err(|e| e.to_string())?;

    let mut header_cwd: Option<String> = None;
    let mut header_version: u64 = 3;
    let mut by_id: HashMap<String, Value> = HashMap::new();
    let mut labels_order: Vec<String> = Vec::new();
    let mut labels_by_id: HashMap<String, (String, String)> = HashMap::new();

    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = entry.get("type").and_then(Value::as_str);
        if kind == Some("session") {
            if header_cwd.is_none() {
                header_cwd = entry
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            if let Some(ver) = entry.get("version").and_then(Value::as_u64) {
                header_version = ver;
            }
            continue;
        }
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        if kind == Some("label") {
            if let Some(target_id) = entry.get("targetId").and_then(Value::as_str) {
                let label_text = entry
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if label_text.is_empty() {
                    labels_by_id.remove(target_id);
                } else {
                    let ts = entry
                        .get("timestamp")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !labels_by_id.contains_key(target_id) {
                        labels_order.push(target_id.to_string());
                    }
                    labels_by_id.insert(target_id.to_string(), (label_text.to_string(), ts));
                }
            }
        }
        by_id.insert(id.to_string(), entry);
    }

    let Some(target_entry) = by_id.get(entry_id) else {
        return Ok(None);
    };
    let target_leaf = target_entry
        .get("parentId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());

    let Some(leaf_id) = target_leaf else {
        return Ok(Some(PiForkResult {
            session_id: new_session_id.to_string(),
            path: None,
            has_conversation: false,
        }));
    };

    let mut raw_path: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut cursor: Option<String> = Some(leaf_id.to_string());
    while let Some(id) = cursor {
        if !seen.insert(id.clone()) {
            break;
        }
        let Some(entry) = by_id.get(&id) else {
            break;
        };
        cursor = entry
            .get("parentId")
            .and_then(Value::as_str)
            .filter(|parent| !parent.is_empty())
            .map(str::to_string);
        raw_path.push(entry.clone());
    }
    raw_path.reverse();

    let mut path_without_labels: Vec<Value> = Vec::new();
    let mut replacement_by_label_id: HashMap<String, String> = HashMap::new();
    let mut pending_label_ids: Vec<String> = Vec::new();
    let mut path_parent_id: Option<String> = None;

    for mut entry in raw_path {
        let entry_type = entry
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let Some(id) = entry.get("id").and_then(Value::as_str).map(str::to_string) else {
            continue;
        };
        if entry_type == "label" {
            pending_label_ids.push(id);
            continue;
        }
        for label_id in pending_label_ids.drain(..) {
            replacement_by_label_id.insert(label_id, id.clone());
        }
        if let Some(obj) = entry.as_object_mut() {
            obj.insert(
                "parentId".into(),
                match &path_parent_id {
                    Some(parent) => Value::String(parent.clone()),
                    None => Value::Null,
                },
            );
            if entry_type == "compaction" {
                if let Some(kept) = obj
                    .get("firstKeptEntryId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                {
                    if kept != id {
                        if let Some(mapped) = replacement_by_label_id.get(&kept) {
                            obj.insert("firstKeptEntryId".into(), Value::String(mapped.clone()));
                        }
                    }
                }
            }
        }
        path_parent_id = Some(id);
        path_without_labels.push(entry);
    }

    let has_conversation = path_without_labels.iter().any(|entry| {
        entry.get("type").and_then(Value::as_str) == Some("message")
            && matches!(
                entry
                    .get("message")
                    .and_then(|msg| msg.get("role"))
                    .and_then(Value::as_str),
                Some("user" | "assistant")
            )
    });
    if !has_conversation {
        return Ok(Some(PiForkResult {
            session_id: new_session_id.to_string(),
            path: None,
            has_conversation: false,
        }));
    }

    let mut path_entry_ids: HashSet<String> = path_without_labels
        .iter()
        .filter_map(|entry| entry.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();
    let (timestamp, file_stamp) = utc_now_iso();
    let mut parent_id = path_without_labels
        .last()
        .and_then(|entry| entry.get("id").and_then(Value::as_str))
        .map(str::to_string);
    let mut label_entries: Vec<Value> = Vec::new();
    let mut id_counter: usize = 0;

    for target_id in labels_order {
        if !path_entry_ids.contains(&target_id) {
            continue;
        }
        let Some((label_text, label_ts)) = labels_by_id.get(&target_id) else {
            continue;
        };
        let label_id = fresh_entry_id(&mut path_entry_ids, new_session_id, &mut id_counter);
        let ts = if label_ts.is_empty() {
            timestamp.clone()
        } else {
            label_ts.clone()
        };
        label_entries.push(serde_json::json!({
            "type": "label",
            "id": label_id,
            "parentId": parent_id,
            "timestamp": ts,
            "targetId": target_id,
            "label": label_text,
        }));
        parent_id = Some(label_id);
    }

    let header = serde_json::json!({
        "type": "session",
        "version": header_version,
        "id": new_session_id,
        "timestamp": timestamp,
        "cwd": header_cwd.unwrap_or_else(|| cwd.to_string()),
        "parentSession": source_path.to_string_lossy().to_string(),
    });

    let session_dir = source_path
        .parent()
        .ok_or_else(|| "pi session has no parent directory".to_string())?;
    let target_path = session_dir.join(format!("{file_stamp}_{new_session_id}.jsonl"));

    let mut lines: Vec<String> = Vec::with_capacity(1 + path_without_labels.len() + label_entries.len());
    lines.push(header.to_string());
    for entry in path_without_labels.into_iter().chain(label_entries) {
        lines.push(entry.to_string());
    }
    let body = format!("{}\n", lines.join("\n"));
    crate::fs_atomic::atomic_write(&target_path, body.as_bytes()).map_err(|e| e.to_string())?;

    Ok(Some(PiForkResult {
        session_id: new_session_id.to_string(),
        path: Some(target_path.to_string_lossy().to_string()),
        has_conversation: true,
    }))
}

/// The line that brings a pi tab back into its session, or `None`.
///
/// `None` for every other agent — the flag is pi's — and for an id that is not shaped
/// like one, because this string is typed into the user's shell. The two compose into
/// `pi -e "<extension>" --session-id <id>` at the call site (`pi_title::with_extension`
/// puts the extension flag after the agent name), which is exactly how a fresh pi tab
/// starts, plus the one flag.
pub fn resume_command(agent: &str, session_id: &str) -> Option<String> {
    if agent != AGENT || !is_session_id(session_id) {
        return None;
    }
    Some(format!("{agent} --session-id {session_id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID_A: &str = "01a17c10-face-76ed-b4d0-0a0bf6290086";

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mt-pisession-test-{}-{name}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_record(dir: &Path, pid: u32, json: &str) {
        std::fs::write(record_path(dir, pid), json).unwrap();
    }

    #[test]
    fn a_pi_shaped_id_is_accepted() {
        assert!(is_session_id(ID_A));
        assert!(is_session_id("a"));
        assert!(is_session_id("mt-2_a.b"));
    }

    #[test]
    fn anything_that_could_not_be_a_pi_id_is_refused() {
        for bad in [
            "",
            "-leading-dash",
            "trailing-dot.",
            "semi;colon",
            "space in it",
            "quote\"",
            "séance",
            "../../etc/passwd",
            &"x".repeat(MAX_SESSION_ID_CHARS + 1),
        ] {
            assert!(!is_session_id(bad), "{bad}");
        }
    }

    #[test]
    fn a_record_names_the_session_of_that_process() {
        let dir = tmp("names");
        write_record(
            &dir,
            4242,
            &format!(r#"{{"sessionId":"{ID_A}","cwd":"G:\\work","startedAt":1000}}"#),
        );
        let record = read_record(&dir, 4242, Some(1000)).unwrap();
        assert_eq!(record.session_id, ID_A);
    }

    #[test]
    fn the_extension_may_write_a_start_time_a_little_off_the_kernel_s() {
        let dir = tmp("drift");
        write_record(
            &dir,
            4242,
            &format!(r#"{{"sessionId":"{ID_A}","startedAt":5000}}"#),
        );
        // Four seconds apart is the same process, written down by two clocks.
        assert!(read_record(&dir, 4242, Some(1000)).is_some());
    }

    #[test]
    fn a_record_left_by_an_earlier_process_with_this_pid_is_refused() {
        let dir = tmp("reused");
        write_record(
            &dir,
            4242,
            &format!(r#"{{"sessionId":"{ID_A}","startedAt":1000}}"#),
        );
        // A record from minutes ago under the same number is somebody else's.
        assert!(read_record(&dir, 4242, Some(120_000)).is_none());
    }

    #[test]
    fn a_record_with_no_start_time_cannot_be_trusted_against_a_process() {
        let dir = tmp("nostart");
        write_record(&dir, 4242, &format!(r#"{{"sessionId":"{ID_A}"}}"#));
        assert!(read_record(&dir, 4242, Some(1000)).is_none());
        // …but reading it without one is still allowed, which is what a test or a
        // debugger wants.
        assert!(read_record(&dir, 4242, None).is_some());
    }

    #[test]
    fn rubbish_is_no_answer_rather_than_an_error() {
        let dir = tmp("rubbish");
        assert!(read_record(&dir, 4242, None).is_none());
        write_record(&dir, 4242, "not json");
        assert!(read_record(&dir, 4242, None).is_none());
        write_record(&dir, 4242, r#"{"startedAt":1000}"#);
        assert!(read_record(&dir, 4242, Some(1000)).is_none());
        write_record(&dir, 4242, r#"{"sessionId":"bad id","startedAt":1000}"#);
        assert!(read_record(&dir, 4242, Some(1000)).is_none());
        // Pid 0 is the process table's "no such process", never a record.
        assert!(read_record(&dir, 0, None).is_none());
    }

    #[test]
    fn the_record_is_one_file_per_process_under_the_apps_own_folder() {
        let dir = record_dir();
        assert_eq!(
            record_path(&dir, 99),
            dir.join("99.json"),
            "the extension writes <data dir>/pi-sessions/<pid>.json"
        );
        assert!(dir.ends_with("pi-sessions"));
    }

    // ---- the resume line ------------------------------------------------

    #[test]
    fn a_pi_session_gets_one_resume_line() {
        assert_eq!(
            resume_command("pi", ID_A).as_deref(),
            Some("pi --session-id 01a17c10-face-76ed-b4d0-0a0bf6290086")
        );
    }

    #[test]
    fn no_other_agent_is_handed_this_flag() {
        assert!(resume_command("claude", ID_A).is_none());
        assert!(resume_command("codex", ID_A).is_none());
        assert!(resume_command("", ID_A).is_none());
    }

    #[test]
    fn an_id_that_is_not_shaped_like_one_never_reaches_a_shell() {
        assert!(resume_command("pi", "01a17c10 & calc").is_none());
        assert!(resume_command("pi", "$(rm -rf /)").is_none());
        assert!(resume_command("pi", "").is_none());
    }

    #[test]
    fn resume_lists_this_folder_and_titles_the_first_user_message() {
        let root = tmp("resume");
        let slug = root.join("--G--App--");
        fs::create_dir_all(&slug).unwrap();
        let first = serde_json::json!({
            "type": "session",
            "id": ID_A,
            "cwd": "G:/App",
            "timestamp": "2026-11-13T10:00:00.000Z"
        });
        let message = serde_json::json!({
            "type": "message",
            "message": {
                "role": "user",
                "content": [{ "type": "text", "text": "Fix the **parser**\nplease" }]
            }
        });
        fs::write(
            slug.join(format!("2026-11-13T10-00-00-000Z_{ID_A}.jsonl")),
            format!("{first}\n{message}\n"),
        )
        .unwrap();

        let other = serde_json::json!({
            "type": "session",
            "id": "01a17c10-face-76ed-b4d0-0a0bf6290087",
            "cwd": "G:/Other"
        });
        fs::write(
            slug.join("2026-11-13T11-00-00-000Z_01a17c10-face-76ed-b4d0-0a0bf6290087.jsonl"),
            format!("{other}\n"),
        )
        .unwrap();

        let found = sessions_in(&root, "G:\\App");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, ID_A);
        assert_eq!(found[0].title, "Fix the **parser** please");
        assert!(found[0].path.ends_with(&format!("{ID_A}.jsonl")));

        fs::remove_dir_all(root).ok();
    }

    /// One session-file line, the way pi writes it: the message plus the tree links
    /// that decide whether it is still on the live branch.
    fn entry(id: &str, parent: &str, role: &str, text: &str) -> String {
        let mut value = serde_json::json!({
            "type": "message",
            "id": id,
            "message": { "role": role, "content": [{ "type": "text", "text": text }] }
        });
        if !parent.is_empty() {
            value["parentId"] = Value::String(parent.to_string());
        }
        value.to_string()
    }

    fn texts(messages: &[Value]) -> Vec<String> {
        messages
            .iter()
            .map(|message| {
                message["content"][0]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn the_painted_transcript_is_the_branch_pi_would_replay() {
        let dir = tmp("branch");
        let file = dir.join(format!("2026-11-16T06-52-04-251Z_{ID_A}.jsonl"));
        let lines = [
            serde_json::json!({ "type": "session", "id": ID_A, "cwd": "G:\\App" }).to_string(),
            // pi's own scaffolding: real, parented, and not part of the transcript.
            entry("s1", "", "system", "you are pi"),
            entry("u1", "s1", "user", "first"),
            // A rewind left this answer behind: it is in the file, not in the branch.
            entry("a1", "u1", "assistant", "abandoned"),
            entry("a2", "u1", "assistant", "kept"),
            entry("u2", "a2", "user", "second"),
        ];
        fs::write(&file, lines.join("\n")).unwrap();

        let painted = active_branch(&file);

        assert_eq!(texts(&painted), ["first", "kept", "second"]);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn painted_branch_keeps_entry_timestamps() {
        let dir = tmp("branch-timestamps");
        let file = dir.join(format!("2026-11-16T06-52-04-251Z_{ID_A}.jsonl"));
        let lines = [
            r#"{"type":"message","id":"u1","parentId":null,"timestamp":"2026-11-16T06:52:04.251Z","message":{"role":"user","content":"first"}}"#,
            r#"{"type":"message","id":"a1","parentId":"u1","timestamp":"2026-11-16T06:52:06.751Z","message":{"role":"assistant","content":[{"type":"text","text":"ok"}],"durationMs":2500}}"#,
        ];
        fs::write(&file, lines.join("\n")).unwrap();
        let painted = active_branch(&file);
        assert_eq!(painted.len(), 2);
        assert_eq!(painted[0]["timestamp"], "2026-11-16T06:52:04.251Z");
        assert_eq!(painted[1]["timestamp"], "2026-11-16T06:52:06.751Z");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_conversation_is_only_found_in_its_own_folder() {
        let root = tmp("history-path");
        let mine = root.join("--G--App--");
        let other = root.join("--G--Elsewhere--");
        fs::create_dir_all(&mine).unwrap();
        fs::create_dir_all(&other).unwrap();
        let head = |cwd: &str| serde_json::json!({ "type": "session", "id": ID_A, "cwd": cwd }).to_string();
        fs::write(
            other.join(format!("2026-11-16T06-00-00-000Z_{ID_A}.jsonl")),
            format!("{}\n{}\n", head("G:/Elsewhere"), entry("u1", "", "user", "wrong")),
        )
        .unwrap();
        fs::write(
            mine.join(format!("2026-11-16T07-00-00-000Z_{ID_A}.jsonl")),
            format!("{}\n{}\n", head("G:\\App"), entry("u1", "", "user", "right")),
        )
        .unwrap();

        let found = history_path(&root, "G:\\App", ID_A).expect("the folder's own file");

        assert!(found.starts_with(&mine));
        assert_eq!(texts(&active_branch(&found)), ["right"]);
        // An id that could not be a session id never reaches the filesystem at all.
        assert!(messages("G:\\App", "../../etc/passwd").is_empty());
        fs::remove_dir_all(root).ok();
    }

    fn session_file(dir: &Path, lines: &[&str]) -> PathBuf {
        let file = dir.join("session.jsonl");
        std::fs::write(&file, lines.join("\n")).unwrap();
        file
    }

    #[test]
    fn prompts_are_walked_from_the_leaf_in_order() {
        let dir = tmp("prompts-order");
        let file = session_file(
            &dir,
            &[
                r#"{"type":"message","id":"u1","parentId":null,"message":{"role":"user","content":"first"}}"#,
                r#"{"type":"message","id":"a1","parentId":"u1","message":{"role":"assistant","content":[{"type":"text","text":"ok"}]}}"#,
                // An abandoned branch keeps its entry in the file; the walk from the
                // newest entry must not pick it up.
                r#"{"type":"message","id":"old","parentId":"a1","message":{"role":"user","content":"abandoned"}}"#,
                r#"{"type":"message","id":"u2","parentId":"a1","message":{"role":"user","content":[{"type":"text","text":"second"},{"type":"image","data":"x"}]}}"#,
            ],
        );
        let users = branch_user_entries_in(&file);
        assert_eq!(users.len(), 2, "the abandoned branch is not on the chain");
        assert_eq!(users[0]["id"], "u1");
        assert_eq!(users[1]["id"], "u2");
        assert_eq!(users[1]["text"], "second");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_prompt_without_text_is_not_a_fork_point() {
        let dir = tmp("prompts-image");
        let file = session_file(
            &dir,
            &[
                r#"{"type":"message","id":"i1","parentId":null,"message":{"role":"user","content":[{"type":"image","data":"x"}]}}"#,
                r#"{"type":"message","id":"u1","parentId":"i1","message":{"role":"user","content":[{"type":"text","text":"look"},{"type":"text","text":" here"}]}}"#,
            ],
        );
        let users = branch_user_entries_in(&file);
        assert_eq!(users.len(), 1, "an image-only prompt has no fork story");
        assert_eq!(users[0]["id"], "u1");
        assert_eq!(users[0]["text"], "look here");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_task_list_pi_keeps_as_an_entry_reaches_the_digest() {
        let dir = tmp("digest-tasks");
        let file = session_file(
            &dir,
            &[
                r#"{"type":"message","id":"u1","parentId":null,"message":{"role":"user","content":"first"}}"#,
                // Written by a `todo` call made from a batching tool: there is no
                // tool-result message anywhere in the file, only this entry.
                r#"{"type":"custom","id":"c1","parentId":"u1","customType":"rpiv-todo-state","data":{"action":"update","tasks":[{"id":1,"subject":"one","status":"completed"}]}}"#,
                r#"{"type":"custom","id":"c2","parentId":"c1","customType":"rpiv-todo-state","data":{"action":"update","tasks":[{"id":1,"subject":"one","status":"completed"},{"id":2,"subject":"two","status":"in_progress"}]}}"#,
                r#"{"type":"message","id":"a1","parentId":"c2","message":{"role":"assistant","content":[{"type":"text","text":"ok"}]}}"#,
            ],
        );

        let digest = branch_digest_in(&file);

        assert_eq!(digest["entries"][0]["id"], "u1");
        // The newest entry on the chain wins, and it is the one with two tasks.
        assert_eq!(digest["tasks"][1]["subject"], "two");
        assert_eq!(digest["tasks"].as_array().unwrap().len(), 2);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_branch_without_the_list_reports_none() {
        let dir = tmp("digest-no-tasks");
        let file = session_file(
            &dir,
            &[r#"{"type":"message","id":"u1","parentId":null,"message":{"role":"user","content":"first"}}"#],
        );
        let digest = branch_digest_in(&file);
        assert_eq!(digest["tasks"], serde_json::Value::Null);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cyclic_parent_id_does_not_hang_active_branch() {
        let dir = tmp("active-cycle");
        let file = session_file(
            &dir,
            &[
                r#"{"type":"message","id":"u1","parentId":"a1","message":{"role":"user","content":"first"}}"#,
                r#"{"type":"message","id":"a1","parentId":"u1","message":{"role":"assistant","content":[{"type":"text","text":"reply"}]}}"#,
            ],
        );
        let branch = active_branch(&file);
        assert_eq!(branch.len(), 2);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn fork_transcript_cuts_before_target_and_rechains_labels() {
        let dir = tmp("fork-transcript");
        let source_id = "01a17c10-face-76ed-b4d0-0a0bf6290001";
        let copy_id = "01a17c10-face-76ed-b4d0-0a0bf6290002";
        let file = session_file(
            &dir,
            &[
                &format!(
                    r#"{{"type":"session","version":3,"id":"{source_id}","timestamp":"2026-12-01T00:00:00.000Z","cwd":"G:\\App"}}"#
                ),
                r#"{"type":"model_change","id":"m1","parentId":null,"provider":"p","modelId":"m"}"#,
                r#"{"type":"message","id":"u1","parentId":"m1","message":{"role":"user","content":"first"}}"#,
                r#"{"type":"label","id":"l1","parentId":"u1","timestamp":"2026-12-01T00:00:01.000Z","targetId":"u1","label":"start"}"#,
                r#"{"type":"message","id":"a1","parentId":"l1","message":{"role":"assistant","content":[{"type":"text","text":"reply1"}]}}"#,
                r#"{"type":"message","id":"u2","parentId":"a1","message":{"role":"user","content":"second"}}"#,
                r#"{"type":"message","id":"a2","parentId":"u2","message":{"role":"assistant","content":[{"type":"text","text":"reply2"}]}}"#,
            ],
        );

        let result = fork_transcript_in(&file, "G:\\App", "u2", copy_id)
            .expect("ok")
            .expect("found");
        assert!(result.has_conversation);
        assert_eq!(result.session_id, copy_id);
        let forked_path = PathBuf::from(result.path.expect("file written"));
        assert!(forked_path.is_file());

        let lines: Vec<Value> = fs::read_to_string(&forked_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["type"], "session");
        assert_eq!(lines[0]["id"], copy_id);
        assert_eq!(lines[0]["parentSession"], file.to_string_lossy().as_ref());
        // Kept path: m1 -> u1 -> a1 (with l1 stripped and re-attached at the tail).
        assert_eq!(lines[1]["id"], "m1");
        assert_eq!(lines[2]["id"], "u1");
        assert_eq!(lines[3]["id"], "a1");
        assert_eq!(lines[3]["parentId"], "u1");
        assert_eq!(lines[4]["type"], "label");
        assert_eq!(lines[4]["targetId"], "u1");
        assert_eq!(lines[4]["parentId"], "a1");
        assert_eq!(lines.len(), 5);
        assert_eq!(active_branch(&forked_path).len(), 2);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn fork_transcript_before_first_prompt_reports_empty_conversation() {
        let dir = tmp("fork-first");
        let source_id = "01a17c10-face-76ed-b4d0-0a0bf6290003";
        let copy_id = "01a17c10-face-76ed-b4d0-0a0bf6290004";
        let file = session_file(
            &dir,
            &[
                &format!(
                    r#"{{"type":"session","version":3,"id":"{source_id}","timestamp":"2026-12-01T00:00:00.000Z","cwd":"G:\\App"}}"#
                ),
                r#"{"type":"model_change","id":"m1","parentId":null,"provider":"p","modelId":"m"}"#,
                r#"{"type":"message","id":"u1","parentId":"m1","message":{"role":"user","content":"first"}}"#,
                r#"{"type":"message","id":"a1","parentId":"u1","message":{"role":"assistant","content":[{"type":"text","text":"reply1"}]}}"#,
            ],
        );

        let result = fork_transcript_in(&file, "G:\\App", "u1", copy_id)
            .expect("ok")
            .expect("found");
        assert!(!result.has_conversation);
        assert!(result.path.is_none());
        assert_eq!(
            fork_transcript_in(&file, "G:\\App", "missing", copy_id).expect("ok"),
            None
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn oversized_session_tail_reads_recent_active_branch_and_skips_abandoned_siblings() {
        let dir = tmp("oversized-tail");
        let pad = "x".repeat(600);
        let lines = vec![
            format!(
                r#"{{"type":"message","id":"u0","parentId":null,"message":{{"role":"user","content":"old-{pad}"}}}}"#
            ),
            format!(
                r#"{{"type":"message","id":"a0","parentId":"u0","message":{{"role":"assistant","content":[{{"type":"text","text":"old-reply-{pad}"}}]}}}}"#
            ),
            r#"{"type":"model_change","id":"m1","parentId":"a0","provider":"p","modelId":"m"}"#
                .to_string(),
            r#"{"type":"message","id":"u1","parentId":"m1","message":{"role":"user","content":"recent-1"}}"#
                .to_string(),
            r#"{"type":"message","id":"a1_dead","parentId":"u1","message":{"role":"assistant","content":[{"type":"text","text":"abandoned"}]}}"#
                .to_string(),
            r#"{"type":"message","id":"a1","parentId":"u1","message":{"role":"assistant","content":[{"type":"text","text":"recent-reply-1"}]}}"#
                .to_string(),
            r#"{"type":"custom","id":"t1","parentId":"a1","customType":"rpiv-todo-state","data":{"tasks":[{"id":"1","subject":"keep me","status":"in_progress"}]}}"#
                .to_string(),
            r#"{"type":"message","id":"u2","parentId":"t1","message":{"role":"user","content":"recent-2"}}"#
                .to_string(),
            r#"{"type":"message","id":"a2","parentId":"u2","message":{"role":"assistant","content":[{"type":"text","text":"recent-reply-2"}]}}"#
                .to_string(),
        ];
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let file = session_file(&dir, &refs);
        let size = fs::metadata(&file).unwrap().len();
        assert!(size > 1200);

        // Force tail-read window to slice into the middle of the older padded lines.
        let branch = active_branch_with_limit(&file, 1000, 950);
        let texts: Vec<String> = branch
            .iter()
            .map(|m| prompt_text(m.get("content")))
            .collect();
        assert!(
            texts.contains(&"recent-1".to_string())
                && texts.contains(&"recent-reply-1".to_string())
                && texts.contains(&"recent-2".to_string())
                && texts.contains(&"recent-reply-2".to_string()),
            "recent branch should survive tail-read: {texts:?}"
        );
        assert!(
            !texts.iter().any(|t| t == "abandoned"),
            "abandoned sibling inside tail window must stay excluded"
        );
        assert!(
            !texts.iter().any(|t| t.starts_with("old-")),
            "lines before the tail window should not be read"
        );

        let digest = branch_digest_with_limit(&file, 1000, 950);
        let entry_ids: Vec<&str> = digest["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["id"].as_str())
            .collect();
        assert!(entry_ids.contains(&"u1") && entry_ids.contains(&"u2"));
        assert_eq!(digest["tasks"][0]["subject"], "keep me");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn oversized_session_with_large_base64_payloads_returns_recent_history() {
        let dir = tmp("oversized-b64");
        // Synthetic ~2.4 MB file with base64-like image blocks, tested against a 1 MB limit.
        let blob = "QUFB".repeat(65_000); // ~260 KB each
        let mut lines = Vec::new();
        let mut prev = String::new();
        for i in 0..10 {
            let uid = format!("u{i}");
            let aid = format!("a{i}");
            let parent = if prev.is_empty() {
                "null".to_string()
            } else {
                format!(r#""{prev}""#)
            };
            lines.push(format!(
                r#"{{"type":"message","id":"{uid}","parentId":{parent},"message":{{"role":"user","content":[{{"type":"text","text":"turn-{i}"}},{{"type":"image","data":"{blob}","mimeType":"image/png"}}]}}}}"#
            ));
            lines.push(format!(
                r#"{{"type":"message","id":"{aid}","parentId":"{uid}","message":{{"role":"assistant","content":[{{"type":"text","text":"answer-{i}"}}]}}}}"#
            ));
            prev = aid;
        }
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let file = session_file(&dir, &refs);
        let size = fs::metadata(&file).unwrap().len();
        assert!(size > 2_000_000, "fixture should exceed 2 MB, got {size}");

        let branch = active_branch_with_limit(&file, 1_000_000, 900_000);
        assert!(!branch.is_empty(), "oversized pi session must not return empty history");
        let last_text = prompt_text(branch.last().unwrap().get("content"));
        assert_eq!(last_text, "answer-9");
        assert!(
            branch.len() >= 4 && branch.len() < 20,
            "should return recent bounded window, got {} messages",
            branch.len()
        );

        fs::remove_dir_all(&dir).ok();
    }
}
