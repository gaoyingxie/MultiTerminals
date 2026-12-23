//! Which conversation a claude tab is having, and where Claude Code keeps it.
//!
//! Ported from the Electron build's main process at the Tauri cutover — see
//! `docs/tauri-migration.md` §8.3 for the pure-Node logic that moved to Rust.
//!
//! This is the no-hook answer to the question Orca answers with hooks. Orca installs a
//! hook into each agent CLI so the CLI reports `transcript_path`; this app does not
//! touch the user's agent config, so it asks Claude Code instead: every claude process
//! writes `~/.claude/sessions/<pid>.json` naming the conversation it is running, and
//! from that id the transcript is a path this module BUILDS rather than searches for —
//!
//! ```text
//!   <session-id>  →  ~/.claude/projects/<slug(cwd)>/<session-id>.jsonl
//! ```
//!
//! Measured on the developer's machine (2026-09-20, see `read_session_record`): all 17
//! live claude processes had such a record, 15 named a transcript that was really on
//! disk, and the record's own start time matched the process to within 1.5s.
//!
//! The record belongs to the PROCESS, in both directions: it is written when the agent
//! boots, and removed when it exits GRACEFULLY — so a claude killed with its daemon
//! leaves one behind under a pid that is already gone. Anything reading it for an
//! answer about what is running now has to check that the process is alive first;
//! `commands.rs::agent_conversations` does, and the start-time match below is the
//! second gate against a pid that has since been reused.
//!
//! Why not the obvious alternative — glob the project directory and take the newest
//! `.jsonl`: this user runs several claude tabs in ONE repository, so the newest file is
//! regularly a different conversation than the one being handed off, and nothing about
//! that failure is visible. See the README's "continue in a new session" section.
//!
//! The rules are unit-tested here; `tests/test-agent-session.ts` was the TypeScript's
//! version of the same list.

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::chat::ChatSessionSummary;

/// A v4-shaped id. Claude Code rejects anything else, and this module refuses to build
/// a path out of one, so a malformed id can never become a file name.
pub fn is_agent_session_id(value: &str) -> bool {
    mt_host::is_uuid(value)
}

/// Claude Code's directory name for a working directory: every character that is not a
/// letter or a digit becomes `-`. Measured against real ones —
/// `C:\Users\alice\projects\MultiTerminals` → `C--Users-alice-projects-MultiTerminals`.
///
/// Per UTF-16 code unit, like the `replace(/[^A-Za-z0-9]/g, '-')` it replaces, so a
/// character outside the BMP becomes two dashes exactly as JavaScript made it.
pub fn project_slug(cwd: &str) -> String {
    cwd.encode_utf16()
        .map(|unit| match char::from_u32(u32::from(unit)) {
            Some(c) if c.is_ascii_alphanumeric() => c,
            _ => '-',
        })
        .collect()
}

/// Where Claude Code would put the transcript for this conversation.
pub fn transcript_path_for(home: &str, cwd: &str, agent_session_id: &str) -> Option<String> {
    if !is_agent_session_id(agent_session_id) {
        return None;
    }
    Some(
        PathBuf::from(home)
            .join(".claude")
            .join("projects")
            .join(project_slug(cwd))
            .join(format!("{agent_session_id}.jsonl"))
            .to_string_lossy()
            .into_owned(),
    )
}

pub struct AgentSessionRecord {
    pub session_id: String,
    /// Where the agent thinks it is working, when it says.
    pub cwd: Option<String>,
}

/// The one agent whose conversations this module can name a file for.
///
/// A closed list rather than a parameter: the record this module reads is Claude
/// Code's own, and no other agent writes one. An agent with no record can never have
/// produced a conversation id here, so there is nothing to resume for it — and saying
/// so is better than composing a line around an id nothing will ever match.
///
/// `pub(crate)` for `commands.rs::agent_conversations`, which asks the same question of
/// a batch of tabs and must not record an id for an agent that could never be resumed.
pub const RECORD_AGENT: &str = "claude";

/// The line that brings a tab back INTO a conversation, or `None` when there is
/// nothing to come back to.
///
/// This is the second time this app puts a word of its own on the user's command line,
/// and the first one was deleted (round 12, `--session-id`; see the README's note on what that
/// flag taught us). The difference is why this one is allowed:
///
///   - `--session-id <id>` was a line that **broke the next boot** — it refuses an id
///     that is already in use, and the id was baked into the persisted `command`. This
///     one is not persisted at all: `command` stays exactly `<agent>`, and the line is
///     composed at spawn time from an id that is checked first. A stale or missing id
///     therefore costs one fresh conversation, never a dead tab.
///   - `--resume` is idempotent: resuming the conversation a tab is already in is what
///     the CLI expects, and it never turns a working tab into a broken one.
///
/// The two refusals are load-bearing:
///
///   1. an id that is not v4-shaped is refused BEFORE it reaches a shell. It is the
///      same check that keeps a malformed id from becoming a file name, and here the
///      string would be typed into the user's own shell instead — the id is the one
///      new thing the renderer can name.
///   2. a conversation whose transcript is not on disk is refused, because Claude Code
///      will not find it either: `--resume` on an id it cannot read exits, and the tab
///      would come back dead. A tab that comes back NEW is the honest failure; being
///      handed back an empty prompt is visible, and the app.log line says why.
///
/// `cwd` must be the directory the pty will really start in (the resolved one, not the
/// requested one): everything on disk is keyed by the working directory, so a folder
/// that moved would otherwise pass this check and then fail inside claude.
///
/// Codex gets `codex resume <id>` on the same terms — the same two refusals, made by
/// `codex_session::resume_command` because Codex files its threads by date rather than
/// by folder, so for Codex there is no `cwd` to check.
pub fn resume_command(home: &str, cwd: &str, agent: &str, conversation_id: &str) -> Option<String> {
    if agent == "codex" {
        let codex_home = crate::codex_session::codex_home(home);
        return crate::codex_session::resume_command(&codex_home, conversation_id);
    }
    if agent != RECORD_AGENT || !is_agent_session_id(conversation_id) {
        return None;
    }
    let transcript = transcript_path_for(home, cwd, conversation_id)?;
    if !Path::new(&transcript).exists() {
        return None;
    }
    Some(format!("{agent} --resume {conversation_id}"))
}

