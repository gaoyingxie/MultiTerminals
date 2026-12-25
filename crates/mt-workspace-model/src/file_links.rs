//! Finding file paths in terminal output, and turning one into a path on disk.
//!
//! Pure port of `src/shared/file-links.ts`. Deliberately dependency-light and
//! faithful to the JS implementation, including:
//!   - UTF-16 `startIndex`/`endIndex`/`displayText` ranges (JavaScript string
//!     offsets), so consumers get the exact same numbers as the renderer did;
//!   - JSON-compatible camelCase field names on the returned structs;
//!   - ASCII `[0-9]` digits in regexes (Rust `\d` would accept Unicode digits,
//!     JavaScript `\d` does not).

use regex::Regex;
use serde::{Deserialize, Serialize};
use crate::StaticRegex;

use crate::utf16::{
    byte_to_utf16, is_js_whitespace, js_trim, js_trim_end, js_ws_class, utf16_len, utf16_slice,
    utf16_slice_from,
};

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// A path-shaped run of characters found in a line, before it means anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedLink {
    /// The path as written, with `:line:col` already stripped off.
    pub path_text: String,
    pub line: Option<i64>,
    pub column: Option<i64>,
    /// Half-open `[start_index, end_index)` into the line (UTF-16 units).
    pub start_index: usize,
    pub end_index: usize,
    /// Exactly the characters the range covers, punctuation and all.
    pub display_text: String,
}

/// A parsed link that has been turned into a path on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedLink {
    pub absolute_path: String,
    pub line: Option<i64>,
    pub column: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RootKind {
    Windows,
    Unc,
    Posix,
}

/// How an absolute path is spelled, plus the two derived facts callers need.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedPath {
    pub normalized: String,
    pub comparison_key: String,
    pub root_kind: RootKind,
}

/// A link candidate that resolves, plus where it sits in the line it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocatedFileLink {
    pub absolute_path: String,
    pub line: Option<i64>,
    pub column: Option<i64>,
    pub start_index: usize,
    pub end_index: usize,
    pub display_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// The screen element's box, as `getBoundingClientRect` answers it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ScreenBox {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

/// The terminal's grid, and how far the viewport is scrolled into the buffer.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grid {
    pub cols: f64,
    pub rows: f64,
    pub viewport_y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Cell {
    pub x: f64,
    pub y: f64,
}

// ---------------------------------------------------------------------------
// Regexes (lazy compiled once)
// ---------------------------------------------------------------------------

static RE_WINDOWS_DRIVE: StaticRegex = StaticRegex::new(|| Regex::new(r"^([A-Za-z]):[\\/]*(.*)$").ok());
static RE_UNC: StaticRegex = StaticRegex::new(|| Regex::new(r"^(?:\\\\|//)([^\\/]+)[\\/]+([^\\/]+)(?:[\\/]*(.*))?$").ok());
static RE_TILDE_PREFIX: StaticRegex = StaticRegex::new(|| Regex::new(r"^~[\\/]").ok());

static RE_FILE_LINK_LOCATION: StaticRegex = StaticRegex::new(|| Regex::new(r"^(.*?)(?::([0-9]+)(?:-([0-9]+))?)?(?::([0-9]+))?$").ok());

static RE_SLASHES_ONLY: StaticRegex = StaticRegex::new(|| Regex::new(r"^[\\/]+$").ok());
static RE_TILDE_SLASH_ONLY: StaticRegex = StaticRegex::new(|| Regex::new(r"^~[\\/]$").ok());
static RE_DRIVE_SLASH_ONLY: StaticRegex = StaticRegex::new(|| Regex::new(r"^[A-Za-z]:[\\/]$").ok());
static RE_CAN_KEEP_TRAILING: StaticRegex = StaticRegex::new(|| Regex::new(r"^(?:~[\\/]|[\\/]|[A-Za-z]:[\\/])").ok());
static RE_LEADING_SLASH_SPACE: StaticRegex = StaticRegex::new(|| Regex::new(&format!(r"^[\\/]{}", js_ws_class())).ok());
static RE_ENDS_WITH_SEPARATOR: StaticRegex = StaticRegex::new(|| Regex::new(r"[\\/]$").ok());

// The TypeScript regex allowed only ASCII in the path tail, which silently
// dropped CJK filenames (`src/中文.ts`) that are common on Windows. Keep the
// path-start rules identical, but accept Unicode letters/numbers in the tail.
static RE_LOCAL_PATH: StaticRegex = StaticRegex::new(|| {
    Regex::new(
        r"(?:~[\\/]|[\\/]|\.{1,2}[\\/]|[A-Za-z]:[\\/]|[A-Za-z0-9._-]+[\\/])[A-Za-z0-9._~\-/%+@\\()\[\]\p{L}\p{N}]*(?::[0-9]+(?:-[0-9]+)?)?(?::[0-9]+)?",
    ).ok()
});

static RE_SPACED_PATH: StaticRegex = StaticRegex::new(|| {
    Regex::new(
        r#"(?:~[\\/]|[\\/]|\.{1,2}[\\/]|[A-Za-z]:[\\/]|[A-Za-z0-9._-]+[\\/])[^()\[\]{}'",;<>|`\r\n]+(?::[0-9]+(?:-[0-9]+)?)?(?::[0-9]+)?"#,
    ).ok()
});

