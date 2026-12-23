//! The journal a pi tab's chat view reads.
//!
//! `pi-chat.ts` runs inside the pi process and appends one JSON line per event to
//! `<user data>/pi-chat/<session id>.jsonl` — the session id is the extension's
//! because the app has no honest way to know it (see `pi_session.rs`). The renderer
//! cannot open that file: it is outside the webview's sandbox. So the read is a
//! command: the renderer polls with the offset the last call returned, and each call
//! answers whole lines plus the offset just past them.
//!
//! **Whole lines are the contract.** A JSON line split across two calls parses as
//! garbage, and a renderer that skipped it would lose a row from the transcript. So
//! `next_offset` only ever lands on a line boundary: the tail of a partially written
//! line is returned to nobody until the writer finishes it. The one exception is a
//! line longer than [`MAX_LINE`] — past any record the writer produces, so that is a
//! corrupt file, and skipping to its newline is the only way not to stall the reader
//! forever. Between [`CHUNK`] and [`MAX_LINE`] the line is assembled across reads,
//! because a snapshot for a long session really is that big.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::paths;

/// How much one call reads. A 150 ms poll usually sees a few KB; the bound matters
/// when a tab comes back to a journal that grew while it was in the background,
/// where reading the whole file would spend the renderer's memory on text it is
/// about to fold into a handful of rows.
const CHUNK: u64 = 512 * 1024;

/// The longest line the reader will assemble before calling the file corrupt.
///
/// This is above the extension's 8 MiB snapshot cap on purpose: a snapshot for a
/// long session legitimately exceeds [`CHUNK`], and skipping it would silently
/// throw away the whole transcript — which is exactly what happened the first time
/// a 5000-row fixture was opened. Only a line past this bound is skipped, and the
/// reader resumes at the next newline.
const MAX_LINE: u64 = 16 * 1024 * 1024;

/// A pi session id is a UUID, and it is the only user input that reaches a file
/// name here. The same rule as `pi-chat.ts`'s `SESSION_ID`: refuse, do not
/// sanitise — a silently rewritten id would read another session's journal.
pub fn is_session_id(id: &str) -> bool {
    match id.chars().next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == ':' || c == '_')
}

/// `<user data>/pi-chat/<session id>.jsonl`, or `None` for an id that is not one.
pub fn journal_path(session_id: &str) -> Option<PathBuf> {
    if !is_session_id(session_id) {
        return None;
    }
    Some(chat_dir().join(format!("{session_id}.jsonl")))
}

/// `<user data>/pi-chat`: the one directory journals live in.
pub fn chat_dir() -> PathBuf {
    paths::user_data_dir().join("pi-chat")
}

/// A journal older than this is history nobody is going to open again.
const KEEP_DAYS: u64 = 7;

/// Delete journals nobody has touched for [`KEEP_DAYS`]. Called at startup; a
/// failure here is not worth a dialog — the next start tries again.
pub fn cleanup_stale() -> usize {
    let cutoff = match std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(KEEP_DAYS * 24 * 60 * 60))
    {
        Some(cutoff) => cutoff,
        None => return 0,
    };
    cleanup_before(&chat_dir(), cutoff)
}

/// The testable half: remove `*.jsonl` in `dir` modified before `cutoff`.
pub fn cleanup_before(dir: &Path, cutoff: std::time::SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        if modified < cutoff && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// What one poll answers.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatRead {
    /// The complete lines starting at the requested offset, in journal order.
    pub lines: Vec<String>,
    /// Where the next poll starts. Advances only over whole lines.
    pub next_offset: u64,
    /// The journal shrank under the reader (snapshot rewritten): drop the rows and
    /// poll from 0 again. `next_offset` is 0 when this is true.
    pub reset: bool,
}