/// How far apart the record's start time and the process's may be before the record is
/// judged to belong to some earlier process that had the same pid.
///
/// The two are the same clock — both are ms since the epoch — but not the same moment:
/// the process is created first and the agent boots inside it before the record is
/// written. Measured across those 17 processes, the gap was 592ms to 1528ms and always
/// positive, so this is generous by an order of magnitude and still refuses a record
/// from minutes or days ago, which is what pid reuse looks like.
const RECORD_START_TOLERANCE_MS: f64 = 10_000.0;

/// The record for `pid`, or `None`.
///
/// `process_started_at` is the process's own start time from the process table. It is
/// optional only so this can be read without one; passing it is what makes the answer
/// safe, and every caller that has it passes it.
pub fn read_session_record(
    home: &str,
    pid: u32,
    process_started_at: Option<i64>,
) -> Option<AgentSessionRecord> {
    if pid == 0 {
        return None;
    }
    let path = PathBuf::from(home)
        .join(".claude")
        .join("sessions")
        .join(format!("{pid}.json"));
    let raw = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    let record = value.as_object()?;

    // A pid is reused. The record that is still lying around from the process that had
    // this number before is the one failure this file can produce that the start-time
    // match cannot, so it is checked before anything is believed.
    if let Some(started) = process_started_at {
        let recorded = record.get("startedAt").and_then(Value::as_f64)?;
        if !recorded.is_finite() || (recorded - started as f64).abs() > RECORD_START_TOLERANCE_MS {
            return None;
        }
    }

    let session_id = record.get("sessionId").and_then(Value::as_str)?;
    if !is_agent_session_id(session_id) {
        return None;
    }
    // The id is checked before the cwd is used for anything: a record is only ever
    // allowed to name a conversation under `~/.claude/projects`, and
    // `transcript_path_for` is what refuses an id that could climb out of it.
    let cwd = record
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    Some(AgentSessionRecord {
        session_id: session_id.to_string(),
        cwd,
    })
}

/// One conversation Claude Code has kept for a working directory.
pub struct ConversationCandidate {
    pub path: String,
    /// When the file was created, ms since the epoch — when its conversation began.
    ///
    /// This is the field the start-time match runs on: a conversation's file comes into
    /// being just after its agent process does, so creation time is what ties a running
    /// agent to a conversation. Zero means the filesystem would not say, which never
    /// matches a start time — the conservative direction.
    pub created_at: i64,
    /// Last write, ms since the epoch.
    pub modified_at: i64,
}

/// `0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0.jsonl`, case-insensitively.
fn is_conversation_file(name: &str) -> bool {
    let Some(stem) = name
        .strip_suffix(".jsonl")
        .or_else(|| name.strip_suffix(".JSONL"))
        .or_else(|| name.strip_suffix(".Jsonl"))
    else {
        return false;
    };
    // The suffix is matched case-insensitively but not by lowercasing the stem: an id
    // is compared as written, and the check below is already case-insensitive.
    is_agent_session_id(stem)
}

fn millis(time: std::time::SystemTime) -> Option<i64> {
    time.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
}

