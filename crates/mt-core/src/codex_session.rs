//! Codex's own record of its threads — what the chat view's `/resume` lists, what a
//! restored tab is brought back into, and which thread a live `codex` tab is having.
//!
//! Codex writes one rollout per thread at
//! `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<local start time>-<thread id>.jsonl`. Its
//! first line is a `session_meta` record — the thread's id, working directory, start
//! instant and the client that started it — and every later line is one event with a
//! `timestamp` of its own. The names Codex gives threads live apart, in
//! `$CODEX_HOME/session_index.jsonl`. Both are only ever read here: they are Codex's
//! files, and a write from this side would race the writer that owns them.
//!
//! Every id is checked with `is_agent_session_id` before it reaches a path or a command
//! line. Codex's thread ids are UUIDv7 — the same `8-4-4-4-12` hex shape as Claude's — so
//! one check serves both agents, and a malformed id can neither walk out of the sessions
//! directory nor smuggle an argument into `codex resume`.
//!
//! Two measured facts shape the reads below:
//!
//!   - **A rollout's mtime is its creation time.** Codex appends without moving it: a
//!     20 MB rollout written for 79 minutes still reported the mtime of its first line.
//!     When a thread was last used is therefore read from its last record's `timestamp`,
//!     with the mtime only as a floor.
//!   - **Old rollouts are compressed** to `.jsonl.zst` (140 of 143 on the machine this
//!     was measured on). Only Codex can read those back, so nothing here lists or shows
//!     them — but `codex resume` can still continue one, which is the one place they
//!     count (see [`resume_command`]).

use std::collections::HashMap;
use std::fs::{File, Metadata};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::agent_process::normalize_dir;
use crate::agent_session::is_agent_session_id;
use crate::chat::{self, ChatSessionSummary};

/// How many rollouts one scan looks at. A heavy user writes thousands, and the first
/// line alone is ~25 KB (it carries Codex's whole base prompt), so a scan stops at the
/// newest few hundred rather than reading the archive.
const MAX_SCANNED: usize = 500;

/// How many rows `/resume` may offer: a "recent conversations" picker, not an archive.
const MAX_LISTED: usize = 50;

/// The longest first line this reads. Measured at 20–25 KB, almost all of it the base
/// instructions; a line past this is not a header this module knows how to read.
const MAX_META_LINE: u64 = 1024 * 1024;

/// Bounds on the title scan, the same ones Claude's uses: the prompt is always near the
/// top, and a row of the picker has no room for more.
const TITLE_LINES: usize = 600;
const TITLE_CHARS: usize = 90;

/// How far back from the end of a rollout the last record is looked for.
const TAIL_BYTES: u64 = 64 * 1024;

/// How much earlier than its process a thread may claim to have started. The process
/// start comes from the kernel and the thread's from Codex's own clock reading, so the
/// two can disagree by a little; a real thread starts seconds after its process.
const START_SLACK_MS: i64 = 10_000;

/// Prompts Codex writes into a user turn itself: the workspace's instructions, the
/// environment it reports, the plugins it suggests. None of them is what the user asked.
const PREAMBLES: [&str; 6] = [
    "<environment_context",
    "<user_instructions",
    "<recommended_plugins",
    "<INSTRUCTIONS",
    "<developer_instructions",
    "# AGENTS.md instructions",
];

/// Where Codex keeps its state: `$CODEX_HOME`, or `~/.codex` when that is unset.
///
/// The same rule the CLI applies, so a user who moved Codex's home moves these reads with
/// it; reading `~/.codex` regardless would list a stale or empty archive.
pub fn codex_home(home: &str) -> PathBuf {
    codex_home_from(std::env::var("CODEX_HOME").ok().as_deref(), home)
}