/// Read from `offset` to the end of the file, whole lines only.
///
/// A missing file is an empty read at the caller's offset, not an error: a pi tab
/// that has not started its session yet, or one whose journal was cleaned up, is a
/// normal state the chat view draws as "waiting", not a failure it should report.
fn read_from(path: &Path, offset: u64) -> ChatRead {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(_) => {
            return ChatRead {
                lines: Vec::new(),
                next_offset: offset,
                reset: false,
            }
        }
    };
    let len = match file.metadata() {
        Ok(meta) => meta.len(),
        Err(_) => {
            return ChatRead {
                lines: Vec::new(),
                next_offset: offset,
                reset: false,
            }
        }
    };
    if offset > len {
        // The journal was replaced while the reader was away (a new session in the
        // same tab). Starting over is the only answer that cannot splice two
        // sessions together.
        return ChatRead {
            lines: Vec::new(),
            next_offset: 0,
            reset: true,
        };
    }
    if offset > 0 && !starts_a_line(&mut file, offset) {
        // The same rewrite, seen from the other side: a session that resumed with
        // more history than the journal it replaced makes the file *grow*, so the
        // length check above passes and the offset lands in the middle of the new
        // snapshot line. Reading from there hands the parser a fragment (dropped),
        // then every event after it — whose `seq`s restart at 1 and are therefore
        // swallowed as duplicates. The prompt that lost its dot is one of them.
        //
        // Every offset this function hands out sits right after a newline, so a
        // byte that is not one can only mean the file was replaced underneath.
        return ChatRead {
            lines: Vec::new(),
            next_offset: 0,
            reset: true,
        };
    }
    if offset == len {
        return ChatRead {
            lines: Vec::new(),
            next_offset: offset,
            reset: false,
        };
    }
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return ChatRead {
            lines: Vec::new(),
            next_offset: offset,
            reset: false,
        };
    }

    // Read in CHUNK steps until a newline shows up (or EOF, or the line bound).
    // A normal poll ends on the first step; the loop is for snapshots, which are
    // one line and can be megabytes.
    let mut buffer: Vec<u8> = Vec::new();
    loop {
        let start = buffer.len();
        buffer.resize(start + CHUNK as usize, 0);
        let read = file.read(&mut buffer[start..]).unwrap_or_default();
        buffer.truncate(start + read);
        let ended = buffer[start..].contains(&b'\n');
        if read == 0 || ended || (read as u64) < CHUNK {
            break;
        }
        if buffer.len() as u64 >= MAX_LINE {
            let skipped = skip_line(&mut file, offset + buffer.len() as u64);
            return ChatRead {
                lines: Vec::new(),
                next_offset: skipped,
                reset: false,
            };
        }
    }

    let boundary = buffer.iter().rposition(|byte| *byte == b'\n');
    let next_offset = match boundary {
        Some(end) => offset + end as u64 + 1,
        // No newline and under the bound: the writer is mid-line. Leave it for the
        // next poll rather than handing half a record to the parser.
        None => offset,
    };

    let text = match boundary {
        Some(end) => String::from_utf8_lossy(&buffer[..=end]).into_owned(),
        None => String::new(),
    };
    ChatRead {
        lines: text.lines().map(str::to_string).collect(),
        next_offset,
        reset: false,
    }
}

/// Whether `offset` sits on a line boundary: the byte before it has to be the
/// newline the previous read stopped at.
///
/// Only a rewrite can break that, because `read_from` never hands out an offset
/// inside a line — the "writer is mid-line" branch keeps the old offset, which
/// still starts a line.
fn starts_a_line(file: &mut std::fs::File, offset: u64) -> bool {
    if file.seek(SeekFrom::Start(offset - 1)).is_err() {
        return false
    }
    let mut previous = [0u8; 1];
    matches!(std::io::Read::read(file, &mut previous), Ok(1) if previous[0] == b'\n')
}

/// Discard one oversized line, returning the offset just past its newline (or EOF).
fn skip_line(file: &mut std::fs::File, start: u64) -> u64 {
    let mut position = start;
    let mut buffer = [0u8; 8192];
    loop {
        match file.read(&mut buffer) {
            Ok(0) | Err(_) => return position,
            Ok(read) => {
                if let Some(end) = buffer[..read].iter().position(|byte| *byte == b'\n') {
                    return position + end as u64 + 1;
                }
                position += read as u64;
            }
        }
    }
}

/// The command body: a refused id answers an empty read, never another session's
/// file. The renderer treats a missing journal as "waiting", so this is silent.
pub fn read(session_id: &str, offset: u64) -> ChatRead {
    match journal_path(session_id) {
        Some(path) => read_from(&path, offset),
        None => ChatRead {
            lines: Vec::new(),
            next_offset: 0,
            reset: false,
        },
    }
}

/// One past conversation of this folder, as `/resume` lists it.
///
/// Shared by every agent: the composer's picker draws the same four fields
/// whether the rows came from pi's session store, Claude's transcripts or Codex's
/// rollouts, and only what "id" means differs (pi's session id, Claude's
/// transcript stem, Codex's thread id).
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSessionSummary {
    pub id: String,
    pub path: String,
    pub title: String,
    pub updated_at: u64,
}

/// A bound on what one transcript restore may pull across the IPC boundary. The
/// chat view wants the tail; an enormous transcript is better truncated than
/// frozen.
const TRANSCRIPT_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// An agent's own transcript — Claude's or Codex's — whole, or its last
/// [`TRANSCRIPT_MAX_BYTES`] so the most recent turns survive. The first line of
/// such a tail may be partial, and is skipped by the renderer's JSON guard.
pub fn read_transcript(path: &Path) -> Option<String> {
    read_transcript_bounded(path, TRANSCRIPT_MAX_BYTES)
}

