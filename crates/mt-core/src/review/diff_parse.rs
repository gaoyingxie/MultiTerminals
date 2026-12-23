//! Standard unified diff parser with exact line tracking and per-file bounds.

use super::{ChangeOrigin, DiffLineKind, FileChangeKind, ReviewFile, ReviewHunk, ReviewLine};

/// Maximum parsed diff payload kept for a single file (512 KiB).
pub const MAX_FILE_DIFF_BYTES: usize = 512 * 1024;
/// Maximum parsed diff lines kept for a single file.
pub const MAX_FILE_DIFF_LINES: usize = 4_000;

struct FileBuilder {
    path: String,
    old_path: Option<String>,
    kind: FileChangeKind,
    additions: u32,
    deletions: u32,
    is_binary: bool,
    truncated: bool,
    hunks: Vec<ReviewHunk>,
    old_mode: Option<String>,
    new_mode: Option<String>,
    bytes_seen: usize,
    lines_seen: usize,
    cur_hunk: Option<HunkBuilder>,
}

struct HunkBuilder {
    header: String,
    old_start: u32,
    old_count: u32,
    new_start: u32,
    new_count: u32,
    old_line: u32,
    new_line: u32,
    old_rem: u32,
    new_rem: u32,
    lines: Vec<ReviewLine>,
}

impl FileBuilder {
    fn new(old_path: String, new_path: String) -> Self {
        let old = (old_path != new_path && !old_path.is_empty()).then_some(old_path);
        Self {
            path: new_path,
            old_path: old,
            kind: FileChangeKind::Modified,
            additions: 0,
            deletions: 0,
            is_binary: false,
            truncated: false,
            hunks: Vec::new(),
            old_mode: None,
            new_mode: None,
            bytes_seen: 0,
            lines_seen: 0,
            cur_hunk: None,
        }
    }

    fn flush_hunk(&mut self) {
        if let Some(h) = self.cur_hunk.take() {
            self.hunks.push(ReviewHunk {
                header: h.header,
                old_start: h.old_start,
                old_count: h.old_count,
                new_start: h.new_start,
                new_count: h.new_count,
                lines: h.lines,
            });
        }
    }

    fn finish(mut self) -> ReviewFile {
        self.flush_hunk();
        if matches!(self.kind, FileChangeKind::Modified) {
            if let (Some(om), Some(nm)) = (&self.old_mode, &self.new_mode) {
                let (ot, nt) = (om.get(..3).unwrap_or(""), nm.get(..3).unwrap_or(""));
                if !ot.is_empty() && !nt.is_empty() && ot != nt {
                    self.kind = FileChangeKind::TypeChanged;
                }
            }
        }
        ReviewFile {
            path: self.path,
            old_path: self.old_path,
            kind: self.kind,
            origin: ChangeOrigin::Uncommitted,
            additions: self.additions,
            deletions: self.deletions,
            is_binary: self.is_binary,
            truncated: self.truncated,
            diff_loaded: true,
            hunks: self.hunks,
        }
    }
}