/// [`codex_home`] with the environment as an argument, so the rule can be tested without
/// changing a variable every other test in the process would see.
fn codex_home_from(configured: Option<&str>, home: &str) -> PathBuf {
    match configured {
        // Blank counts as unset, as it does for Codex: `CODEX_HOME=` would otherwise
        // resolve to the app's own working directory.
        Some(dir) if !dir.trim().is_empty() => PathBuf::from(dir),
        _ => Path::new(home).join(".codex"),
    }
}

/// The all-digit subdirectories of `dir`, largest number first.
///
/// `sessions/` is laid out `YYYY/MM/DD`, so walking the three levels this way visits the
/// days newest first. A name that is not digits is not part of that layout.
fn numbered_dirs_desc(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            if !name.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            Some((name.parse().ok()?, entry.path()))
        })
        .collect();
    found.sort_by_key(|(number, _)| std::cmp::Reverse(*number));
    found.into_iter().map(|(_, path)| path).collect()
}

/// The rollouts of one day whose file name passes `accept`, newest first.
///
/// The name starts with the thread's local start time, zero-padded, so sorting the names
/// sorts the threads — nothing has to be opened to order them.
fn rollouts_of_day(day: &Path, accept: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(day) else {
        return Vec::new();
    };
    let mut found: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            (name.starts_with("rollout-") && accept(&name)).then(|| (name, entry.path()))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, path)| path).collect()
}

/// Every rollout whose file name passes `accept`, newest first and one day at a time —
/// so a caller that stops early never lists the directories of older days.
fn rollouts_newest_first<F>(codex_home: &Path, accept: F) -> impl Iterator<Item = PathBuf>
where
    F: Fn(&str) -> bool,
{
    numbered_dirs_desc(&codex_home.join("sessions"))
        .into_iter()
        .flat_map(|year| numbered_dirs_desc(&year))
        .flat_map(|month| numbered_dirs_desc(&month))
        .flat_map(move |day| rollouts_of_day(&day, &accept))
}

/// The rollouts this module can read, newest first.
fn readable_rollouts(codex_home: &Path) -> impl Iterator<Item = PathBuf> {
    rollouts_newest_first(codex_home, |name| name.ends_with(".jsonl"))
}

/// Thread `session_id`'s rollout, if this machine has one.
///
/// Searched rather than computed: the directory is named after the thread's start date in
/// local time, which the id — a UUID's milliseconds since the epoch — does not give
/// without knowing the timezone it was written in.
fn find_rollout(codex_home: &Path, session_id: &str, compressed_too: bool) -> Option<PathBuf> {
    if !is_agent_session_id(session_id) {
        return None;
    }
    let plain = format!("-{}.jsonl", session_id.to_ascii_lowercase());
    let compressed = format!("{plain}.zst");
    rollouts_newest_first(codex_home, move |name| {
        let name = name.to_ascii_lowercase();
        name.ends_with(&plain) || (compressed_too && name.ends_with(&compressed))
    })
    .next()
}

/// The rollout of thread `session_id` that this module can read.
pub fn transcript_path_for(codex_home: &Path, session_id: &str) -> Option<PathBuf> {
    find_rollout(codex_home, session_id, false)
}

/// What a rollout's first line says about its thread.
struct RolloutMeta {
    id: String,
    cwd: String,
    /// When Codex started the thread, by its own clock.
    started_ms: Option<i64>,
    /// Whether the interactive CLI started it. Codex records the client in `source`: the
    /// TUI writes `"cli"`, and every app-server client — this app's chat view, Codex
    /// Desktop, third-party hosts — writes `"vscode"`. Every one of the 143 rollouts on
    /// the machine this was measured on carried one of the two.
    from_cli: bool,
}