fn read_transcript_bounded(path: &Path, max_bytes: u64) -> Option<String> {
    let len = std::fs::metadata(path).ok()?.len();
    if len <= max_bytes {
        return std::fs::read_to_string(path).ok();
    }
    let mut handle = std::fs::File::open(path).ok()?;
    handle.seek(SeekFrom::Start(len - max_bytes)).ok()?;
    let mut bytes = Vec::new();
    handle.read_to_end(&mut bytes).ok()?;
    // A tail read can begin inside a multi-byte character; losing that one
    // character is preferable to losing the whole transcript.
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Directories that are never interesting to `@`: build output, dependencies,
/// and the app's own caches. A file picker that lists node_modules is noise.
const SKIP_DIRS: [&str; 7] = ["node_modules", "target", "dist", ".git", ".cache", ".next", ".venv"];

/// How deep the `@` index walks. Deep enough for `src/a/b/c.ts`, shallow enough
/// that a monorepo does not turn one keystroke into a disk crawl.
const FILE_DEPTH: usize = 6;

/// Relative paths under `root`, for the composer's `@` completion.
///
/// Bounded on purpose: the renderer filters this list on every keystroke, so it
/// must stay small. Sorted so the first matches are stable; directories are not
/// returned, only files.
pub fn list_files(root: &Path, limit: usize) -> Vec<String> {
    use std::collections::VecDeque;

    let mut out = Vec::new();
    let mut queue = VecDeque::from([(root.to_path_buf(), 0usize)]);
    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<_> = entries.flatten().collect();
        children.sort_by_key(|entry| entry.file_name());
        for entry in children {
            if out.len() >= limit {
                break;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') && name != ".env" {
                continue;
            }
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if depth + 1 < FILE_DEPTH && !SKIP_DIRS.contains(&name.as_ref()) {
                    queue.push_back((path, depth + 1));
                }
                continue;
            }
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            out.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    out.sort();
    out.truncate(limit);
    out
}


// --------------------------------------------------------------- attachments

/// One uploaded file may be this large. Images already travel inline as image
/// blocks; this path is for everything the CLIs cannot carry over stdio.
const ATTACHMENT_LIMIT: usize = 32 * 1024 * 1024;

fn attachments_root() -> PathBuf {
    paths::user_data_dir().join("chat-attachments")
}

/// A file name that is safe on every platform, with directories stripped.
///
/// The renderer sends the `File.name`, which a browser derives from the user's
/// path; it can still contain separators on a hand-edited payload. Keeping only
/// the last component is what prevents `../` from choosing the destination.
fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', char::from(92)]).next().unwrap_or("").trim();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        .collect();
    let trimmed = cleaned.trim_matches(|c: char| c == '.' || c == ' ');
    if trimmed.is_empty() {
        return "file".to_string();
    }
    trimmed.chars().take(120).collect()
}

/// `name`, then `name-1`, `name-2` … so an upload never overwrites an older one.
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let path = Path::new(name);
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
    let ext = path.extension().map(|s| format!(".{}", s.to_string_lossy())).unwrap_or_default();
    for index in 1..10_000 {
        let candidate = dir.join(format!("{stem}-{index}{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}-{}{ext}", std::process::id()))
}

/// Decode one data-URL payload and write it under `root/<session>/<name>`.
///
/// `root` is a parameter so the test can write into its own scratch directory;
/// production passes [`attachments_root`].
fn save_attachment_in(
    root: &Path,
    session_id: &str,
    name: &str,
    data: &str,
) -> Result<PathBuf, String> {
    if !is_session_id(session_id) {
        return Err("invalid session id".into());
    }
    let payload = data.split_once(',').map(|(_, rest)| rest).unwrap_or(data);
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload.trim())
        .map_err(|_| "attachment is not valid base64".to_string())?;
    if bytes.len() > ATTACHMENT_LIMIT {
        return Err("attachment is larger than 32 MiB".into());
    }
    let dir = root.join(session_id);
    std::fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    let path = unique_path(&dir, &safe_name(name));
    std::fs::write(&path, bytes).map_err(|err| err.to_string())?;
    Ok(path)
}

/// The command's implementation: store a file and answer its absolute path.
pub fn save_attachment(session_id: &str, name: &str, data: &str) -> Result<String, String> {
    let path = save_attachment_in(&attachments_root(), session_id, name, data)?;
    Ok(path.to_string_lossy().to_string())
}

// -------------------------------------------------------------------- images

/// The largest file one chat row may pull over the IPC boundary.
///
/// Base64 costs a third more, so this is a 27 MB string on the wire; a screenshot
/// an agent took is a megabyte or two. Past this it is not a picture somebody meant
/// to look at in a bubble, and the row keeps its alt text instead.
const IMAGE_LIMIT: u64 = 20 * 1024 * 1024;

/// Extension → MIME for the formats `<img>` actually decodes.
///
/// The extension decides, not the bytes: sniffing would need a crate, and the
/// point of the type is only the `data:` URL prefix. `svg` is safe here because an
/// `<img>` renders an SVG without running its scripts or reaching its external
/// references — the same reason the row's sanitizer leaves the `<img>` itself be.
const IMAGE_TYPES: [(&str, &str); 9] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("bmp", "image/bmp"),
    ("avif", "image/avif"),
    ("svg", "image/svg+xml"),
    ("ico", "image/x-icon"),
];

/// One image file, ready for `<img src="data:{mime_type};base64,{data}">`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalImage {
    pub mime_type: String,
    pub data: String,
}

fn image_mime(extension: &str) -> Option<&'static str> {
    IMAGE_TYPES
        .iter()
        .find(|(name, _)| *name == extension)
        .map(|(_, mime)| *mime)
}