static RE_URI_PREFIX_CHAR: StaticRegex = StaticRegex::new(|| Regex::new(r"^[A-Za-z0-9+./:-]$").ok());
static RE_URI_SCHEME_TAIL: StaticRegex = StaticRegex::new(|| Regex::new(r"[A-Za-z][A-Za-z0-9+.-]*:(?://)?$").ok());

/// The JS lookahead `(?=\s+|$)` is not supported by the `regex` crate; the
/// whitespace run is captured instead and its start is the extension end.
static RE_SPACED_PATH_EXTENSION_END: StaticRegex = StaticRegex::new(|| {
    Regex::new(&format!(r"\.[A-Za-z0-9_+-]+(?::[0-9]+(?:-[0-9]+)?)?(?::[0-9]+)?({}+|$)", js_ws_class())).ok()
});
static RE_SPACED_PATH_EXTENSION_TAIL: StaticRegex = StaticRegex::new(|| {
    Regex::new(r"\.[A-Za-z0-9_+-]+(?::[0-9]+(?:-[0-9]+)?)?(?::[0-9]+)?$").ok()
});
static RE_PATH_START: StaticRegex = StaticRegex::new(|| {
    Regex::new(&format!(r"(?:^|{})(?:~[\\/]|[\\/]|\.{{1,2}}[\\/]|[A-Za-z]:[\\/])", js_ws_class())).ok()
});
static RE_WHITESPACE_RUN: StaticRegex = StaticRegex::new(|| Regex::new(&format!("{}+", js_ws_class())).ok());
static RE_WORD_TOKEN: StaticRegex = StaticRegex::new(|| Regex::new(&format!("[^{}()\\[\\]{{}}'\",;<>|`]+", js_ws_class())).ok());
static RE_BARE_FILENAME: StaticRegex = StaticRegex::new(|| Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9._+-]*$").ok());
static RE_DIGITS_ONLY: StaticRegex = StaticRegex::new(|| Regex::new(r"^[0-9]+$").ok());

static RE_IMAGE_SCHEME: StaticRegex = StaticRegex::new(|| Regex::new(r"(?i)^([a-z][a-z0-9+.-]+):").ok());
static RE_FILE_DRIVE_AFTER_SLASH: StaticRegex = StaticRegex::new(|| Regex::new(r"^/[A-Za-z]:([\\/]|$)").ok());
static RE_FILE_DRIVE_HOST: StaticRegex = StaticRegex::new(|| Regex::new(r"^[A-Za-z]:$").ok());
static RE_DISPLAYABLE_IMAGE: StaticRegex = StaticRegex::new(|| Regex::new(r"(?i)\.(?:png|jpe?g|gif|webp|bmp|avif|svg|ico)$").ok());

// ---------------------------------------------------------------------------
// Normalizing a path
// ---------------------------------------------------------------------------

/// Split on either separator, dropping empties and `.`. `..` is kept.
fn path_segments(path_value: &str) -> Vec<String> {
    path_value
        .split(['/', '\\'])
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .map(str::to_string)
        .collect()
}

/// Resolve `..` against what came before it, never climbing past the start.
fn collapse_segments(segments: Vec<String>) -> Vec<String> {
    let mut stack = Vec::new();
    for segment in segments {
        if segment == ".." {
            stack.pop();
            continue;
        }
        stack.push(segment);
    }
    stack
}

struct AbsoluteParts {
    root_kind: RootKind,
    /// `C:`, `//server/share`, or `''` for POSIX (root is the leading `/`).
    root: String,
    segments: Vec<String>,
}

fn parse_absolute(path_value: &str) -> Option<AbsoluteParts> {
    if let Some(caps) = RE_WINDOWS_DRIVE.captures(path_value) {
        let letter = caps.get(1)?.as_str().chars().next()?.to_ascii_uppercase();
        let rest = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        return Some(AbsoluteParts {
            root_kind: RootKind::Windows,
            root: format!("{letter}:"),
            segments: collapse_segments(path_segments(rest)),
        });
    }

    if let Some(caps) = RE_UNC.captures(path_value) {
        let server = caps.get(1)?.as_str();
        let share = caps.get(2)?.as_str();
        let rest = caps.get(3).map(|m| m.as_str()).unwrap_or("");
        return Some(AbsoluteParts {
            root_kind: RootKind::Unc,
            root: format!("//{server}/{share}"),
            segments: collapse_segments(path_segments(rest)),
        });
    }

    if path_value.starts_with('/') {
        return Some(AbsoluteParts {
            root_kind: RootKind::Posix,
            root: String::new(),
            segments: collapse_segments(path_segments(path_value)),
        });
    }

    None
}