fn read_meta(path: &Path) -> Option<RolloutMeta> {
    let mut line = Vec::new();
    BufReader::new(File::open(path).ok()?.take(MAX_META_LINE))
        .read_until(b'\n', &mut line)
        .ok()?;
    let record: Value = serde_json::from_slice(&line).ok()?;
    if record.get("type").and_then(Value::as_str) != Some("session_meta") {
        return None;
    }
    let payload = record.get("payload")?;
    let id = payload
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| is_agent_session_id(id))
        .map(str::to_string)
        .or_else(|| id_from_file_name(path))?;
    Some(RolloutMeta {
        id,
        cwd: payload.get("cwd").and_then(Value::as_str)?.to_string(),
        started_ms: payload
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_ms),
        from_cli: payload.get("source").and_then(Value::as_str) == Some("cli"),
    })
}

/// The thread id a rollout's file name ends in.
fn id_from_file_name(path: &Path) -> Option<String> {
    let stem = path.file_name()?.to_str()?.strip_suffix(".jsonl")?;
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    is_agent_session_id(id).then(|| id.to_string())
}

/// Milliseconds since the epoch of an RFC 3339 timestamp, as Codex writes them.
fn parse_ms(text: &str) -> Option<i64> {
    let at = time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339).ok()?;
    i64::try_from(at.unix_timestamp_nanos() / 1_000_000).ok()
}

fn modified_ms(meta: &Metadata) -> Option<i64> {
    let since = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

fn file_modified_ms(path: &Path) -> Option<i64> {
    std::fs::metadata(path).ok().as_ref().and_then(modified_ms)
}

/// When a thread was last used: the `timestamp` of its last record.
///
/// Read from a bounded tail, because the records are appended in order and the newest is
/// the last whole line — a 20 MB rollout costs one seek. A tail that holds nothing but
/// the end of one enormous record answers `None`, and the caller keeps the file's own
/// times.
fn last_record_ms(path: &Path) -> Option<i64> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES))).ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut bytes).ok()?;
    String::from_utf8_lossy(&bytes)
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|record| {
            record
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(parse_ms)
        })
}

/// The names Codex gave its threads, by lowercased id.
///
/// The index is append-only — a rename adds a line rather than editing one — so a later
/// line for the same id wins.
fn thread_names(codex_home: &Path) -> HashMap<String, String> {
    let Ok(text) = std::fs::read_to_string(codex_home.join("session_index.jsonl")) else {
        return HashMap::new();
    };
    let mut names = HashMap::new();
    for line in text.lines() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let (Some(id), Some(name)) = (
            record.get("id").and_then(Value::as_str),
            record.get("thread_name").and_then(Value::as_str),
        ) else {
            continue;
        };
        names.insert(id.to_ascii_lowercase(), name.to_string());
    }
    names
}

/// `text` as one row of the picker: whitespace flattened, long text clipped, blank
/// refused.
fn one_row(text: &str) -> Option<String> {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return None;
    }
    let mut row: String = flat.chars().take(TITLE_CHARS).collect();
    if flat.chars().count() > TITLE_CHARS {
        row.push('…');
    }
    Some(row)
}

/// The first thing the user asked a thread, as one row of the picker.
///
/// Read from Codex's events rather than from the model's input: an `item_completed`
/// carrying a `UserMessage` (or the `user_message` event of older CLIs) is the prompt as
/// typed, while the user turns of the input itself also carry the preambles Codex adds.
fn first_prompt(path: &Path) -> Option<String> {
    for line in BufReader::new(File::open(path).ok()?).lines().take(TITLE_LINES) {
        let Ok(line) = line else { break };
        let Ok(record) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if record.get("type").and_then(Value::as_str) != Some("event_msg") {
            continue;
        }
        let Some(payload) = record.get("payload") else {
            continue;
        };
        let text = match payload.get("type").and_then(Value::as_str) {
            Some("user_message") => payload
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            Some("item_completed") => match payload.get("item") {
                Some(item) if item.get("type").and_then(Value::as_str) == Some("UserMessage") => {
                    user_message_text(item)
                }
                _ => continue,
            },
            _ => continue,
        };
        let text = text.trim();
        if PREAMBLES.iter().any(|preamble| text.starts_with(preamble)) {
            continue;
        }
        if let Some(row) = one_row(text) {
            return Some(row);
        }
    }
    None
}