/// Parse standard git unified diff bytes into structured [`ReviewFile`] records.
pub fn parse_unified_diff(raw: &[u8]) -> Vec<ReviewFile> {
    if raw.is_empty() {
        return Vec::new();
    }
    let lossy = String::from_utf8_lossy(raw);
    let body = lossy.strip_suffix('\n').unwrap_or(&lossy);

    let mut files: Vec<ReviewFile> = Vec::new();
    let mut current: Option<FileBuilder> = None;

    for raw_line in body.split('\n') {
        let line = raw_line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(done) = current.take() {
                files.push(done.finish());
            }
            let (old_p, new_p) = parse_diff_git_header(rest);
            current = Some(FileBuilder::new(old_p, new_p));
            continue;
        }
        let Some(file) = current.as_mut() else { continue };
        if file.truncated {
            continue;
        }
        if let Some(hunk) = parse_hunk_header(line) {
            file.flush_hunk();
            file.cur_hunk = Some(hunk);
            continue;
        }
        if file.cur_hunk.is_none() {
            parse_file_header_line(file, line);
            continue;
        }

        let next_bytes = file.bytes_seen.saturating_add(line.len().saturating_add(1));
        let next_lines = file.lines_seen.saturating_add(1);
        if next_bytes > MAX_FILE_DIFF_BYTES || next_lines > MAX_FILE_DIFF_LINES {
            file.truncated = true;
            continue;
        }

        let Some(hunk) = file.cur_hunk.as_mut() else { continue };
        let parsed = if let Some(rest) = line.strip_prefix('+') {
            let nl = hunk.new_line;
            hunk.new_line = nl.saturating_add(1);
            hunk.new_rem = hunk.new_rem.saturating_sub(1);
            file.additions = file.additions.saturating_add(1);
            Some(ReviewLine { kind: DiffLineKind::Add, old_line: None, new_line: Some(nl), text: rest.to_string() })
        } else if let Some(rest) = line.strip_prefix('-') {
            let ol = hunk.old_line;
            hunk.old_line = ol.saturating_add(1);
            hunk.old_rem = hunk.old_rem.saturating_sub(1);
            file.deletions = file.deletions.saturating_add(1);
            Some(ReviewLine { kind: DiffLineKind::Del, old_line: Some(ol), new_line: None, text: rest.to_string() })
        } else if let Some(rest) = line.strip_prefix(' ') {
            let (ol, nl) = (hunk.old_line, hunk.new_line);
            hunk.old_line = ol.saturating_add(1);
            hunk.new_line = nl.saturating_add(1);
            hunk.old_rem = hunk.old_rem.saturating_sub(1);
            hunk.new_rem = hunk.new_rem.saturating_sub(1);
            Some(ReviewLine { kind: DiffLineKind::Context, old_line: Some(ol), new_line: Some(nl), text: rest.to_string() })
        } else if line.starts_with('\\') {
            Some(ReviewLine { kind: DiffLineKind::NoNewline, old_line: None, new_line: None, text: line.to_string() })
        } else if line.is_empty() && hunk.old_rem > 0 && hunk.new_rem > 0 {
            let (ol, nl) = (hunk.old_line, hunk.new_line);
            hunk.old_line = ol.saturating_add(1);
            hunk.new_line = nl.saturating_add(1);
            hunk.old_rem = hunk.old_rem.saturating_sub(1);
            hunk.new_rem = hunk.new_rem.saturating_sub(1);
            Some(ReviewLine { kind: DiffLineKind::Context, old_line: Some(ol), new_line: Some(nl), text: String::new() })
        } else {
            None
        };

        if let Some(rec) = parsed {
            hunk.lines.push(rec);
            file.bytes_seen = next_bytes;
            file.lines_seen = next_lines;
        }
    }

    if let Some(done) = current {
        files.push(done.finish());
    }
    files
}

fn parse_file_header_line(file: &mut FileBuilder, line: &str) {
    if line.starts_with("new file mode ") {
        file.kind = FileChangeKind::Added;
    } else if line.starts_with("deleted file mode ") {
        file.kind = FileChangeKind::Deleted;
    } else if let Some(mode) = line.strip_prefix("old mode ") {
        file.old_mode = Some(mode.trim().to_string());
    } else if let Some(mode) = line.strip_prefix("new mode ") {
        file.new_mode = Some(mode.trim().to_string());
    } else if let Some(from) = line.strip_prefix("rename from ") {
        let decoded = unquote_git_path(from.trim());
        file.old_path = Some(decoded.clone());
        file.kind = FileChangeKind::Renamed { from: decoded };
    } else if let Some(to) = line.strip_prefix("rename to ") {
        file.path = unquote_git_path(to.trim());
    } else if let Some(raw) = line.strip_prefix("--- ").map(str::trim).filter(|s| *s != "/dev/null") {
        let clean = strip_ab_prefix(&unquote_git_path(raw), "a/");
        if matches!(file.kind, FileChangeKind::Deleted) {
            file.path = clean.clone();
        }
        if clean != file.path {
            file.old_path = Some(clean);
        }
    } else if let Some(raw) = line.strip_prefix("+++ ").map(str::trim).filter(|s| *s != "/dev/null") {
        file.path = strip_ab_prefix(&unquote_git_path(raw), "b/");
    } else if (line.starts_with("Binary files ") && line.ends_with(" differ"))
        || line == "GIT binary patch"
    {
        file.is_binary = true;
    }
}