fn compose_absolute(parts: &AbsoluteParts, segments: &[String]) -> String {
    match parts.root_kind {
        RootKind::Posix => {
            if segments.is_empty() {
                "/".to_string()
            } else {
                format!("/{}", segments.join("/"))
            }
        }
        RootKind::Windows => {
            let tail = segments.join("/");
            if tail.is_empty() {
                format!("{}/", parts.root)
            } else {
                format!("{}/{}", parts.root, tail)
            }
        }
        RootKind::Unc => {
            let tail = segments.join("/");
            if tail.is_empty() {
                parts.root.clone()
            } else {
                format!("{}/{}", parts.root, tail)
            }
        }
    }
}

/// `None` for anything that is not absolute. Accepts `C:/…`, `C:…`,
/// `\\server\share\…`, `//server/share/…` and `/…`.
pub fn normalize_absolute_path(path_value: &str) -> Option<NormalizedPath> {
    let parts = parse_absolute(path_value)?;
    let normalized = compose_absolute(&parts, &parts.segments);
    let comparison_key = if parts.root_kind == RootKind::Posix {
        normalized.clone()
    } else {
        normalized.to_lowercase()
    };
    Some(NormalizedPath {
        normalized,
        comparison_key,
        root_kind: parts.root_kind,
    })
}

/// Guess a home directory from the shape of the cwd, for the `~/x` case.
fn infer_home_path_from_cwd(cwd: &str) -> Option<String> {
    let parts = parse_absolute(cwd)?;

    if parts.root_kind == RootKind::Windows {
        let users = parts.segments.first()?;
        let user = parts.segments.get(1)?;
        if users.is_empty() || user.is_empty() || users.to_lowercase() != "users" {
            return None;
        }
        return Some(format!("{}/{}/{}", parts.root, users, user));
    }

    if parts.root_kind == RootKind::Posix {
        let parent = parts.segments.first().map(String::as_str);
        let user = parts.segments.get(1).map(String::as_str);
        if let (Some(parent @ ("Users" | "home")), Some(user)) = (parent, user) {
            if !user.is_empty() {
                return Some(format!("/{parent}/{user}"));
            }
        }
        if parent == Some("root") {
            return Some("/root".to_string());
        }
    }

    None
}

/// Put `relative_path` at the end of `base_path`, keeping the root's shape.
fn join_absolute_path(base_path: &str, relative_path: &str) -> Option<String> {
    let base = parse_absolute(base_path)?;
    let mut all = base.segments.clone();
    all.extend(path_segments(relative_path));
    let segments = collapse_segments(all);
    Some(compose_absolute(&base, &segments))
}

fn resolve_tilde_path(path_value: &str, cwd: &str, home: Option<&str>) -> Option<String> {
    if !RE_TILDE_PREFIX.is_match(path_value) {
        return None;
    }
    let root = home.and_then(|h| {
        let trimmed = js_trim(h);
        if trimmed.is_empty() {
            None
        } else {
            normalize_absolute_path(trimmed).map(|p| p.normalized)
        }
    });
    let resolved_home = root.or_else(|| infer_home_path_from_cwd(cwd))?;
    join_absolute_path(&resolved_home, &path_value[2..])
}

// ---------------------------------------------------------------------------
// The trailing `:line:col` convention
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct LocationParse {
    path_text: String,
    line: Option<i64>,
    column: Option<i64>,
}

/// Split `a/b.ts:12:5` into its path and its location.
///
/// The head is lazy, so the LAST two `:digits` groups win. `:91-95` is a range:
/// consumed as one token but reported at its first line.
fn parse_file_link_location(value: &str) -> Option<LocationParse> {
    let caps = RE_FILE_LINK_LOCATION.captures(value)?;
    let path_text = caps.get(1)?.as_str().to_string();
    if path_text.is_empty() {
        return None;
    }

    let line = caps
        .get(2)
        .map(|m| m.as_str().parse::<i64>().unwrap_or(i64::MAX));
    let column = caps
        .get(4)
        .map(|m| m.as_str().parse::<i64>().unwrap_or(i64::MAX));

    if line.map(|v| v < 1).unwrap_or(false) || column.map(|v| v < 1).unwrap_or(false) {
        return None;
    }
    Some(LocationParse {
        path_text,
        line,
        column,
    })
}

/// Whether a path may keep its trailing separator.
fn can_keep_trailing_separator(path_text: &str) -> bool {
    if RE_SLASHES_ONLY.is_match(path_text)
        || RE_TILDE_SLASH_ONLY.is_match(path_text)
        || RE_DRIVE_SLASH_ONLY.is_match(path_text)
    {
        return false;
    }
    RE_CAN_KEEP_TRAILING.is_match(path_text)
}

/// A bare `\.claude.json` is escaped prose or a drive-root fragment, not an
/// absolute path. A UNC share starts with two backslashes and is left alone.
fn starts_with_single_backslash(path_text: &str) -> bool {
    path_text.starts_with('\\') && !path_text.starts_with("\\\\")
}

/// `20/20`, `2024/01/02`: a ratio or date, not a workspace path.
fn is_numeric_relative_fragment(path_text: &str) -> bool {
    if path_text.starts_with('/')
        || path_text.starts_with('\\')
        || path_text.starts_with('~')
        || RE_WINDOWS_DRIVE.is_match(path_text)
    {
        return false;
    }
    let mut segments = 0usize;
    for segment in path_text.split(['/', '\\']).filter(|s| !s.is_empty()) {
        if !segment.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        segments += 1;
    }
    segments >= 2
}