/// The text of a `UserMessage` item; an image attached to a prompt contributes nothing.
fn user_message_text(item: &Value) -> String {
    let Some(content) = item.get("content").and_then(Value::as_array) else {
        return String::new();
    };
    content
        .iter()
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The Codex threads this folder can `/resume`, last used first.
///
/// Every thread Codex recorded here is offered, whichever client started it: the chat
/// view's app-server can resume any of them, and a thread begun in a plain terminal is
/// the same file.
pub fn codex_sessions(codex_home: &Path, cwd: &str) -> Vec<ChatSessionSummary> {
    let wanted = normalize_dir(cwd);
    let names = thread_names(codex_home);
    let mut found: Vec<ChatSessionSummary> = Vec::new();
    for path in readable_rollouts(codex_home).take(MAX_SCANNED) {
        let Some(meta) = read_meta(&path) else {
            continue;
        };
        if normalize_dir(&meta.cwd) != wanted {
            continue;
        }
        let title = names
            .get(&meta.id.to_ascii_lowercase())
            .and_then(|name| one_row(name))
            .or_else(|| first_prompt(&path))
            .unwrap_or_else(|| meta.id[..8].to_string());
        // The mtime is a floor rather than the answer: see the module note on why it
        // never moves past a thread's first write.
        let updated_at = [meta.started_ms, file_modified_ms(&path), last_record_ms(&path)]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(0);
        found.push(ChatSessionSummary {
            id: meta.id,
            path: path.to_string_lossy().into_owned(),
            title,
            updated_at: updated_at.max(0) as u64,
        });
        if found.len() >= MAX_LISTED {
            break;
        }
    }
    found.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
    found
}

/// One thread's rollout, whole or its last 16 MiB — what the chat view replays when a
/// tab comes back.
pub fn codex_transcript(codex_home: &Path, session_id: &str) -> Option<String> {
    chat::read_transcript(&transcript_path_for(codex_home, session_id)?)
}

/// Whether thread `session_id` has a rollout, and its size and modified time (ms): the
/// cheap "has it changed?" probe for the follow view. The size is the half that moves;
/// the mtime stays where the first write put it.
pub fn codex_transcript_meta(codex_home: &Path, session_id: &str) -> (bool, u64, u64) {
    let Some(meta) = transcript_path_for(codex_home, session_id)
        .and_then(|path| std::fs::metadata(path).ok())
    else {
        return (false, 0, 0);
    };
    let modified = modified_ms(&meta).unwrap_or(0).max(0) as u64;
    (true, meta.len(), modified)
}

/// The line that brings a tab back into Codex thread `conversation_id`, or `None` for a
/// thread this machine does not hold.
///
/// The same two refusals as Claude's, for the same reasons: an id that is not shaped like
/// one never reaches a command line, and a thread Codex cannot find would open a tab on
/// an error instead of a fresh agent. A compressed rollout counts here, and only here:
/// Codex reads its own archive back, and the tab whose thread has been compressed by the
/// time it returns is exactly the old one worth restoring.
pub fn resume_command(codex_home: &Path, conversation_id: &str) -> Option<String> {
    find_rollout(codex_home, conversation_id, true)?;
    Some(format!("codex resume {conversation_id}"))
}

/// The thread the live `codex` started at `started_after_ms` in `cwd` is having.
///
/// Codex keeps no record by process — nothing like Claude's per-pid session file — so
/// this is the inference the rollouts alone allow: the newest thread the interactive CLI
/// started in this folder after the process did. What keeps it from naming a stranger's
/// thread:
///
///   - only a thread the CLI started counts. A chat-view tab in the same folder runs
///     `codex app-server`, and so does Codex Desktop; their threads must not be mistaken
///     for the terminal's.
///   - a thread whose start, and whose last write, both precede the process (less
///     [`START_SLACK_MS`]) belongs to an earlier one.
///
/// A thread has no rollout until its first prompt, so a fresh `codex` that has been asked
/// nothing has no answer — which a caller treats as "keep what you had".
pub fn active_conversation_for_cwd(
    codex_home: &Path,
    cwd: &str,
    started_after_ms: Option<i64>,
) -> Option<String> {
    let wanted = normalize_dir(cwd);
    let floor = started_after_ms.map(|at| at - START_SLACK_MS);
    let recent = |at: Option<i64>| floor.is_none_or(|floor| at.is_some_and(|at| at >= floor));

    let mut newest: Option<(i64, String)> = None;
    for path in readable_rollouts(codex_home).take(MAX_SCANNED) {
        let modified = file_modified_ms(&path);
        // A rollout is created after its thread starts and its mtime never precedes
        // that, so one whose mtime is before the floor holds no thread worth reading.
        // Skipping it unopened is what keeps the 30-second sweep cheap: a first line
        // alone is ~25 KB.
        if modified.is_some() && !recent(modified) {
            continue;
        }
        let Some(meta) = read_meta(&path) else {
            continue;
        };
        if !meta.from_cli || normalize_dir(&meta.cwd) != wanted {
            continue;
        }
        if !recent(modified) && !recent(meta.started_ms) {
            continue;
        }
        // Ordered by when the thread started, not by its mtime: the two agree for a
        // thread begun in this process, and a thread merely continued since is the one
        // case where the mtime is newer than the start would say.
        let at = meta.started_ms.or(modified).unwrap_or(0);
        if newest.as_ref().is_none_or(|(best, _)| at > *best) {
            newest = Some((at, meta.id));
        }
    }
    newest.map(|(_, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    const A: &str = "01a21213-1870-7942-b6be-797a047d45a2";
    const B: &str = "01a211dd-fb23-7200-84ed-641ab9e1af93";
    const C: &str = "01a211c1-da73-70a3-a869-1afa38589ced";

    /// A Codex home of this test's own, so nothing here can see or touch the user's.
    fn fake_home(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mt-codex-session-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// One rollout, as Codex lays it out: `day` is `YYYY/MM/DD`, `stamp` the local start
    /// time in the file name, `started` the `session_meta` timestamp.
    struct Rollout<'a> {
        day: &'a str,
        stamp: &'a str,
        id: &'a str,
        cwd: &'a str,
        source: Value,
        started: &'a str,
    }

    impl Rollout<'_> {
        fn file(&self) -> String {
            format!("rollout-{}-{}.jsonl", self.stamp, self.id)
        }

        fn write(&self, home: &Path, records: &[Value]) -> PathBuf {
            let meta = json!({
                "timestamp": self.started,
                "ordinal": 0,
                "type": "session_meta",
                "payload": {
                    "session_id": self.id,
                    "id": self.id,
                    "timestamp": self.started,
                    "cwd": self.cwd,
                    "originator": "codex-tui",
                    "cli_version": "0.154.0",
                    "source": self.source,
                    "base_instructions": { "text": "x".repeat(20_000) },
                }
            });
            let mut text = meta.to_string();
            text.push('\n');
            for record in records {
                text.push_str(&record.to_string());
                text.push('\n');
            }
            let path = home.join("sessions").join(self.day).join(self.file());
            std::fs::create_dir_all(path.parent().expect("day dir")).expect("day dir");
            std::fs::write(&path, text).expect("rollout");
            path
        }
    }

    fn cli<'a>(day: &'a str, stamp: &'a str, id: &'a str, cwd: &'a str, started: &'a str) -> Rollout<'a> {
        Rollout {
            day,
            stamp,
            id,
            cwd,
            source: json!("cli"),
            started,
        }
    }

    fn user_message(at: &str, text: &str) -> Value {
        json!({
            "timestamp": at,
            "type": "event_msg",
            "payload": {
                "type": "item_completed",
                "item": { "type": "UserMessage", "id": "item-1", "content": [{ "type": "text", "text": text, "text_elements": [] }] }
            }
        })
    }

    fn agent_message(at: &str, text: &str) -> Value {
        json!({
            "timestamp": at,
            "type": "event_msg",
            "payload": {
                "type": "item_completed",
                "item": { "type": "AgentMessage", "content": [{ "type": "Text", "text": text }] }
            }
        })
    }

    /// Move a rollout's mtime to `at`, so a test decides what the filesystem says.
    fn set_mtime(path: &Path, at: &str) {
        let at = parse_ms(at).expect("timestamp");
        let file = File::options().write(true).open(path).expect("open");
        file.set_modified(UNIX_EPOCH + Duration::from_millis(at as u64))
            .expect("set mtime");
    }

    #[test]
    fn a_configured_home_wins_and_a_blank_one_does_not() {
        let home = r"C:\Users\me";
        assert_eq!(codex_home_from(None, home), Path::new(home).join(".codex"));
        assert_eq!(codex_home_from(Some("  "), home), Path::new(home).join(".codex"));
        assert_eq!(
            codex_home_from(Some(r"D:\codex"), home),
            PathBuf::from(r"D:\codex")
        );
    }

    #[test]
    fn timestamps_are_read_as_codex_writes_them() {
        assert_eq!(parse_ms("1970-01-01T00:00:01.500Z"), Some(1_500));
        // Seven fractional digits, as session_index.jsonl writes them.
        assert_eq!(
            parse_ms("2026-05-07T11:15:25.9150582Z"),
            parse_ms("2026-05-07T11:15:25.915Z")
        );
        assert_eq!(parse_ms("yesterday"), None);
    }

    #[test]
    fn a_thread_is_found_by_its_id_in_whatever_day_holds_it() {
        let home = fake_home("find");
        let old = cli("2025/02/03", "2025-02-03T09-00-00", A, r"C:\w", "2025-02-03T01:00:00Z").write(&home, &[]);
        cli("2026/11/25", "2026-11-25T17-39-31", B, r"C:\w", "2026-11-25T09:39:31Z").write(&home, &[]);

        assert_eq!(transcript_path_for(&home, A), Some(old));
        // The id is compared as Codex writes it, whatever case it arrives in.
        assert_eq!(
            transcript_path_for(&home, &B.to_uppercase()),
            Some(
                home.join("sessions/2026/11/25")
                    .join(format!("rollout-2026-11-25T17-39-31-{B}.jsonl"))
            )
        );
        assert_eq!(transcript_path_for(&home, C), None);
        // Not an id at all: it must never become part of a path or a pattern.
        assert_eq!(transcript_path_for(&home, "../../../etc/passwd"), None);
        assert_eq!(transcript_path_for(&home, ""), None);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_thread_resumes_from_a_plain_or_a_compressed_rollout() {
        let home = fake_home("resume");
        cli("2026/11/25", "2026-11-25T17-39-31", A, r"C:\w", "2026-11-25T09:39:31Z").write(&home, &[]);
        // What Codex leaves behind once it compresses an old thread: unreadable here,
        // but still resumable by Codex itself.
        let day = home.join("sessions/2025/01/02");
        std::fs::create_dir_all(&day).expect("day dir");
        std::fs::write(day.join(format!("rollout-2025-01-02T10-00-00-{B}.jsonl.zst")), b"zst").expect("rollout");

        assert_eq!(resume_command(&home, A), Some(format!("codex resume {A}")));
        assert_eq!(resume_command(&home, B), Some(format!("codex resume {B}")));
        assert_eq!(resume_command(&home, C), None, "no rollout, no line");
        assert_eq!(resume_command(&home, "x; rm -rf /"), None, "not an id");
        // A compressed thread is not a transcript this app can read.
        assert_eq!(transcript_path_for(&home, B), None);
        assert_eq!(codex_transcript(&home, B), None);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_folder_lists_its_threads_last_used_first() {
        let home = fake_home("list");
        // Named in the index, twice — the later name is the one Codex shows.
        let named = cli("2026/11/24", "2026-11-24T09-00-00", A, r"G:\work\proj", "2026-11-24T01:00:00Z").write(
            &home,
            &[user_message("2026-11-24T01:00:02Z", "ignored"), agent_message("2026-11-24T02:00:00Z", "done")],
        );
        // Untitled: the first real prompt is the title, past the preamble Codex adds.
        let untitled = cli("2026/11/25", "2026-11-25T09-00-00", B, "g:/work/proj/", "2026-11-25T01:00:00Z").write(
            &home,
            &[
                user_message("2026-11-25T01:00:01Z", "<environment_context>\n<cwd>G:\\work</cwd>"),
                user_message("2026-11-25T01:00:02Z", "  fix the\n  build "),
            ],
        );
        // Nothing said yet, and the folder written as Codex Desktop writes it.
        let silent = cli("2026/11/20", "2026-11-20T09-00-00", C, r"\\?\G:\work\proj", "2026-11-20T01:00:00Z")
            .write(&home, &[]);
        cli("2026/11/25", "2026-11-25T10-00-00", "01a20000-0000-7000-8000-00000000000a", r"G:\other", "2026-11-25T02:00:00Z")
            .write(&home, &[]);
        let day = home.join("sessions/2026/11/25");
        std::fs::write(day.join("rollout-2026-11-25T11-00-00-junk.jsonl"), "{\"type\":\"event_msg\"}\n").expect("junk");
        std::fs::write(day.join("not-a-rollout.jsonl"), "{}\n").expect("junk");
        for path in [&named, &untitled, &silent] {
            // A rollout Codex never touches again: the mtime is not when it was used.
            set_mtime(path, "2025-01-01T00:00:00Z");
        }
        std::fs::write(
            home.join("session_index.jsonl"),
            format!(
                "{}\n{}\nnot json\n{}\n",
                json!({"id": A, "thread_name": "Old name", "updated_at": "2026-11-24T01:00:00Z"}),
                json!({"id": A, "thread_name": "Named thread", "updated_at": "2026-11-24T01:05:00Z"}),
                json!({"id": "no name"}),
            ),
        )
        .expect("index");

        let sessions = codex_sessions(&home, r"G:\work\proj");
        let rows: Vec<(&str, &str)> = sessions
            .iter()
            .map(|session| (session.id.as_str(), session.title.as_str()))
            .collect();
        // Last used first — by the last record, not by the mtime the test froze in 2025.
        assert_eq!(
            rows,
            vec![
                (B, "fix the build"),
                (A, "Named thread"),
                (C, &C[..8]),
            ]
        );
        assert_eq!(Path::new(&sessions[0].path), untitled);
        assert_eq!(sessions[0].updated_at, parse_ms("2026-11-25T01:00:02Z").unwrap() as u64);
        assert_eq!(sessions[1].updated_at, parse_ms("2026-11-24T02:00:00Z").unwrap() as u64);
        assert_eq!(Path::new(&sessions[1].path), named);
        // Nothing but the header: the thread's own start is the newest thing it holds.
        assert_eq!(sessions[2].updated_at, parse_ms("2026-11-20T01:00:00Z").unwrap() as u64);
        assert!(codex_sessions(&home, r"G:\nowhere").is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_listing_stops_at_its_limit() {
        let home = fake_home("limit");
        for n in 0..(MAX_LISTED + 5) {
            let id = format!("01a20000-0000-7000-8000-{n:012x}");
            let stamp = format!("2026-11-25T10-{:02}-{:02}", n / 60, n % 60);
            cli("2026/11/25", &stamp, &id, r"C:\w", "2026-11-25T02:00:00Z").write(&home, &[]);
        }
        assert_eq!(codex_sessions(&home, r"C:\w").len(), MAX_LISTED);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_transcript_and_its_size_come_from_the_rollout() {
        let home = fake_home("transcript");
        let rollout = cli("2026/11/25", "2026-11-25T17-39-31", A, r"C:\w", "2026-11-25T09:39:31Z");
        let path = rollout.write(&home, &[user_message("2026-11-25T09:39:40Z", "hello")]);
        let text = std::fs::read_to_string(&path).expect("read");

        assert_eq!(codex_transcript(&home, A).as_deref(), Some(text.as_str()));
        let (exists, size, modified) = codex_transcript_meta(&home, A);
        assert!(exists);
        assert_eq!(size, text.len() as u64);
        assert!(modified > 0);
        assert_eq!(codex_transcript(&home, B), None);
        assert_eq!(codex_transcript_meta(&home, B), (false, 0, 0));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_live_codex_is_the_newest_cli_thread_started_after_it() {
        let home = fake_home("active");
        let cwd = r"G:\work";
        let earlier = cli("2026/11/25", "2026-11-25T09-00-00", A, cwd, "2026-11-25T01:00:00Z").write(&home, &[]);
        let mine = cli("2026/11/25", "2026-11-25T09-05-00", B, cwd, "2026-11-25T01:05:00Z").write(&home, &[]);
        // The chat view's own thread in the same folder, and a CLI thread elsewhere.
        let chat = Rollout {
            source: json!("vscode"),
            ..cli("2026/11/25", "2026-11-25T09-10-00", C, cwd, "2026-11-25T01:10:00Z")
        }
        .write(&home, &[]);
        let elsewhere = cli(
            "2026/11/25",
            "2026-11-25T09-12-00",
            "01a20000-0000-7000-8000-00000000000b",
            r"G:\other",
            "2026-11-25T01:12:00Z",
        )
        .write(&home, &[]);
        set_mtime(&earlier, "2026-11-25T01:00:02Z");
        set_mtime(&mine, "2026-11-25T01:05:02Z");
        set_mtime(&chat, "2026-11-25T01:10:02Z");
        set_mtime(&elsewhere, "2026-11-25T01:12:02Z");

        // Started just before its thread, as a real one is.
        let at = |text: &str| Some(parse_ms(text).expect("timestamp"));
        assert_eq!(
            active_conversation_for_cwd(&home, cwd, at("2026-11-25T01:04:58Z")),
            Some(B.to_string())
        );
        // Two CLI threads since: the newer one is what the process is having now.
        assert_eq!(
            active_conversation_for_cwd(&home, "g:/work/", at("2026-11-25T00:59:00Z")),
            Some(B.to_string())
        );
        // Nothing the CLI started since: a fresh process that has been asked nothing.
        assert_eq!(active_conversation_for_cwd(&home, cwd, at("2026-11-25T01:06:00Z")), None);
        // No start time to hold the threads to: the newest the CLI has.
        assert_eq!(active_conversation_for_cwd(&home, cwd, None), Some(B.to_string()));
        assert_eq!(active_conversation_for_cwd(&home, r"G:\nowhere", None), None);

        // A resumed thread is written again after its process started.
        set_mtime(&earlier, "2026-11-25T01:30:00Z");
        assert_eq!(
            active_conversation_for_cwd(&home, cwd, at("2026-11-25T01:25:00Z")),
            Some(A.to_string())
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_home_with_no_threads_answers_nothing() {
        let home = fake_home("empty");
        assert!(codex_sessions(&home, r"C:\w").is_empty());
        assert_eq!(active_conversation_for_cwd(&home, r"C:\w", None), None);
        assert_eq!(codex_transcript_meta(&home, A), (false, 0, 0));
        let _ = std::fs::remove_dir_all(&home);
    }
}