/// Every conversation this directory has, newest write first.
///
/// The start-time match needs the WHOLE list — an agent that has been running for days
/// owns a file that the newest few may not include, and capping here was the first
/// version's bug (every old agent came back "ambiguous").
pub fn list_conversations(home: &str, cwd: &str) -> Vec<ConversationCandidate> {
    let dir = PathBuf::from(home)
        .join(".claude")
        .join("projects")
        .join(project_slug(cwd));
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut found = Vec::new();
    for entry in entries.flatten() {
        // Only files named like a conversation: the same directory holds a session index
        // and the odd lock, and offering one of those as a handoff source would be a
        // path the new session cannot read.
        if !is_conversation_file(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let Some(modified_at) = meta.modified().ok().and_then(millis) else {
            continue;
        };
        found.push(ConversationCandidate {
            path: entry.path().to_string_lossy().into_owned(),
            // `created()` is the Windows creation time, and it is what the start-time
            // match needs. It is unreliable on some filesystems, so a failure is treated
            // as unknown and those candidates simply never match a start time.
            created_at: meta.created().ok().and_then(millis).unwrap_or(0),
            modified_at,
        });
    }

    found.sort_by_key(|candidate| std::cmp::Reverse(candidate.modified_at));
    found
}

/// How many rows `/resume` may offer. The same bound pi's list uses: the popup is a
/// "recent conversations" picker, not an archive.
const RESUME_LIMIT: usize = 30;

/// The first line of a conversation, flattened to one row of the picker.
///
/// Claude stores the user's prompts as `user` records whose `message.content` is
/// either a string or text blocks. Tool results are `user` records too, and they
/// carry no text — skipping those is what makes the title the first thing the user
/// actually typed, not the first thing that arrived.
fn conversation_title(path: &Path) -> String {
    /// Bounded like pi's title scan: a transcript can be enormous, and the title is
    /// always near the top. 600 lines covers the attachments a session start writes.
    const MAX_LINES: usize = 600;
    const MAX_CHARS: usize = 90;
    const UNTITLED: &str = "Untitled session";

    let Ok(file) = std::fs::File::open(path) else {
        return UNTITLED.to_string();
    };
    for line in BufReader::new(file).lines().take(MAX_LINES) {
        let Ok(line) = line else { break };
        let Ok(record) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if record.get("type").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let Some(message) = record.get("message") else {
            continue;
        };
        if message.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let raw = match message.get("content") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(blocks)) => blocks
                .iter()
                .filter_map(|block| {
                    if block.get("type").and_then(Value::as_str) == Some("text") {
                        block.get("text").and_then(Value::as_str)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
            _ => continue,
        };
        let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if flat.is_empty() {
            continue;
        }
        // Slash commands and `!` shell lines are recorded as user turns with a
        // wrapper tag instead of a prompt. They are not what the user asked for,
        // and a session that only ran one has no title worth showing.
        if flat.starts_with("<local-command-") || flat.starts_with("<command-") || flat.starts_with("<bash-") {
            continue;
        }
        let mut title: String = flat.chars().take(MAX_CHARS).collect();
        if flat.chars().count() > MAX_CHARS {
            title.push('…');
        }
        return title;
    }
    UNTITLED.to_string()
}

/// The Claude conversations this folder can `/resume`, newest write first.
///
/// Claude Code's own transcript directory is the source, exactly as pi's session
/// store is for `/resume` on the other agent: a conversation started in a plain
/// terminal is offered too, because it wrote the same file. The id is the file's
/// stem — that is what `--resume` takes — and `list_conversations` has already
/// checked it is a conversation and not the index or a lock.
pub fn claude_sessions(home: &str, cwd: &str) -> Vec<ChatSessionSummary> {
    let mut found = Vec::new();
    for candidate in list_conversations(home, cwd) {
        if found.len() >= RESUME_LIMIT {
            break;
        }
        let path = Path::new(&candidate.path);
        let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if !is_agent_session_id(id) {
            continue;
        }
        let id = id.to_string();
        let title = conversation_title(path);
        found.push(ChatSessionSummary {
            id,
            path: candidate.path,
            title,
            // `list_conversations` drops a file whose mtime it cannot read, so this
            // is a real timestamp; the clamp only keeps the wire type unsigned.
            updated_at: candidate.modified_at.max(0) as u64,
        });
    }
    found
}

/// What a start-time match concluded.
pub enum StartMatch {
    One(ConversationCandidate),
    /// More than one conversation was written after the agent started, so this cannot
    /// tell which is the agent's: no rule in here can, and the caller treats it exactly
    /// like `None`.
    ///
    /// The contenders ride along so a test can see how many survived the filters —
    /// `len()` is the only observable that tells "kept two of three" apart from "kept
    /// three", and no single-candidate case can distinguish those. That is why the field
    /// is read only under `#[cfg(test)]`, and why it carries `allow(dead_code)`.
    Several(#[allow(dead_code)] Vec<ConversationCandidate>),
    /// Nothing was written after the agent started: a conversation that has not had its
    /// first prompt yet has no file.
    None,
}

/// The slack between the two clocks: start times come from the kernel and creation times
/// from the filesystem, so they are not the same clock.
const START_SLACK_MS: i64 = 30_000;

/// Which of a directory's conversations is the one an agent started at `started_at` is
/// having.
///
/// Two facts, and only the first is obvious:
///
///   1. a conversation's file is created AFTER its agent process starts, and never
///      before — measured here at 17s, 40s and 103s after start (the delay is the gap to
///      the first prompt, which the user controls, so no upper bound is assumed);
///   2. a file created after MY start does not have to be MINE — if another agent
///      started in between, the file could just as well be its.
///
/// The second fact is what the first version missed, and running it over a real process
/// table showed the damage immediately: three agents started eighteen minutes apart all
/// claimed the SAME file. `other_agent_starts` supplies the missing bound — a candidate
/// is only this agent's if no other agent started between this one's start and the
/// candidate's creation.
///
/// The consequence is deliberate: agents that started shortly before a file was written
/// get NO answer rather than a guess, and the dialog asks instead. Being wrong here
/// means handing a stranger's conversation to a new session without a word; being slow
/// here costs one click.
pub fn match_conversation_to_start(
    candidates: &[ConversationCandidate],
    started_at: i64,
    other_agent_starts: &[i64],
) -> StartMatch {
    let mut contenders: Vec<ConversationCandidate> = candidates
        .iter()
        .filter(|candidate| candidate.created_at >= started_at - START_SLACK_MS)
        .filter(|candidate| {
            !other_agent_starts
                .iter()
                .any(|other| *other > started_at - START_SLACK_MS && *other <= candidate.created_at)
        })
        .map(|candidate| ConversationCandidate {
            path: candidate.path.clone(),
            created_at: candidate.created_at,
            modified_at: candidate.modified_at,
        })
        .collect();

    if contenders.is_empty() {
        StartMatch::None
    } else if contenders.len() == 1 {
        contenders.pop().map_or(StartMatch::None, StartMatch::One)
    } else {
        StartMatch::Several(contenders)
    }
}

/// The two lines Orca calls "status hints": the last thing the user asked for and the
/// last thing the agent said.
#[derive(Default, Debug, PartialEq)]
pub struct TranscriptHints {
    pub last_prompt: Option<String>,
    pub last_assistant_message: Option<String>,
}

const TAIL_BYTES: u64 = 256 * 1024;
const MAX_HINT_CHARS: usize = 4000;

/// The text of a message's content: a plain string, or the text blocks of an array.
///
/// Everything else contributes nothing — a thinking block and a tool result both carry
/// `text`-less shapes on purpose, and quoting either would put the agent's private
/// reasoning or a command's raw output in the handoff document.
fn text_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn clip(value: &str) -> String {
    let trimmed = value.trim();
    let length = multiterminals_protocol::utf16_len(trimmed);
    if length <= MAX_HINT_CHARS {
        return trimmed.to_string();
    }
    // Cut on a character boundary rather than in the middle of one: `String.length`
    // would slice a surrogate pair in half, and a lone surrogate is not text anybody can
    // read or re-encode.
    let mut head = String::new();
    let mut budget = MAX_HINT_CHARS;
    for c in trimmed.chars() {
        let width = c.len_utf16();
        if width > budget {
            break;
        }
        budget -= width;
        head.push(c);
    }
    format!(
        "{head}\n[truncated: {} more characters]",
        length - MAX_HINT_CHARS
    )
}

/// The last prompt and the last assistant message, read from the TAIL of the file.
///
/// A read of the last few hundred KB rather than a parse of a transcript that can be
/// tens of megabytes. `last-prompt` is a record Claude Code writes itself, so the user's
/// half needs no reconstruction; the assistant's half is the last message with text in
/// it.
///
/// Everything here is best-effort and every failure is an empty answer: the format is
/// not ours, it changes without notice, and a document without hints is still a complete
/// handoff. What must never happen is this throwing into the middle of a handoff, or a
/// hint so long it crowds out the rest of the document — hence the cap.
pub fn read_transcript_hints(file: &Path) -> TranscriptHints {
    let mut hints = TranscriptHints::default();

    let Ok(meta) = std::fs::metadata(file) else {
        return hints;
    };
    let size = meta.len();
    if size == 0 {
        return hints;
    }
    let want = size.min(TAIL_BYTES);
    // We started mid-file, so the first line is a record with its head cut off.
    let partial_first = want < size;

    let mut buffer = vec![0u8; want as usize];
    let Ok(mut handle) = std::fs::File::open(file) else {
        return hints;
    };
    if handle.seek(SeekFrom::End(-(want as i64))).is_err() {
        return hints;
    }
    if handle.read_exact(&mut buffer).is_err() {
        return hints;
    }

    let tail = String::from_utf8_lossy(&buffer);
    let lines: Vec<&str> = tail.split('\n').collect();
    // Dropping that partial line is what keeps the parse from failing on it — but only
    // when there IS one: in a file small enough to fit the window, the first line is
    // complete and is sometimes the only prompt there is.
    let complete: &[&str] = if partial_first && !lines.is_empty() {
        &lines[1..]
    } else {
        &lines
    };

    for line in complete.iter().rev() {
        if hints.last_prompt.is_some() && hints.last_assistant_message.is_some() {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };

        if hints.last_prompt.is_none()
            && record.get("type").and_then(Value::as_str) == Some("last-prompt")
        {
            if let Some(prompt) = record.get("lastPrompt").and_then(Value::as_str) {
                let text = clip(prompt);
                if !text.is_empty() {
                    hints.last_prompt = Some(text);
                }
                continue;
            }
        }
        if hints.last_assistant_message.is_none()
            && record.get("type").and_then(Value::as_str) == Some("assistant")
        {
            let text = clip(&text_of(&record["message"]["content"]));
            if !text.is_empty() {
                hints.last_assistant_message = Some(text);
            }
        }
    }

    hints
}

/// Find the Claude transcript belonging to the agent process running under a pty.
///
/// Port of the old Tauri `find_transcript` command: asks Claude Code's own
/// per-process session record first, then falls back to matching a project
/// conversation by process start time. Returns the path plus the status hints
/// read from the transcript tail; `None` whenever the answer would be a guess.
pub fn find_transcript(home: &str, pty_pid: u32, cwd: &str) -> Option<crate::types::TranscriptRef> {
    use crate::agent_process;

    let table = agent_process::read_process_table();
    let agent = agent_process::find_agent_process(&table, pty_pid, "claude")?;

    // Source 1: the process record, checked against start time and the file itself.
    if let Some(record) = read_session_record(home, agent.pid, Some(agent.started_at)) {
        let record_cwd = record.cwd.clone().unwrap_or_else(|| cwd.to_string());
        if let Some(file) = transcript_path_for(home, &record_cwd, &record.session_id) {
            if Path::new(&file).exists() {
                return Some(transcript_ref(file));
            }
        }
    }

    // Source 2: the pty's child is the agent; its start time ties it to the file.
    let my_cwd = agent_process::normalize_dir(cwd);
    let rival_exists = table
        .iter()
        .any(|row| row.pid != agent.pid && row.name.to_lowercase().starts_with("claude"));
    let rivals: Vec<i64> = if rival_exists {
        agent_process::read_process_table_with_cwds()
            .iter()
            .filter(|row| row.pid != agent.pid && row.name.to_lowercase().starts_with("claude"))
            .filter(|row| row.cwd.as_deref().is_none_or(|cwd| cwd == my_cwd))
            .map(|row| row.started_at)
            .collect()
    } else {
        Vec::new()
    };

    let candidates = list_conversations(home, cwd);
    match match_conversation_to_start(&candidates, agent.started_at, &rivals) {
        StartMatch::One(candidate) => Some(transcript_ref(candidate.path)),
        _ => None,
    }
}

/// One sweep of live agent terminals answering which conversation each tab is
/// having, matching the old Tauri `agent_conversations` command. Every missing
/// answer is `None` rather than a guess: pi reads the record its extension wrote
/// for a descendant process, Codex matches the folder and process start time,
/// and Claude reads the per-process record only when its transcript exists.
pub fn sweep_terminal_conversations(
    home: &str,
    tabs: &[(String, String, String)],
    pty_sessions: &[multiterminals_protocol::SessionInfo],
) -> Vec<(String, String)> {
    use crate::agent_process;
    use crate::codex_session;
    use crate::pi_session;

    let table = agent_process::read_process_table();
    let codex_home = codex_session::codex_home(home);
    let codex_folders: Vec<String> = tabs
        .iter()
        .filter(|(_, command, _)| command == "codex")
        .filter(|(session_id, _, _)| {
            pty_sessions
                .iter()
                .any(|s| s.id == *session_id && s.alive && s.pid != 0)
        })
        .map(|(_, _, cwd)| agent_process::normalize_dir(cwd))
        .collect();

    let mut found = Vec::new();
    let pi_records = pi_session::record_dir();
    for (session_id, command, cwd) in tabs {
        if !matches!(command.as_str(), "pi" | "claude" | "codex") {
            continue;
        }
        let Some(session) = pty_sessions.iter().find(|s| s.id == *session_id) else {
            continue;
        };
        if !session.alive || session.pid == 0 {
            continue;
        }
        match command.as_str() {
            "pi" => {
                let record = agent_process::descendants(&table, session.pid)
                    .into_iter()
                    .find_map(|row| pi_session::read_record(&pi_records, row.pid, Some(row.started_at)));
                if let Some(record) = record {
                    found.push((session_id.clone(), record.session_id));
                }
            }
            "codex" => {
                let folder = agent_process::normalize_dir(cwd);
                if codex_folders.iter().filter(|other| **other == folder).count() > 1 {
                    continue;
                }
                let Some(agent) = agent_process::find_agent_process(&table, session.pid, "codex")
                    .filter(|agent| agent.started_at > 0)
                else {
                    continue;
                };
                if let Some(conversation_id) = codex_session::active_conversation_for_cwd(
                    &codex_home,
                    cwd,
                    Some(agent.started_at),
                ) {
                    found.push((session_id.clone(), conversation_id));
                }
            }
            "claude" => {
                let Some(agent) = agent_process::find_agent_process(&table, session.pid, "claude") else {
                    continue;
                };
                let Some(record) = read_session_record(home, agent.pid, Some(agent.started_at)) else {
                    continue;
                };
                let record_cwd = record.cwd.clone().unwrap_or_else(|| cwd.clone());
                let Some(path) = transcript_path_for(home, &record_cwd, &record.session_id) else {
                    continue;
                };
                if !Path::new(&path).exists() {
                    continue;
                }
                found.push((session_id.clone(), record.session_id));
            }
            _ => {}
        }
    }
    found
}

fn transcript_ref(path: String) -> crate::types::TranscriptRef {
    let hints = read_transcript_hints(Path::new(&path));
    crate::types::TranscriptRef {
        path,
        last_prompt: hints.last_prompt,
        last_assistant_message: hints.last_assistant_message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID_A: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
    const UUID_B: &str = "11111111-2222-3333-4444-555555555555";

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mt-agentsession-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    /// A home directory with `.claude/<...>` under it, for the file-reading tests.
    fn fake_home(name: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!(
            "mt-agentsession-home-{}-{name}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&home).ok();
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn a_v4_shaped_id_is_accepted() {
        assert!(is_agent_session_id(UUID_A));
        assert!(is_agent_session_id(&UUID_A.to_uppercase()));
    }

    #[test]
    fn anything_that_could_not_be_a_claude_id_is_refused() {
        for bad in [
            "",
            "not-a-uuid",
            "0f1e2d3c4b5a69788796a5b4c3d2e1f0",
            "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f",
            "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0a",
            "0f1e2d3z-4b5a-6978-8796-a5b4c3d2e1f0",
            "../../0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0",
        ] {
            assert!(!is_agent_session_id(bad), "{bad}");
        }
    }

    #[test]
    fn a_windows_path_becomes_the_slug_measured_on_this_machine() {
        assert_eq!(
            project_slug("C:\\Users\\alice\\projects\\MultiTerminals"),
            "C--Users-alice-projects-MultiTerminals"
        );
        assert_eq!(
            project_slug("C:\\Users\\alice\\AppData\\Local\\Temp\\mt-ui-check\\projects\\MultiTerminals"),
            "C--Users-alice-AppData-Local-Temp-mt-ui-check-projects-MultiTerminals",
        );
    }

    #[test]
    fn dots_and_underscores_become_dashes_too() {
        assert_eq!(project_slug("C:\\a.b_c"), "C--a-b-c");
    }

    #[test]
    fn an_already_slug_shaped_path_is_left_alone() {
        assert_eq!(
            project_slug("C--Users-alice-projects-MultiTerminals"),
            "C--Users-alice-projects-MultiTerminals"
        );
    }

    #[test]
    fn the_path_is_home_plus_claude_projects_plus_slug_plus_id() {
        let path =
            transcript_path_for("C:\\Users\\me", "C:\\Users\\alice\\projects\\MultiTerminals", UUID_A).unwrap();
        assert_eq!(
            path,
            format!("C:\\Users\\me\\.claude\\projects\\C--Users-alice-projects-MultiTerminals\\{UUID_A}.jsonl"),
        );
    }

    #[test]
    fn a_bad_id_yields_no_path_at_all_rather_than_a_path_with_a_bad_name_in_it() {
        assert!(transcript_path_for("C:\\Users\\me", "C:\\a", "../../etc/passwd").is_none());
        assert!(transcript_path_for("C:\\Users\\me", "C:\\a", "").is_none());
    }

    // ---- the resume line ------------------------------------------------

    #[test]
    fn a_conversation_that_is_on_disk_gets_one_resume_line() {
        let home = fake_home("resume");
        write(
            &transcript_dir_for(&home, "C:\\work").join(format!("{UUID_A}.jsonl")),
            "{}",
        );
        assert_eq!(
            resume_command(home.to_str().unwrap(), "C:\\work", "claude", UUID_A).as_deref(),
            Some(&*format!("claude --resume {UUID_A}")),
        );
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_conversation_whose_transcript_is_gone_is_refused() {
        // Claude Code cannot read an id it has no file for, so asking it to resume one
        // would bring the tab back dead. New is the honest failure.
        let home = fake_home("resume-missing");
        assert!(resume_command(home.to_str().unwrap(), "C:\\work", "claude", UUID_A).is_none());
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_malformed_id_is_refused_before_it_reaches_a_shell() {
        let home = fake_home("resume-badid");
        write(
            &transcript_dir_for(&home, "C:\\work").join("notes.jsonl"),
            "{}",
        );
        for bad in [
            "",
            "not-a-uuid",
            "../../0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0",
            "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0; rm -rf /",
        ] {
            assert!(
                resume_command(home.to_str().unwrap(), "C:\\work", "claude", bad).is_none(),
                "{bad}",
            );
        }
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn an_agent_with_no_record_of_its_own_never_gets_a_line() {
        // The record read to name a conversation is Claude Code's, and Codex's are read
        // by its own module. An id for anything else could not have been observed here
        // — pi's line is composed from pi's own store (`pi_session::resume_command`).
        let home = fake_home("resume-otheragent");
        write(
            &transcript_dir_for(&home, "C:\\work").join(format!("{UUID_A}.jsonl")),
            "{}",
        );
        for agent in ["pi", "gemini", ""] {
            assert!(
                resume_command(home.to_str().unwrap(), "C:\\work", agent, UUID_A).is_none(),
                "{agent}"
            );
        }
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn codex_resumes_by_the_id_of_its_own_rollout() {
        // Codex's home is `$CODEX_HOME` when that is set, and a machine that moved it
        // has nothing to say about the default one a test home is laid out like.
        if std::env::var("CODEX_HOME").is_ok_and(|dir| !dir.trim().is_empty()) {
            return;
        }
        let home = fake_home("resume-codex");
        // A Claude transcript of the same id is not a Codex thread.
        write(
            &transcript_dir_for(&home, "C:\\work").join(format!("{UUID_A}.jsonl")),
            "{}",
        );
        let home_text = home.to_str().unwrap();
        assert!(resume_command(home_text, "C:\\work", "codex", UUID_A).is_none());

        write(
            &home
                .join(".codex/sessions/2026/11/25")
                .join(format!("rollout-2026-11-25T17-39-31-{UUID_B}.jsonl")),
            "{}",
        );
        // Found whatever folder the tab starts in: Codex files rollouts by date.
        assert_eq!(
            resume_command(home_text, "C:\\elsewhere", "codex", UUID_B),
            Some(format!("codex resume {UUID_B}"))
        );
        assert!(resume_command(home_text, "C:\\work", "codex", "not-an-id").is_none());
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn the_line_is_built_for_the_directory_the_tab_will_really_start_in() {
        // `--resume` looks the conversation up under the cwd it is launched in, so a
        // transcript that exists under ANOTHER directory is not this tab's.
        let home = fake_home("resume-othercwd");
        write(
            &transcript_dir_for(&home, "C:\\elsewhere").join(format!("{UUID_A}.jsonl")),
            "{}",
        );
        assert!(resume_command(home.to_str().unwrap(), "C:\\work", "claude", UUID_A).is_none());
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_record_names_the_conversation_and_the_directory() {
        let home = fake_home("record");
        write(
            &home.join(".claude").join("sessions").join("79324.json"),
            &format!(
                r#"{{"sessionId":"{UUID_A}","cwd":"C:\\Users\\alice\\projects\\MultiTerminals","startedAt":1000}}"#
            ),
        );
        let record = read_session_record(home.to_str().unwrap(), 79324, Some(1200)).unwrap();
        assert_eq!(record.session_id, UUID_A);
        assert_eq!(record.cwd.as_deref(), Some("C:\\Users\\alice\\projects\\MultiTerminals"));
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn the_process_start_time_is_what_makes_a_reused_pid_harmless() {
        let home = fake_home("reuse");
        write(
            &home.join(".claude").join("sessions").join("79324.json"),
            &format!(r#"{{"sessionId":"{UUID_A}","startedAt":1000}}"#),
        );
        // A record from a process that had this pid days ago.
        assert!(read_session_record(home.to_str().unwrap(), 79324, Some(999_000_000)).is_none());
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn the_two_clocks_are_allowed_their_measured_drift() {
        let home = fake_home("drift");
        write(
            &home.join(".claude").join("sessions").join("7.json"),
            &format!(r#"{{"sessionId":"{UUID_A}","startedAt":1000}}"#),
        );
        // 592ms to 1528ms was the measured gap; 9.9s is still inside the tolerance.
        assert!(read_session_record(home.to_str().unwrap(), 7, Some(10900)).is_some());
        assert!(read_session_record(home.to_str().unwrap(), 7, Some(-9000)).is_some());
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_record_with_no_start_time_cannot_be_checked_so_it_is_refused() {
        let home = fake_home("nostart");
        write(
            &home.join(".claude").join("sessions").join("7.json"),
            &format!(r#"{{"sessionId":"{UUID_A}"}}"#),
        );
        assert!(read_session_record(home.to_str().unwrap(), 7, Some(1000)).is_none());
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn reading_without_a_start_time_is_allowed_for_a_caller_that_has_none() {
        let home = fake_home("nostart-ok");
        write(
            &home.join(".claude").join("sessions").join("7.json"),
            &format!(r#"{{"sessionId":"{UUID_A}"}}"#),
        );
        assert!(read_session_record(home.to_str().unwrap(), 7, None).is_some());
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn anything_that_is_not_a_conversation_id_is_refused() {
        let home = fake_home("badid");
        write(
            &home.join(".claude").join("sessions").join("7.json"),
            r#"{"sessionId":"../../../etc/passwd","startedAt":1000}"#,
        );
        assert!(read_session_record(home.to_str().unwrap(), 7, Some(1000)).is_none());
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_cwd_that_is_absent_blank_or_not_a_string_is_simply_dropped() {
        let home = fake_home("badcwd");
        for bad in ["", "   "] {
            write(
                &home.join(".claude").join("sessions").join("7.json"),
                &format!(r#"{{"sessionId":"{UUID_A}","cwd":"{bad}","startedAt":1000}}"#),
            );
            let record = read_session_record(home.to_str().unwrap(), 7, Some(1000)).unwrap();
            assert!(record.cwd.is_none(), "cwd {bad:?}");
        }
        for bad in ["42", "null"] {
            write(
                &home.join(".claude").join("sessions").join("7.json"),
                &format!(r#"{{"sessionId":"{UUID_A}","cwd":{bad},"startedAt":1000}}"#),
            );
            assert!(read_session_record(home.to_str().unwrap(), 7, Some(1000))
                .unwrap()
                .cwd
                .is_none());
        }
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_missing_unreadable_or_unparseable_record_is_an_empty_answer() {
        let home = fake_home("missing");
        assert!(read_session_record(home.to_str().unwrap(), 7, Some(1)).is_none());
        write(
            &home.join(".claude").join("sessions").join("7.json"),
            "not json at all",
        );
        assert!(read_session_record(home.to_str().unwrap(), 7, Some(1)).is_none());
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn records_from_another_claude_code_version_are_read_not_rejected() {
        let home = fake_home("unknown-keys");
        write(
            &home.join(".claude").join("sessions").join("7.json"),
            &format!(r#"{{"sessionId":"{UUID_A}","startedAt":1000,"somethingNew":true}}"#),
        );
        assert!(read_session_record(home.to_str().unwrap(), 7, Some(1000)).is_some());
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_pid_that_could_not_come_from_the_table_is_refused_before_any_read() {
        let home = fake_home("pid");
        assert!(read_session_record(home.to_str().unwrap(), 0, None).is_none());
        std::fs::remove_dir_all(&home).ok();
    }

    // ---- transcript hints -------------------------------------------------

    /// A transcript whose lines are the given JSON records.
    fn transcript(name: &str, lines: &[String]) -> PathBuf {
        let file = tmp(name);
        write(&file, &format!("{}\n", lines.join("\n")));
        file
    }

    fn prompt(text: &str) -> String {
        format!(
            r#"{{"type":"last-prompt","lastPrompt":{}}}"#,
            serde_json::to_string(text).unwrap()
        )
    }

    fn assistant(text: &str) -> String {
        format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":{}}}]}}}}"#,
            serde_json::to_string(text).unwrap()
        )
    }

    #[test]
    fn a_last_prompt_record_is_the_user_half_verbatim() {
        let file = transcript("prompt.jsonl", &[prompt("fix the build")]);
        assert_eq!(
            read_transcript_hints(&file).last_prompt.as_deref(),
            Some("fix the build")
        );
    }

    #[test]
    fn the_last_one_wins_not_the_first() {
        let file = transcript("last-wins.jsonl", &[prompt("first"), prompt("second")]);
        assert_eq!(
            read_transcript_hints(&file).last_prompt.as_deref(),
            Some("second")
        );
    }

    #[test]
    fn the_assistant_half_is_the_last_assistant_text_block() {
        let file = transcript("assistant.jsonl", &[assistant("older"), assistant("newer")]);
        assert_eq!(
            read_transcript_hints(&file)
                .last_assistant_message
                .as_deref(),
            Some("newer")
        );
    }

    #[test]
    fn content_given_as_a_plain_string_is_read_too() {
        let file = transcript(
            "string-content.jsonl",
            &[r#"{"type":"assistant","message":{"content":"plain text"}}"#.to_string()],
        );
        assert_eq!(
            read_transcript_hints(&file)
                .last_assistant_message
                .as_deref(),
            Some("plain text")
        );
    }

    #[test]
    fn thinking_blocks_and_tool_results_contribute_nothing() {
        let file = transcript(
            "thinking.jsonl",
            &[r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"secret"}]}}"#.to_string()],
        );
        assert_eq!(read_transcript_hints(&file), TranscriptHints::default());
    }

    #[test]
    fn both_halves_come_out_of_one_pass() {
        let file = transcript("both.jsonl", &[prompt("do it"), assistant("done")]);
        let hints = read_transcript_hints(&file);
        assert_eq!(hints.last_prompt.as_deref(), Some("do it"));
        assert_eq!(hints.last_assistant_message.as_deref(), Some("done"));
    }

    #[test]
    fn a_record_type_it_has_never_seen_is_skipped_not_fatal() {
        let file = transcript(
            "unknown.jsonl",
            &[
                "not json at all".to_string(),
                String::new(),
                prompt("still found"),
            ],
        );
        assert_eq!(
            read_transcript_hints(&file).last_prompt.as_deref(),
            Some("still found")
        );
    }

    #[test]
    fn a_missing_file_is_an_empty_answer() {
        assert_eq!(
            read_transcript_hints(&tmp("does-not-exist.jsonl")),
            TranscriptHints::default()
        );
    }

    #[test]
    fn an_empty_file_is_an_empty_answer() {
        let file = transcript("empty.jsonl", &[]);
        assert_eq!(read_transcript_hints(&file), TranscriptHints::default());
    }

    #[test]
    fn a_long_hint_is_clipped_so_it_cannot_crowd_out_the_document() {
        let long = "x".repeat(9000);
        let file = transcript("long.jsonl", &[prompt(&long)]);
        let hints = read_transcript_hints(&file);
        let text = hints.last_prompt.unwrap();
        assert!(text.starts_with(&"x".repeat(4000)), "{}", text.len());
        assert!(text.contains("[truncated: 5000 more characters]"), "{text}");
    }

    #[test]
    fn a_file_larger_than_the_tail_window_is_still_read_from_its_end() {
        // One huge line first, so the window starts mid-record, then a real prompt: the
        // partial first line has to be dropped or the whole read fails to parse.
        let filler = format!(
            "{}{}",
            "y".repeat(300 * 1024),
            "{\"type\":\"last-prompt\",\"lastPrompt\":\"lost\"}"
        );
        let file = transcript("tail.jsonl", &[filler, prompt("found at the end")]);
        assert_eq!(
            read_transcript_hints(&file).last_prompt.as_deref(),
            Some("found at the end")
        );
    }

    #[test]
    fn a_file_smaller_than_the_window_keeps_its_first_line() {
        let file = transcript("small.jsonl", &[prompt("the only prompt")]);
        assert_eq!(
            read_transcript_hints(&file).last_prompt.as_deref(),
            Some("the only prompt")
        );
    }

    // ---- the listing and the match ----------------------------------------

    fn transcript_dir_for(home: &Path, cwd: &str) -> PathBuf {
        home.join(".claude")
            .join("projects")
            .join(project_slug(cwd))
    }

    #[test]
    fn the_list_is_the_conversations_newest_first() {
        let home = fake_home("listing");
        let dir = transcript_dir_for(&home, "C:\\work");
        write(&dir.join(format!("{UUID_A}.jsonl")), "{}");
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(&dir.join(format!("{UUID_B}.jsonl")), "{}");
        let listed = list_conversations(home.to_str().unwrap(), "C:\\work");
        assert_eq!(listed.len(), 2);
        assert!(
            listed[0].path.ends_with(&format!("{UUID_B}.jsonl")),
            "{}",
            listed[0].path
        );
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn only_files_named_like_a_conversation_are_offered() {
        let home = fake_home("filter");
        let dir = transcript_dir_for(&home, "C:\\work");
        write(&dir.join(format!("{UUID_A}.jsonl")), "{}");
        write(&dir.join("index.json"), "{}");
        write(&dir.join("notes.txt"), "hello");
        write(&dir.join(format!("{UUID_B}.jsonl.lock")), "");
        let listed = list_conversations(home.to_str().unwrap(), "C:\\work");
        assert_eq!(listed.len(), 1, "{}", listed.len());
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_folder_with_no_conversations_is_an_empty_list_not_a_throw() {
        let home = fake_home("empty-dir");
        assert!(list_conversations(home.to_str().unwrap(), "C:\\nothing-here").is_empty());
        std::fs::remove_dir_all(&home).ok();
    }

    /// One transcript line carrying one user prompt, in the shape Claude writes.
    fn user_line(text: &str) -> String {
        format!(
            "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":{}}}]}}}}\n",
            serde_json::to_string(text).unwrap()
        )
    }

    #[test]
    fn the_resume_list_carries_the_first_prompt_as_the_title() {
        let home = fake_home("claude-resume-list");
        let dir = transcript_dir_for(&home, "C:\\work");
        write(&dir.join(format!("{UUID_A}.jsonl")), &user_line("write the test first"));
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(
            &dir.join(format!("{UUID_B}.jsonl")),
            &format!(
                "{{\"type\":\"queue-operation\",\"operation\":\"enqueue\"}}\n{}",
                user_line("  two lines\nheading  ")
            ),
        );
        let listed = claude_sessions(home.to_str().unwrap(), "C:\\work");
        assert_eq!(listed.len(), 2);
        // Newest write first, like pi's list: the picker has to read the same.
        assert_eq!(listed[0].id, UUID_B);
        assert_eq!(listed[0].title, "two lines heading");
        assert!(listed[0].path.ends_with(&format!("{UUID_B}.jsonl")));
        assert_eq!(listed[1].id, UUID_A);
        assert_eq!(listed[1].title, "write the test first");
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_tool_result_is_not_a_title() {
        // A user record whose content is a tool result carries no text, and a
        // resumed session usually starts with several comments like that.
        let home = fake_home("claude-resume-toolresult");
        let dir = transcript_dir_for(&home, "C:\\work");
        let mut body = String::from(
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"t\",\"content\":\"ok\"}]}}\n",
        );
        body.push_str(&user_line("the real first prompt"));
        write(&dir.join(format!("{UUID_A}.jsonl")), &body);
        let listed = claude_sessions(home.to_str().unwrap(), "C:\\work");
        assert_eq!(listed[0].title, "the real first prompt");
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_slash_command_is_not_a_title() {
        // A slash command is recorded as a user turn wrapped in a caveat tag.
        // The next real prompt is the title, not the wrapper.
        let home = fake_home("claude-resume-command");
        let dir = transcript_dir_for(&home, "C:\\work");
        let mut body = user_line("<local-command-caveat>The command below was run directly</local-command-caveat>");
        body.push_str(&user_line("the real first prompt"));
        write(&dir.join(format!("{UUID_A}.jsonl")), &body);
        let listed = claude_sessions(home.to_str().unwrap(), "C:\\work");
        assert_eq!(listed[0].title, "the real first prompt");
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_conversation_that_never_had_a_prompt_still_gets_a_row() {
        let home = fake_home("claude-resume-untitled");
        write(
            &transcript_dir_for(&home, "C:\\work").join(format!("{UUID_A}.jsonl")),
            "{\"type\":\"queue-operation\",\"operation\":\"enqueue\"}\n",
        );
        let listed = claude_sessions(home.to_str().unwrap(), "C:\\work");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].title, "Untitled session");
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn the_title_is_flattened_and_bounded_like_pis() {
        let home = fake_home("claude-resume-long");
        let long = "x".repeat(120);
        write(
            &transcript_dir_for(&home, "C:\\work").join(format!("{UUID_A}.jsonl")),
            &user_line(&long),
        );
        let listed = claude_sessions(home.to_str().unwrap(), "C:\\work");
        let title = &listed[0].title;
        assert_eq!(title.chars().count(), 91, "{title}");
        assert!(title.ends_with('…'));
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn the_resume_list_does_not_leave_the_folder_it_was_asked_about() {
        // `--resume` looks conversations up under the cwd it is launched in, so a
        // transcript that belongs to another directory is not this tab's.
        let home = fake_home("claude-resume-othercwd");
        write(
            &transcript_dir_for(&home, "C:\\elsewhere").join(format!("{UUID_A}.jsonl")),
            &user_line("elsewhere"),
        );
        assert!(claude_sessions(home.to_str().unwrap(), "C:\\work").is_empty());
        std::fs::remove_dir_all(&home).ok();
    }

    fn candidate(created_at: i64) -> ConversationCandidate {
        ConversationCandidate {
            path: format!("c-{created_at}.jsonl"),
            created_at,
            modified_at: created_at,
        }
    }

    #[test]
    fn the_one_file_written_after_the_agent_started_is_its_own() {
        let found = match match_conversation_to_start(&[candidate(1_000)], 900, &[]) {
            StartMatch::One(c) => c,
            _ => panic!("expected exactly one"),
        };
        assert_eq!(found.created_at, 1_000);
    }

    #[test]
    fn files_written_before_the_agent_started_are_other_conversations() {
        assert!(matches!(
            match_conversation_to_start(&[candidate(1_000)], 900_000, &[]),
            StartMatch::None
        ));
    }

    #[test]
    fn two_agents_in_one_folder_after_the_same_moment_means_it_declines_rather_than_picks() {
        // The measured failure: three agents eighteen minutes apart all claimed one file,
        // because each saw exactly one candidate written after its own start.
        let elsewhere = 500_000;
        assert!(matches!(
            match_conversation_to_start(&[candidate(1_000_000)], 990_000, &[elsewhere]),
            StartMatch::One(_)
        ));
        // The rival started between my start and the file's creation, so the file may be
        // its — decline.
        assert!(matches!(
            match_conversation_to_start(&[candidate(1_000_000)], 990_000, &[995_000]),
            StartMatch::None
        ));
    }

    #[test]
    fn two_conversations_written_after_the_same_moment_are_both_contenders_not_a_pick() {
        // The case that motivated the whole design: three conversations in the author's
        // repository were all written within three minutes, so age is not a signal — and a
        // wrong pick hands over a stranger's history with no warning. Both survivors must
        // ride along: the count is what tells "the filters kept two of three" apart from
        // "they kept three", and no single-candidate case can see the difference.
        let StartMatch::Several(contenders) = match_conversation_to_start(
            &[candidate(1_000_000), candidate(1_000_010)],
            990_000,
            &[],
        ) else {
            panic!("expected exactly two contenders");
        };
        assert_eq!(contenders.len(), 2, "{}", contenders.len());
    }

    #[test]
    fn an_agent_whose_conversation_has_not_been_written_yet_matches_nothing() {
        assert!(matches!(
            match_conversation_to_start(&[], 900, &[]),
            StartMatch::None
        ));
    }

    #[test]
    fn the_two_clocks_get_a_little_slack() {
        let found = match_conversation_to_start(&[candidate(1_000)], 1_020, &[]);
        assert!(matches!(found, StartMatch::One(_)));
    }

    #[test]
    fn but_not_so_much_slack_that_a_genuinely_older_conversation_is_adopted() {
        assert!(matches!(
            match_conversation_to_start(&[candidate(1_000)], 1_000 + START_SLACK_MS + 1, &[]),
            StartMatch::None
        ));
    }
}