/// The final gate before a candidate is allowed to be a path at all.
fn parse_explicit_file_link_target(value: &str) -> Option<LocationParse> {
    let parsed = parse_file_link_location(value)?;

    // A leading `/` followed by a space is the start of a sentence in a comment.
    if RE_LEADING_SLASH_SPACE.is_match(&parsed.path_text) {
        return None;
    }

    if starts_with_single_backslash(&parsed.path_text)
        || is_numeric_relative_fragment(&parsed.path_text)
    {
        return None;
    }

    if RE_ENDS_WITH_SEPARATOR.is_match(&parsed.path_text) {
        let has_location = parsed.line.is_some() || parsed.column.is_some();
        if has_location || !can_keep_trailing_separator(&parsed.path_text) {
            return None;
        }
    }

    Some(parsed)
}

// ---------------------------------------------------------------------------
// Scanning a line for candidates
// ---------------------------------------------------------------------------

const LEADING_TRIM_CHARS: &[char] = &['(', '[', '{', '"', '\''];
const TRAILING_TRIM_CHARS: &[char] = &[')', ']', '}', '"', '\'', ',', ';', '.'];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Range {
    text: String,
    start_index: usize,
    end_index: usize,
}

fn trim_boundary_punctuation(value: &str, start_index: usize) -> Option<Range> {
    let chars: Vec<char> = value.chars().collect();
    let mut start = 0usize;
    let mut end = chars.len();
    while start < end && LEADING_TRIM_CHARS.contains(&chars[start]) {
        start += 1;
    }
    while end > start && TRAILING_TRIM_CHARS.contains(&chars[end - 1]) {
        end -= 1;
    }
    if start >= end {
        return None;
    }
    let start_units: usize = chars[..start].iter().map(|c| c.len_utf16()).sum();
    let end_units: usize = chars[..end].iter().map(|c| c.len_utf16()).sum();
    let text: String = chars[start..end].iter().collect();
    Some(Range {
        text,
        start_index: start_index + start_units,
        end_index: start_index + end_units,
    })
}

fn ranges_matching(line_text: &str, regex: &StaticRegex) -> Vec<Range> {
    let mut out = Vec::new();
    for mat in regex.find_iter(line_text) {
        let start = byte_to_utf16(line_text, mat.start());
        if let Some(trimmed) = trim_boundary_punctuation(mat.as_str(), start) {
            out.push(trimmed);
        }
    }
    out
}

fn to_parsed_link(range: &Range) -> Option<ParsedLink> {
    let parsed = parse_explicit_file_link_target(&range.text)?;
    Some(ParsedLink {
        path_text: parsed.path_text,
        line: parsed.line,
        column: parsed.column,
        start_index: range.start_index,
        end_index: range.end_index,
        display_text: range.text.clone(),
    })
}

fn has_path_separator(text: &str) -> bool {
    text.contains('/') || text.contains('\\')
}

/// Whitespace, and later on the same run, a separator: prose broke to a new path.
fn has_separator_after_whitespace(text: &str) -> bool {
    let mut saw_whitespace = false;
    for ch in text.chars() {
        if is_js_whitespace(ch) {
            saw_whitespace = true;
            continue;
        }
        if saw_whitespace && (ch == '/' || ch == '\\') {
            return true;
        }
    }
    false
}

fn has_internal_whitespace_before_trimmed_end(text: &str) -> bool {
    js_trim_end(text).chars().any(is_js_whitespace)
}

/// Nothing but whitespace follows: the path was the last thing on the line.
fn is_at_trimmed_line_end(line_text: &str, end_index: usize) -> bool {
    js_trim(utf16_slice_from(line_text, end_index)).is_empty()
}

/// A quote closes a spaced path even when prose follows it:
/// `"C:/Program Files/a b.txt" 完成`.
fn is_at_quoted_boundary(line_text: &str, end_index: usize) -> bool {
    matches!(
        utf16_slice_from(line_text, end_index).chars().next(),
        Some('"') | Some('\'')
    )
}

/// A `/` or `\` directly after a word character is prose punctuation
/// (`中文/词组`), not the start of an absolute path. The Unicode tail added
/// for CJK filenames made that fragment match from the slash onward.
fn range_starts_inside_word(line_text: &str, range: &Range) -> bool {
    if !range.text.starts_with('/') && !range.text.starts_with('\\') {
        return false;
    }
    utf16_slice(line_text, 0, range.start_index)
        .chars()
        .next_back()
        .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
}

/// Internal whitespace AND a filename-looking tail — i.e. prose followed by a file.
fn has_spaced_path_extension(text: &str) -> bool {
    let range = Range {
        text: text.to_string(),
        start_index: 0,
        end_index: utf16_len(text),
    };
    let trimmed_range = trim_spaced_path_trailing_prose(&range);
    let trimmed = js_trim_end(&trimmed_range.text);
    trimmed.chars().any(is_js_whitespace) && RE_SPACED_PATH_EXTENSION_TAIL.is_match(trimmed)
}