/// Which file an `![alt](src)` in a chat answer means.
///
/// The renderer has already decoded the URL and joined a relative path onto the
/// tab's cwd; what is left is the Windows-shaped wrinkle. Agents run under Git for
/// Windows, so they name the screenshot they just took `/tmp/shot.png` or
/// `/c/Users/me/shot.png`. Neither is a path the Windows API can open, but both
/// have exactly one meaning — `%TEMP%` and `C:\` — and refusing them would leave
/// the case this feature exists for still broken (2026-11-20: a `card` image in a
/// session's own answer, spelled `/tmp/quote-card2.png`).
fn resolve_image_path(cwd: &str, raw: &str) -> Option<PathBuf> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(translated) = msys_path(text) {
        return Some(translated);
    }
    let path = Path::new(text);
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    if cwd.trim().is_empty() {
        return None;
    }
    Some(Path::new(cwd).join(path))
}

/// A Git-Bash-shaped absolute path, translated to the Windows file it names.
///
/// Only the spellings that have one reading are translated; everything else is
/// left for `Path` to interpret, so a rooted `/Windows/x` still resolves against
/// the current drive the way Windows means it. `//server/share` is left alone too
/// — that IS a valid UNC path already.
#[cfg(windows)]
fn msys_path(text: &str) -> Option<PathBuf> {
    let rest = text.strip_prefix('/')?;
    if rest.is_empty() || rest.starts_with('/') {
        return None;
    }
    let (head, tail) = rest.split_once('/')?;
    if head.is_empty() || tail.is_empty() {
        return None;
    }
    // Git for Windows mounts the Windows temp directory at /tmp, so this is the
    // same file the agent wrote — verified on the machine this was built for.
    if head.eq_ignore_ascii_case("tmp") {
        return Some(std::env::temp_dir().join(tail.replace('/', "\\")));
    }
    let (drive, tail) = if head.eq_ignore_ascii_case("cygdrive") {
        tail.split_once('/')?
    } else {
        (head, tail)
    };
    let mut letters = drive.chars();
    let letter = letters.next()?;
    if letters.next().is_some() || !letter.is_ascii_alphabetic() {
        return None;
    }
    Some(PathBuf::from(format!(
        "{}:\\{}",
        letter.to_ascii_uppercase(),
        tail.replace('/', "\\")
    )))
}

#[cfg(not(windows))]
fn msys_path(_text: &str) -> Option<PathBuf> {
    None
}

/// Read one local image for a chat row.
///
/// `None` is "nothing to show", never an error: a row that names a directory, a
/// format `<img>` cannot decode, a file that is gone, or one that is too large
/// keeps its alt text, and the reader is not told about a missing picture they
/// cannot act on.
pub fn read_image(cwd: &str, raw: &str) -> Option<LocalImage> {
    let path = resolve_image_path(cwd, raw)?;
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > IMAGE_LIMIT {
        return None;
    }
    let extension = path.extension()?.to_string_lossy().to_ascii_lowercase();
    let mime_type = image_mime(&extension)?.to_string();
    let bytes = std::fs::read(&path).ok()?;
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some(LocalImage { mime_type, data })
}

// --------------------------------------------------- Claude transcript rewind

/// Whether a transcript row is a user prompt carrying exactly this text.
fn same_prompt(value: &serde_json::Value, text: &str) -> bool {
    use serde_json::Value;
    if text.trim().is_empty() || value.get("type").and_then(Value::as_str) != Some("user") {
        return false;
    }
    let content = &value["message"]["content"];
    let body = match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    body.trim() == text.trim()
}

/// Which transcript row the timeline prompt at `index` belongs to.
///
/// A prompt absorbed into a running turn is stored as an `attachment` without a
/// user record, a slash command is expanded before it is saved, an interrupted
/// prompt is skipped, and the same text can be typed twice. Rows only move
/// forward relative to each other, so both lists are walked together.
pub fn align_prompt_position(
    values: &[serde_json::Value],
    texts: &[String],
    index: usize,
) -> Option<usize> {
    let mut cursor = 0usize;
    let mut aligned: Vec<Option<usize>> = Vec::with_capacity(texts.len());
    for text in texts {
        let mut found = None;
        if !text.trim().is_empty() {
            // A row with no match leaves the cursor where it was.
            let mut probe = cursor;
            while probe < values.len() {
                if same_prompt(&values[probe], text) {
                    found = Some(probe);
                    cursor = probe + 1;
                    break;
                }
                probe += 1;
            }
        }
        aligned.push(found);
    }
    aligned.get(index).copied().flatten()
}

/// Where a rewind starts: the row with this uuid, or the transcript row the
/// clicked prompt lines up with.
fn rewind_position(
    values: &[serde_json::Value],
    entry_id: &str,
    texts: &[String],
    index: usize,
) -> Option<usize> {
    values
        .iter()
        .position(|value| value.get("uuid").and_then(serde_json::Value::as_str) == Some(entry_id))
        .or_else(|| align_prompt_position(values, texts, index))
}