fn parse_hunk_header(line: &str) -> Option<HunkBuilder> {
    let rest = line.strip_prefix("@@ ")?;
    let coords = rest.get(..rest.find(" @@")?)?;
    let mut parts = coords.split_whitespace();
    let (old_start, old_count) = parse_range(parts.next()?.strip_prefix('-')?)?;
    let (new_start, new_count) = parse_range(parts.next()?.strip_prefix('+')?)?;
    Some(HunkBuilder {
        header: line.to_string(),
        old_start,
        old_count,
        new_start,
        new_count,
        old_line: old_start,
        new_line: new_start,
        old_rem: old_count,
        new_rem: new_count,
        lines: Vec::new(),
    })
}

fn parse_range(spec: &str) -> Option<(u32, u32)> {
    match spec.split_once(',') {
        Some((s, c)) => Some((s.parse().ok()?, c.parse().ok()?)),
        None => Some((spec.parse().ok()?, 1)),
    }
}

fn parse_diff_git_header(rest: &str) -> (String, String) {
    let trimmed = rest.trim();
    if trimmed.starts_with('"') {
        if let Some((first, after)) = consume_quoted_token(trimmed) {
            let second_raw = after.trim_start();
            let second = consume_quoted_token(second_raw)
                .map(|(s, _)| s)
                .unwrap_or_else(|| unquote_git_path(second_raw));
            return (strip_ab_prefix(&first, "a/"), strip_ab_prefix(&second, "b/"));
        }
    }
    if let Some((left, right)) = trimmed.rsplit_once(" b/") {
        return (strip_ab_prefix(left, "a/"), right.to_string());
    }
    let mut parts = trimmed.splitn(2, ' ');
    let left = parts.next().unwrap_or("");
    let right = parts.next().unwrap_or(left);
    (strip_ab_prefix(left, "a/"), strip_ab_prefix(right, "b/"))
}

fn strip_ab_prefix(path: &str, prefix: &str) -> String {
    path.strip_prefix(prefix).unwrap_or(path).to_string()
}

pub(crate) fn unquote_git_path(raw: &str) -> String {
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        if let Some((decoded, _)) = consume_quoted_token(raw) {
            return decoded;
        }
    }
    raw.to_string()
}

fn consume_quoted_token(input: &str) -> Option<(String, &str)> {
    let bytes = input.as_bytes();
    if bytes.first().copied() != Some(b'"') {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                return Some((
                    String::from_utf8_lossy(&out).into_owned(),
                    input.get(i + 1..).unwrap_or(""),
                ));
            }
            b'\\' if i + 1 < bytes.len() => {
                i += 1;
                match bytes[i] {
                    b'\\' => out.push(b'\\'),
                    b'"' => out.push(b'"'),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'0'..=b'7' => {
                        let (mut val, mut digits) = (0u16, 0usize);
                        while i < bytes.len() && digits < 3 && (b'0'..=b'7').contains(&bytes[i]) {
                            val = val * 8 + u16::from(bytes[i] - b'0');
                            i += 1;
                            digits += 1;
                        }
                        out.push((val & 0xFF) as u8);
                        continue;
                    }
                    other => out.push(other),
                }
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    None
}