fn get_immediate_uri_prefix(line_text: &str, end_index: usize) -> String {
    let units: Vec<u16> = line_text.encode_utf16().collect();
    let mut start = end_index.min(units.len());
    while start > 0 {
        let unit = units[start - 1];
        let ch = char::from_u32(unit as u32).unwrap_or('\u{fffd}');
        if RE_URI_PREFIX_CHAR.is_match(&ch.to_string()) {
            start -= 1;
        } else {
            break;
        }
    }
    utf16_slice(line_text, start, end_index.min(units.len()))
}

/// Whether this range sits inside something that already has a scheme.
fn is_inside_uri_scheme(line_text: &str, range: &Range) -> bool {
    if range.text.contains("://") {
        return true;
    }
    let prefix = get_immediate_uri_prefix(line_text, range.start_index);
    RE_URI_SCHEME_TAIL.is_match(&prefix)
        && (prefix.ends_with("://") || range.text.starts_with("//"))
}

/// How many times a path starts in this text — 2 means two paths got glued.
fn count_path_starts(text: &str) -> usize {
    RE_PATH_START.find_iter(text).count()
}

/// Cut a whitespace-tolerant match back to its last file-looking tail.
fn trim_spaced_path_trailing_prose(range: &Range) -> Range {
    let mut selected: Option<String> = None;

    for caps in RE_SPACED_PATH_EXTENSION_END.captures_iter(&range.text) {
        let Some(full) = caps.get(0) else { continue };
        let end = match caps.get(1) {
            Some(ws) => ws.start(),
            None => full.end(),
        };
        let text = &range.text[..end];
        if count_path_starts(text) > 1 {
            continue;
        }
        let take = if end < range.text.len() || selected.is_none() {
            true
        } else {
            let selected_len = selected.as_ref().map(|s| s.len()).unwrap_or(0);
            let tail = &range.text[selected_len..end];
            tail.contains('/') || tail.contains('\\')
        };
        if take {
            selected = Some(text.to_string());
        }
    }

    match selected {
        None => range.clone(),
        Some(text) => {
            let end_index = range.start_index + utf16_len(&text);
            Range {
                text,
                start_index: range.start_index,
                end_index,
            }
        }
    }
}

fn trim_trailing_whitespace(range: &Range) -> Range {
    let text = js_trim_end(&range.text).to_string();
    let end_index = range.start_index + utf16_len(&text);
    Range {
        text,
        start_index: range.start_index,
        end_index,
    }
}

/// Every prefix of the match that ends at a whitespace run.
fn build_line_ending_spaced_path_prefix_ranges(range: &Range) -> Vec<Range> {
    let mut ranges = Vec::new();
    for mat in RE_WHITESPACE_RUN.find_iter(&range.text) {
        let text = js_trim_end(&range.text[..mat.start()]);
        if text.contains(' ') {
            ranges.push(Range {
                text: text.to_string(),
                start_index: range.start_index,
                end_index: range.start_index + utf16_len(text),
            });
        }
    }
    ranges.reverse();
    ranges
}

// ---------------------------------------------------------------------------
// Claimed-range bookkeeping
// ---------------------------------------------------------------------------

fn merge_ranges(ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    if ranges.len() <= 1 {
        return ranges;
    }
    let mut sorted = ranges;
    sorted.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)));
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for range in sorted {
        match merged.last_mut() {
            Some(last) if range.0 <= last.1 => {
                if range.1 > last.1 {
                    last.1 = range.1;
                }
            }
            _ => merged.push(range),
        }
    }
    merged
}