fn claude_transcript_rows_at(
    home: &str,
    cwd: &str,
    conversation_id: &str,
) -> Result<(String, Vec<serde_json::Value>), String> {
    let file = crate::agent_session::transcript_path_for(home, cwd, conversation_id)
        .ok_or_else(|| "Claude session file not found".to_string())?;
    let text = std::fs::read_to_string(&file).map_err(|error| error.to_string())?;
    let values: Vec<serde_json::Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .collect();
    Ok((file, values))
}

/// The transcript uuid behind a live chat row, so `rewind_files` can name it.
pub fn claude_entry_uuid(
    home: &str,
    cwd: &str,
    conversation_id: &str,
    entry_id: &str,
    entry_texts: &[String],
    entry_index: usize,
) -> Result<String, String> {
    use serde_json::Value;
    if !crate::agent_session::is_agent_session_id(conversation_id) {
        return Err("session id is not a UUID".into());
    }
    let (_file, values) = claude_transcript_rows_at(home, cwd, conversation_id)?;
    let position = rewind_position(&values, entry_id, entry_texts, entry_index)
        .ok_or_else(|| "this message is not in the Claude session transcript".to_string())?;
    values[position]
        .get("uuid")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "this transcript entry has no uuid".to_string())
}

/// Rewind Claude by cutting its transcript before one user entry.
///
/// Copies every entry before the chosen prompt into a fresh `<uuid>.jsonl`,
/// keeping `parentUuid` links intact and rewriting `sessionId`. Disk changes
/// under the working tree are left to `rewind_files`; the caller decides.
pub fn rewind_claude_transcript(
    home: &str,
    cwd: &str,
    conversation_id: &str,
    entry_id: &str,
    new_session_id: &str,
    entry_texts: &[String],
    entry_index: usize,
) -> Result<String, String> {
    use serde_json::Value;
    if !crate::agent_session::is_agent_session_id(conversation_id)
        || !crate::agent_session::is_agent_session_id(new_session_id)
    {
        return Err("session id is not a UUID".into());
    }
    let (file, values) = claude_transcript_rows_at(home, cwd, conversation_id)?;
    let Some(position) = rewind_position(&values, entry_id, entry_texts, entry_index) else {
        return Err("this message is not in the Claude session transcript".into());
    };
    if position == 0 {
        return Err("there is nothing before this message to rewind to".into());
    }
    let mut kept = values[..position].to_vec();
    for value in &mut kept {
        if value.get("sessionId").is_some() {
            value["sessionId"] = Value::String(new_session_id.to_string());
        }
    }
    let target = std::path::Path::new(&file).with_file_name(format!("{new_session_id}.jsonl"));
    let body = kept
        .iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&target, format!("{body}\n")).map_err(|error| error.to_string())?;
    Ok(new_session_id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mt-chat-{}-{}-{}",
            std::process::id(),
            name,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, text: &str) {
        let mut file = fs::File::create(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn a_transcript_past_the_bound_keeps_its_tail() {
        let dir = scratch("transcript");
        let path = dir.join("t.jsonl");
        write(&path, "{\"a\":1}\n{\"b\":\"é\"}\n");

        assert_eq!(
            read_transcript_bounded(&path, 1024).as_deref(),
            Some("{\"a\":1}\n{\"b\":\"é\"}\n")
        );
        assert_eq!(
            read_transcript_bounded(&path, 4).as_deref(),
            Some("\u{fffd}\"}\n"),
            "a cut inside a character loses that character, not the transcript"
        );
        assert_eq!(read_transcript_bounded(&dir.join("none.jsonl"), 4), None);
    }

    #[test]
    fn a_session_id_is_a_uuid_and_nothing_else() {
        assert!(is_session_id("01a1c44e-4073-7665-a861-926a373d0765"));
        assert!(is_session_id("abc"));
        assert!(is_session_id("s_chat"));
        assert!(!is_session_id(""));
        assert!(!is_session_id("../escape"));
        assert!(!is_session_id("a/b"));
        assert!(!is_session_id("a\\b"));
        assert!(!is_session_id("-leading-dash"));
        assert!(!is_session_id(&"a".repeat(129)));
    }

    #[test]
    fn the_journal_lives_under_the_app_data_directory() {
        let path = journal_path("abc").unwrap();
        assert!(path.ends_with(Path::new("pi-chat").join("abc.jsonl")));
        assert!(journal_path("../x").is_none());
    }

    #[test]
    fn reading_returns_whole_lines_and_the_next_offset() {
        let dir = scratch("whole");
        let path = dir.join("j.jsonl");
        write(&path, "{\"a\":1}\n{\"b\":2}\n");

        let first = read_from(&path, 0);
        assert_eq!(first.lines, vec!["{\"a\":1}", "{\"b\":2}"]);
        assert_eq!(first.next_offset, 16);
        assert!(!first.reset);

        let second = read_from(&path, first.next_offset);
        assert!(second.lines.is_empty());
        assert_eq!(second.next_offset, 16);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_partial_trailing_line_is_left_for_the_next_poll() {
        let dir = scratch("partial");
        let path = dir.join("j.jsonl");
        write(&path, "{\"a\":1}\n{\"b\":");
        let read = read_from(&path, 0);
        assert_eq!(read.lines, vec!["{\"a\":1}"]);
        assert_eq!(read.next_offset, 8);

        // The writer finished the line: the next poll picks it up whole.
        write(&path, "{\"a\":1}\n{\"b\":2}\n");
        let next = read_from(&path, read.next_offset);
        assert_eq!(next.lines, vec!["{\"b\":2}"]);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_grown_rewrite_also_asks_the_reader_to_start_over() {
        // The same new session, on the side where the snapshot is longer than the
        // file it replaced: the length check passes, so the old reader would land
        // in the middle of the snapshot line, drop the fragment as unparseable, and
        // then swallow the events behind it — their `seq`s restart at 1 and the
        // renderer still remembers the old ones. That is a prompt losing its dot.
        let dir = scratch("grow");
        let path = dir.join("j.jsonl");
        write(&path, "{\"a\":1}\n{\"b\":2}\n");
        let first = read_from(&path, 0);
        assert_eq!(first.next_offset, 16);
        write(&path, "{\"snapshot\":\"much longer than the old file\"}\n{\"c\":3}\n");

        let next = read_from(&path, first.next_offset);
        assert!(next.reset, "a mid-line offset means the journal was rewritten");
        assert_eq!(next.next_offset, 0);
        assert!(next.lines.is_empty());

        // And the poll from 0 carries the whole new snapshot.
        let fresh = read_from(&path, 0);
        assert_eq!(fresh.lines.len(), 2);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_shrunk_journal_asks_the_reader_to_start_over() {
        let dir = scratch("shrink");
        let path = dir.join("j.jsonl");
        write(&path, "{\"a\":1}\n{\"b\":2}\n");
        let read = read_from(&path, 16);
        // A new session in the same tab rewrote the journal under the reader.
        write(&path, "{\"a\":1}\n");
        let read = read_from(&path, read.next_offset);
        assert!(read.reset);
        assert_eq!(read.next_offset, 0);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_journal_is_an_empty_read() {
        let dir = scratch("missing");
        let read = read_from(&dir.join("none.jsonl"), 0);
        assert!(read.lines.is_empty());
        assert_eq!(read.next_offset, 0);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_snapshot_bigger_than_one_chunk_is_returned_whole() {
        // A 5000-row fixture writes a single snapshot line of ~750 KB. The reader
        // used to skip anything past CHUNK, so the chat view sat on “Reading session…”
        // with a journal full of history on disk.
        let dir = scratch("snapshot");
        let path = dir.join("j.jsonl");
        let mut text = String::from("{\"big\":\"");
        text.push_str(&"x".repeat((CHUNK + 64) as usize));
        text.push_str("\"}\n{\"after\":1}\n");
        write(&path, &text);

        let first = read_from(&path, 0);
        assert_eq!(first.lines.len(), 2);
        assert!(first.lines[0].starts_with("{\"big\":\""));
        assert_eq!(first.lines[1], "{\"after\":1}");
        assert_eq!(first.next_offset, text.len() as u64);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_oversized_line_is_skipped_instead_of_stalling_the_reader() {
        let dir = scratch("huge");
        let path = dir.join("j.jsonl");
        let mut text = String::from("{\"big\":\"");
        text.push_str(&"x".repeat((MAX_LINE + 64) as usize));
        text.push_str("\"}\n{\"after\":1}\n");
        write(&path, &text);

        let first = read_from(&path, 0);
        // Past MAX_LINE the line is corrupt by definition; the reader resumes after it.
        assert!(first.lines.is_empty());
        assert!(first.next_offset > MAX_LINE);

        let second = read_from(&path, first.next_offset);
        assert_eq!(second.lines, vec!["{\"after\":1}"]);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_payload_names_what_the_renderer_reads() {
        // The bridge is camelCase (`src/shared/chat.ts`), and a snake_case answer is
        // invisible to every TypeScript check: `nextOffset` reads as `undefined`,
        // the poller then sends no offset, and the chat freezes after its first read.
        let json = serde_json::to_value(ChatRead {
            lines: vec!["x".into()],
            next_offset: 7,
            reset: false,
        })
        .unwrap();
        assert_eq!(json["nextOffset"], 7);
        assert!(json.get("next_offset").is_none());
    }

    #[test]
    fn a_journal_past_its_keep_window_is_removed_and_a_fresh_one_is_not() {
        let dir = scratch("sweep");
        let stale = dir.join("old.jsonl");
        let fresh = dir.join("new.jsonl");
        let other = dir.join("keep.txt");
        write(&stale, "{\"seq\":1}\n");
        write(&fresh, "{\"seq\":1}\n");
        write(&other, "not a journal\n");

        // "Now" is far in the future: both journals count as stale, the txt does not.
        let far = std::time::SystemTime::now() + std::time::Duration::from_secs(86_400);
        assert_eq!(cleanup_before(&dir, far), 2);
        assert!(!stale.exists());
        assert!(!fresh.exists());
        assert!(other.exists());

        write(&fresh, "{\"seq\":2}\n");
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400);
        assert_eq!(cleanup_before(&dir, past), 0);
        assert!(fresh.exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn sweeping_a_missing_directory_is_not_an_error() {
        let missing = std::env::temp_dir().join("mt-chat-no-such-dir");
        let far = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        assert_eq!(cleanup_before(&missing, far), 0);
    }

    #[test]
    fn the_file_index_skips_noise_and_stays_relative() {
        let dir = scratch("files");
        fs::create_dir_all(dir.join("src/deep")).unwrap();
        fs::create_dir_all(dir.join("node_modules/x")).unwrap();
        write(&dir.join("src/main.ts"), "");
        write(&dir.join("src/deep/a.ts"), "");
        write(&dir.join("node_modules/x/index.js"), "");
        write(&dir.join(".hidden"), "");

        assert_eq!(
            list_files(&dir, 100),
            vec!["src/deep/a.ts".to_string(), "src/main.ts".to_string()]
        );
        assert_eq!(list_files(&dir, 1).len(), 1);
        fs::remove_dir_all(&dir).ok();
    }
    #[test]
    fn attachment_names_cannot_choose_a_directory() {
        assert_eq!(safe_name("../secret.txt"), "secret.txt");
        assert_eq!(safe_name(r"C:\Users\me\notes.md"), "notes.md");
        assert_eq!(safe_name("a<b>c:d.txt"), "abcd.txt");
        assert_eq!(safe_name(".."), "file");
        assert_eq!(safe_name(""), "file");
    }

    #[test]
    fn an_upload_is_written_and_never_overwrites() {
        let root = scratch("attachments");
        let first = save_attachment_in(&root, "abc", "notes.txt", "aGVsbG8=").unwrap();
        let second = save_attachment_in(&root, "abc", "notes.txt", "d29ybGQ=").unwrap();
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "hello");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "world");
        assert_ne!(first, second);
        assert!(second.file_name().unwrap().to_string_lossy().starts_with("notes-1"));
    }

    #[test]
    fn an_upload_rejects_bad_rooms() {
        let root = scratch("attachment-errors");
        assert!(save_attachment_in(&root, "../x", "a.txt", "aGk=").is_err());
        assert!(save_attachment_in(&root, "abc", "a.txt", "not base64 !").is_err());
        let huge = "A".repeat(ATTACHMENT_LIMIT * 4 / 3 + 8);
        assert!(save_attachment_in(&root, "abc", "big.bin", &huge).is_err());
    }

    #[test]
    fn a_relative_image_is_found_under_the_tab_cwd() {
        let dir = scratch("image-cwd");
        write(&dir.join("shot.png"), "png");
        let found = read_image(&dir.to_string_lossy(), "shot.png").unwrap();
        assert_eq!(found.mime_type, "image/png");
        assert_eq!(found.data, "cG5n");
        // The same file by absolute path, forward slashes and all.
        let absolute = dir.join("shot.png").to_string_lossy().replace('\\', "/");
        assert!(read_image("", &absolute).is_some());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_image_is_typed_by_its_extension_case_folded() {
        let dir = scratch("image-types");
        write(&dir.join("a.JPEG"), "x");
        write(&dir.join("b.webp"), "x");
        write(&dir.join("c.svg"), "x");
        assert_eq!(read_image(&dir.to_string_lossy(), "a.JPEG").unwrap().mime_type, "image/jpeg");
        assert_eq!(read_image(&dir.to_string_lossy(), "b.webp").unwrap().mime_type, "image/webp");
        assert_eq!(read_image(&dir.to_string_lossy(), "c.svg").unwrap().mime_type, "image/svg+xml");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn anything_that_is_not_a_local_picture_is_nothing() {
        let dir = scratch("image-nothing");
        write(&dir.join("notes.txt"), "x");
        write(&dir.join("no-extension"), "x");
        fs::create_dir_all(dir.join("folder.png")).unwrap();
        let cwd = dir.to_string_lossy();
        assert!(read_image(&cwd, "notes.txt").is_none());
        assert!(read_image(&cwd, "no-extension").is_none());
        assert!(read_image(&cwd, "folder.png").is_none());
        assert!(read_image(&cwd, "gone.png").is_none());
        assert!(read_image(&cwd, "").is_none());
        // A relative path with no cwd has no meaning; it is not the app's own cwd.
        assert!(read_image("", "gone.png").is_none());
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(windows)]
    #[test]
    fn git_bash_spellings_are_translated_to_the_file_they_name() {
        let temp = std::env::temp_dir();
        let name = format!("mt-chat-msys-{}.png", std::process::id());
        write(&temp.join(&name), "png");
        let found = read_image("", &format!("/tmp/{name}")).unwrap();
        assert_eq!(found.data, "cG5n");

        // /c/Users/… and /cygdrive/c/Users/… are the same drive.
        let users = PathBuf::from(r"C:\Windows");
        if users.exists() {
            assert!(resolve_image_path("", "/c/Windows").is_some());
            assert_eq!(
                resolve_image_path("", "/cygdrive/c/Windows").unwrap(),
                resolve_image_path("", "/c/Windows").unwrap()
            );
        }
        // A rooted path that is not a drive mount keeps Windows' own reading.
        assert!(msys_path("/Windows/x.png").is_none());
        assert!(msys_path("//server/share/x.png").is_none());
        fs::remove_file(temp.join(&name)).ok();
    }



    fn claude_fixture(name: &str) -> (PathBuf, PathBuf, String, String) {
        let home = scratch(&format!("home-{name}"));
        let cwd_dir = scratch(&format!("cwd-{name}"));
        let cwd = cwd_dir.to_string_lossy().to_string();
        let old_id = "11111111-1111-4111-8111-111111111111".to_string();
        let path = crate::agent_session::transcript_path_for(
            &home.to_string_lossy(),
            &cwd,
            &old_id,
        )
        .unwrap();
        let path = PathBuf::from(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let lines = [
            serde_json::json!({"type":"user","uuid":"u1","sessionId":old_id,"message":{"role":"user","content":"first"}}),
            serde_json::json!({"type":"assistant","uuid":"a1","sessionId":old_id,"message":{"role":"assistant","content":[{"type":"text","text":"one"}]}}),
            serde_json::json!({"type":"user","uuid":"u2","sessionId":old_id,"message":{"role":"user","content":[{"type":"text","text":"second"}]}}),
            serde_json::json!({"type":"assistant","uuid":"a2","sessionId":old_id,"message":{"role":"assistant","content":[{"type":"text","text":"two"}]}}),
        ];
        let body = lines
            .iter()
            .map(|value| value.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        write(&path, &format!("{body}\n"));
        (home, cwd_dir, old_id, cwd)
    }

    #[test]
    fn claude_entry_uuid_finds_row_by_uuid_and_by_alignment() {
        let (home, cwd_dir, old_id, cwd) = claude_fixture("uuid");
        let home_text = home.to_string_lossy().to_string();
        let found = claude_entry_uuid(&home_text, &cwd, &old_id, "u2", &[], 0).unwrap();
        assert_eq!(found, "u2");
        let found = claude_entry_uuid(
            &home_text,
            &cwd,
            &old_id,
            "not-in-transcript",
            &["first".to_string(), "second".to_string()],
            1,
        )
        .unwrap();
        assert_eq!(found, "u2");
        assert!(claude_entry_uuid(
            &home_text,
            &cwd,
            "not-a-uuid",
            "u1",
            &[],
            0
        )
        .is_err());
        fs::remove_dir_all(home).ok();
        fs::remove_dir_all(cwd_dir).ok();
    }

    #[test]
    fn rewind_claude_transcript_cuts_and_rewrites_session_id() {
        let (home, cwd_dir, old_id, cwd) = claude_fixture("rewind");
        let home_text = home.to_string_lossy().to_string();
        let new_id = "22222222-2222-4222-8222-222222222222";
        let target = rewind_claude_transcript(&home_text, &cwd, &old_id, "u2", new_id, &[], 0).unwrap();
        assert_eq!(target, new_id);
        let path = crate::agent_session::transcript_path_for(&home_text, &cwd, new_id).unwrap();
        let body = fs::read_to_string(&path).unwrap();
        let values: Vec<serde_json::Value> = body
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(values.len(), 2);
        assert_eq!(values[0]["uuid"], "u1");
        assert_eq!(values[1]["uuid"], "a1");
        assert!(values.iter().all(|value| value["sessionId"] == new_id));

        // Cutting before the first prompt has nothing before it.
        let err = rewind_claude_transcript(&home_text, &cwd, &old_id, "u1", new_id, &[], 0).unwrap_err();
        assert!(err.contains("nothing before"));
        assert!(rewind_claude_transcript(&home_text, &cwd, &old_id, "u2", "bad-id", &[], 0).is_err());
        fs::remove_dir_all(home).ok();
        fs::remove_dir_all(cwd_dir).ok();
    }

    #[test]
    fn align_prompt_position_skips_unmatched_and_keeps_order() {
        let values = vec![
            serde_json::json!({"type":"user","message":{"role":"user","content":"one"}}),
            serde_json::json!({"type":"assistant","message":{"role":"assistant","content":"x"}}),
            serde_json::json!({"type":"user","message":{"role":"user","content":[{"type":"text","text":"one"}]}}),
            serde_json::json!({"type":"user","message":{"role":"user","content":"two"}}),
        ];
        let texts = vec!["one".to_string(), "missing".to_string(), "one".to_string(), "two".to_string()];
        assert_eq!(align_prompt_position(&values, &texts, 0), Some(0));
        assert_eq!(align_prompt_position(&values, &texts, 1), None);
        assert_eq!(align_prompt_position(&values, &texts, 2), Some(2));
        assert_eq!(align_prompt_position(&values, &texts, 3), Some(3));
        assert_eq!(align_prompt_position(&values, &texts, 9), None);
    }
}