/// Binary search over a list kept sorted by start.
fn range_overlaps(range: &Range, claimed: &[(usize, usize)]) -> bool {
    let mut low = 0usize;
    let mut high = claimed.len();
    while low < high {
        let mid = (low + high) / 2;
        if claimed[mid].0 < range.end_index {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    if low == 0 {
        return false;
    }
    let previous = claimed[low - 1];
    previous.1 > range.start_index
}

fn claim_range(claimed: &mut Vec<(usize, usize)>, range: (usize, usize)) {
    if let Some(last) = claimed.last() {
        if last.0 <= range.0 {
            claimed.push(range);
            return;
        }
    } else {
        claimed.push(range);
        return;
    }
    let mut low = 0usize;
    let mut high = claimed.len();
    while low < high {
        let mid = (low + high) / 2;
        if claimed[mid].0 <= range.0 {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    claimed.insert(low, range);
}

// ---------------------------------------------------------------------------
// Bare filenames
// ---------------------------------------------------------------------------

const EXTENSIONLESS_FILENAMES: &[&str] = &[
    "Makefile",
    "Dockerfile",
    "Rakefile",
    "Gemfile",
    "Procfile",
    "LICENSE",
    "README",
    "CHANGELOG",
    "AUTHORS",
    "NOTICE",
    "CONTRIBUTING",
];

/// A "filename" longer than this is a minified blob or a hash, not a file.
const MAX_BARE_FILENAME_TOKEN_LENGTH: usize = 120;

fn looks_like_filename(token: &str) -> bool {
    let len = utf16_len(token);
    if !(2..=100).contains(&len) {
        return false;
    }
    if !RE_BARE_FILENAME.is_match(token) {
        return false;
    }
    if RE_DIGITS_ONLY.is_match(token) {
        return false;
    }
    if token.contains('.') {
        return !token.chars().all(|c| c == '.');
    }
    EXTENSIONLESS_FILENAMES.contains(&token)
}

/// Last pass, into the gaps the path passes left behind.
fn detect_bare_filename_links(line_text: &str, claimed: &[(usize, usize)]) -> Vec<ParsedLink> {
    let mut links = Vec::new();
    for range in ranges_matching(line_text, &RE_WORD_TOKEN) {
        if range_overlaps(&range, claimed) {
            continue;
        }
        if utf16_len(&range.text) > MAX_BARE_FILENAME_TOKEN_LENGTH {
            continue;
        }
        let Some(link) = to_parsed_link(&range) else {
            continue;
        };
        if !looks_like_filename(&link.path_text) {
            continue;
        }
        links.push(link);
    }
    links
}

// ---------------------------------------------------------------------------
// The two passes
// ---------------------------------------------------------------------------

fn detect_spaced_local_path_links(
    line_text: &str,
    include_hover_candidates: bool,
) -> Vec<ParsedLink> {
    let mut links = Vec::new();
    let mut claimed: Vec<(usize, usize)> = Vec::new();
    let ranges = ranges_matching(line_text, &RE_SPACED_PATH);

    // In the TypeScript source all three SPACED_*_REGEX constants alias the
    // same RegExp object (`const X = SPACED_PATH_REGEX`), so every
    // `regex === SPACED_*_REGEX` test is true on every iteration: the three
    // predicates AND together, and the hover prefix branch always fires. This
    // reproduces that exact behaviour rather than the apparent intent.
    for range in &ranges {
        if range_starts_inside_word(line_text, range) {
            continue;
        }
        let line_ending = has_separator_after_whitespace(&range.text)
            && is_at_trimmed_line_end(line_text, range.end_index);
        let quoted_ending = is_at_quoted_boundary(line_text, range.end_index);
        let accepted = has_spaced_path_extension(&range.text)
            && has_internal_whitespace_before_trimmed_end(&range.text)
            && (line_ending || quoted_ending);
        if !accepted {
            continue;
        }
        if range_overlaps(range, &claimed) || is_inside_uri_scheme(line_text, range) {
            continue;
        }

        let raw_candidates: Vec<Range> = if include_hover_candidates {
            let mut all = vec![range.clone()];
            all.extend(build_line_ending_spaced_path_prefix_ranges(range));
            all
        } else {
            vec![range.clone()]
        };
        let candidates: Vec<ParsedLink> = raw_candidates
            .iter()
            .map(|candidate| {
                let trimmed_ws = trim_trailing_whitespace(candidate);
                trim_spaced_path_trailing_prose(&trimmed_ws)
            })
            .filter_map(|candidate| to_parsed_link(&candidate))
            .collect();

        if let Some(link) = candidates.first() {
            for candidate in &candidates {
                links.push(candidate.clone());
            }
            claim_range(&mut claimed, (link.start_index, link.end_index));
        }
    }
    links
}

fn detect_local_path_links(line_text: &str, include_hover_candidates: bool) -> Vec<ParsedLink> {
    if !has_path_separator(line_text) {
        return Vec::new();
    }

    let mut links = Vec::new();
    let spaced_links = detect_spaced_local_path_links(line_text, include_hover_candidates);
    let spaced_ranges = merge_ranges(
        spaced_links
            .iter()
            .map(|link| (link.start_index, link.end_index))
            .collect(),
    );
    for link in spaced_links {
        links.push(link);
    }

    for range in ranges_matching(line_text, &RE_LOCAL_PATH) {
        // Normally a text run the spaced pass already claimed is skipped. The
        // hover pass does NOT skip it: both readings are offered and the
        // existence check votes.
        if !include_hover_candidates && range_overlaps(&range, &spaced_ranges) {
            continue;
        }
        if is_inside_uri_scheme(line_text, &range) {
            continue;
        }
        if !has_path_separator(&range.text) {
            continue;
        }
        if range_starts_inside_word(line_text, &range) {
            continue;
        }
        if let Some(link) = to_parsed_link(&range) {
            links.push(link);
        }
    }

    links.sort_by(|a, b| {
        a.start_index
            .cmp(&b.start_index)
            .then(b.end_index.cmp(&a.end_index))
    });
    links
}

fn assemble_file_links(line_text: &str, include_hover_candidates: bool) -> Vec<ParsedLink> {
    let path_links = detect_local_path_links(line_text, include_hover_candidates);
    let claimed = merge_ranges(
        path_links
            .iter()
            .map(|link| (link.start_index, link.end_index))
            .collect(),
    );
    let word_links = detect_bare_filename_links(line_text, &claimed);
    let mut out = path_links;
    out.extend(word_links);
    out
}

/// Paths and filenames this line names, in reading order.
pub fn extract_file_links(line_text: &str) -> Vec<ParsedLink> {
    assemble_file_links(line_text, false)
}

/// The same, plus the extra guesses only a hover can justify.
pub fn extract_file_link_candidates(line_text: &str) -> Vec<ParsedLink> {
    assemble_file_links(line_text, true)
}

// ---------------------------------------------------------------------------
// Turning a candidate into a path on this machine
// ---------------------------------------------------------------------------

fn resolve_path(path_text: &str, cwd: &str, home: Option<&str>) -> Option<String> {
    if RE_TILDE_PREFIX.is_match(path_text) {
        return resolve_tilde_path(path_text, cwd, home);
    }
    if let Some(normalized) = normalize_absolute_path(path_text) {
        return Some(normalized.normalized);
    }
    join_absolute_path(cwd, path_text)
}

/// Where a candidate points, or `None` when it cannot point anywhere.
pub fn resolve_file_link(
    parsed: &ParsedLink,
    cwd: &str,
    home: Option<&str>,
) -> Option<ResolvedLink> {
    let absolute_path = resolve_path(&parsed.path_text, cwd, home)?;
    Some(ResolvedLink {
        absolute_path,
        line: parsed.line,
        column: parsed.column,
    })
}

/// Every path-shaped run in one line that resolves to an absolute path.
pub fn resolve_file_links(line_text: &str, cwd: &str, home: Option<&str>) -> Vec<LocatedFileLink> {
    let mut links = Vec::new();
    for parsed in extract_file_links(line_text) {
        let Some(resolved) = resolve_file_link(&parsed, cwd, home) else {
            continue;
        };
        links.push(LocatedFileLink {
            absolute_path: resolved.absolute_path,
            line: resolved.line,
            column: resolved.column,
            start_index: parsed.start_index,
            end_index: parsed.end_index,
            display_text: parsed.display_text,
        });
    }
    links
}

// ---------------------------------------------------------------------------
// An `![](src)` in a rendered answer
// ---------------------------------------------------------------------------

/// Strip the angle brackets markdown allows around a destination with spaces.
fn unbracket(source: &str) -> String {
    let text = js_trim(source);
    if !text.starts_with('<') || !text.ends_with('>') {
        return text.to_string();
    }
    js_trim(&text[1..text.len() - 1]).to_string()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Percent-decoding, without throwing on a path that is not a URL.
fn decode_image_path(text: &str) -> String {
    if !text.contains('%') {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return text.to_string();
            }
            match (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                (Some(hi), Some(lo)) => {
                    out.push(hi * 16 + lo);
                    i += 3;
                }
                _ => return text.to_string(),
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    match String::from_utf8(out) {
        Ok(decoded) => decoded,
        Err(_) => text.to_string(),
    }
}

/// The path a `file:` URL names, in the spelling the rest of the app speaks.
fn file_url_path(url: &str) -> Option<String> {
    let mut rest = url.get("file:".len()..).unwrap_or("");
    if let Some(cut) = rest.find(['?', '#']) {
        rest = &rest[..cut];
    }
    if rest.is_empty() {
        return None;
    }

    if !rest.starts_with("//") {
        return Some(decode_image_path(rest));
    }

    let authority = &rest[2..];
    let (host, tail) = match authority.find('/') {
        Some(slash) => (&authority[..slash], &authority[slash..]),
        None => (authority, ""),
    };
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        if RE_FILE_DRIVE_AFTER_SLASH.is_match(tail) {
            return Some(decode_image_path(&tail[1..]));
        }
        return Some(decode_image_path(if tail.is_empty() { "/" } else { tail }));
    }
    if RE_FILE_DRIVE_HOST.is_match(host) {
        return Some(decode_image_path(&format!("{host}{tail}")));
    }
    Some(decode_image_path(&format!("//{host}{tail}")))
}

/// The local file a markdown image source names, or `None` when it names none.
pub fn resolve_image_source(src: &str, cwd: &str, home: Option<&str>) -> Option<String> {
    let text = unbracket(src);
    if text.is_empty() {
        return None;
    }

    let mut path = text;
    if let Some(caps) = RE_IMAGE_SCHEME.captures(&path) {
        let scheme = caps.get(1)?.as_str();
        if !scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        path = file_url_path(&path)?;
    }
    if path.is_empty() {
        return None;
    }

    if path == "~" || RE_TILDE_PREFIX.is_match(&path) {
        let root = home.and_then(|h| {
            let trimmed = js_trim(h);
            if trimmed.is_empty() {
                None
            } else {
                normalize_absolute_path(trimmed).map(|p| p.normalized)
            }
        });
        let resolved_home = root.or_else(|| infer_home_path_from_cwd(cwd))?;
        let rest = path[1..].trim_start_matches(['/', '\\']);
        if rest.is_empty() {
            return Some(resolved_home);
        }
        return join_absolute_path(&resolved_home, rest);
    }

    resolve_path(&path, cwd, home)
}

/// Does this path name a picture the chat surface can show?
pub fn is_displayable_image_path(path: &str) -> bool {
    RE_DISPLAYABLE_IMAGE.is_match(path)
}

/// The BUFFER cell a pointer position names, or `None` when it names none.
///
/// Link ranges are in absolute buffer lines while the pointer is in viewport
/// cells; adding `viewport_y` is the whole conversion.
pub fn buffer_cell_at(pointer: Point, box_: ScreenBox, grid: Grid) -> Option<Cell> {
    if box_.width <= 0.0 || box_.height <= 0.0 {
        return None;
    }
    Some(Cell {
        x: (((pointer.x - box_.left) / box_.width) * grid.cols).floor() + 1.0,
        y: (((pointer.y - box_.top) / box_.height) * grid.rows).floor() + 1.0 + grid.viewport_y,
    })
}

#[cfg(test)]
mod regex_tests {
    use super::*;

    #[test]
    fn all_static_file_link_regexes_compile() {
        for re in [
            &RE_WINDOWS_DRIVE, &RE_UNC, &RE_TILDE_PREFIX, &RE_FILE_LINK_LOCATION,
            &RE_SLASHES_ONLY, &RE_TILDE_SLASH_ONLY, &RE_DRIVE_SLASH_ONLY, &RE_CAN_KEEP_TRAILING,
            &RE_LEADING_SLASH_SPACE, &RE_ENDS_WITH_SEPARATOR, &RE_LOCAL_PATH, &RE_SPACED_PATH,
            &RE_URI_PREFIX_CHAR, &RE_URI_SCHEME_TAIL, &RE_SPACED_PATH_EXTENSION_END,
            &RE_SPACED_PATH_EXTENSION_TAIL, &RE_PATH_START, &RE_WHITESPACE_RUN, &RE_WORD_TOKEN,
            &RE_BARE_FILENAME, &RE_DIGITS_ONLY, &RE_IMAGE_SCHEME, &RE_FILE_DRIVE_AFTER_SLASH,
            &RE_FILE_DRIVE_HOST, &RE_DISPLAYABLE_IMAGE,
        ] {
            assert!(re.is_compiled());
        }
    }

    #[test]
    fn rejects_numeric_ratios_and_escaped_dotfile_fragments() {
        assert!(extract_file_links("(20/20)").is_empty());
        assert!(extract_file_links("20/20").is_empty());
        assert!(extract_file_links("2024/01/02").is_empty());
        assert!(extract_file_links(r"\.claude.json").is_empty());
        assert!(extract_file_links(r"see \.claude.json now").is_empty());
    }

    #[test]
    fn rejects_slash_inside_a_cjk_phrase() {
        assert!(extract_file_links("带引号中文/行内代码路径点击").is_empty());
        assert!(extract_file_links("说明 带引号中文/行内代码路径点击 完成").is_empty());
        for sample in ["排查/修复已完成", "正文/图片下方", "绝对/中文引号", "DirectComposition/"] {
            assert!(extract_file_links(sample).is_empty(), "{sample} must stay plain");
        }
        let links = extract_file_links("src/中文文件.ts");
        assert_eq!(links.len(), 1, "{links:?}");
        assert_eq!(links[0].display_text, "src/中文文件.ts");
        let links = extract_file_links(
            r"C:\Users\gaoyingxie\Documents\高英协的笔记\H73\voxel-terrain-ppt\01-环境交互篇.pptx",
        );
        assert_eq!(links.len(), 1, "{links:?}");
        assert_eq!(
            links[0].display_text,
            r"C:\Users\gaoyingxie\Documents\高英协的笔记\H73\voxel-terrain-ppt\01-环境交互篇.pptx"
        );
    }

    #[test]
    fn keeps_quoted_spaced_windows_paths_whole() {
        let line = r#"打开 "C:\Program Files\高英协 的笔记\01-环境交互篇.pptx" 完成"#;
        let links = extract_file_links(line);
        assert_eq!(links.len(), 1, "{links:?}");
        assert_eq!(
            links[0].display_text,
            r"C:\Program Files\高英协 的笔记\01-环境交互篇.pptx"
        );
        assert_eq!(
            resolve_file_link(&links[0], "", Some(r"C:\Users\me"))
                .unwrap()
                .absolute_path,
            "C:/Program Files/高英协 的笔记/01-环境交互篇.pptx"
        );
    }

    #[test]
    fn keeps_dotfile_absolute_paths() {
        let path = r"C:\Users\gaoyingxie\.claude.json";
        let links = extract_file_links(path);
        assert_eq!(links.len(), 1, "{links:?}");
        assert_eq!(links[0].display_text, path);
        assert_eq!(links[0].path_text, path);
        assert_eq!(
            resolve_file_link(&links[0], "", Some(r"C:\Users\gaoyingxie"))
                .unwrap()
                .absolute_path,
            "C:/Users/gaoyingxie/.claude.json"
        );
    }

    #[test]
    fn quoted_relative_chinese_paths_still_extract() {
        let links = extract_file_links(r#"打开 "src/中文文件.ts:7" 完成"#);
        assert_eq!(links.len(), 1, "{links:?}");
        assert_eq!(links[0].path_text, "src/中文文件.ts");
        assert_eq!(links[0].line, Some(7));
    }
}
