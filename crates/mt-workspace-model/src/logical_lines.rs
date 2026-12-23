//! Pure parsing half of `src/renderer/file-links.ts`.
//!
//! The renderer file mixes pure buffer-line reconstruction (translating rows
//! with per-character buffer columns, joining soft-wrapped rows, proposing
//! hard-wrapped candidates, mapping logical indexes back to buffer ranges,
//! choosing the longest non-overlapping readings) with xterm DOM/IPC wiring.
//! This module contains only the pure half, operating on a small row model so
//! the GPUI terminal can feed it from whatever buffer representation it uses.
//!
//! All text offsets (`start_index`, `end_index`) are UTF-16 code units, exactly
//! like the JavaScript original.

use regex::Regex;
use std::collections::HashSet;
use crate::StaticRegex;

use crate::file_links::normalize_absolute_path;
use crate::utf16::{is_js_whitespace, js_ws_class, utf16_len, utf16_slice};

/// One cell of a terminal buffer row, as xterm's `IBufferCell` exposes it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BufferCell {
    /// `getChars()` — empty means a blank cell (rendered as a space).
    pub chars: String,
    /// `getWidth()` — 0 marks the tail half of a double-width character.
    pub width: u8,
}

impl BufferCell {
    pub fn new(chars: impl Into<String>, width: u8) -> Self {
        Self {
            chars: chars.into(),
            width,
        }
    }
}

/// One row of the terminal buffer (what `IBufferLine` exposes).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BufferRow {
    pub cells: Vec<BufferCell>,
    /// xterm's `isWrapped`: this row is a continuation of the previous one.
    pub is_wrapped: bool,
}

impl BufferRow {
    pub fn new(cells: Vec<BufferCell>, is_wrapped: bool) -> Self {
        Self { cells, is_wrapped }
    }

    /// A row made of one-cell-per-char ASCII/Unicode cells (width 1 each).
    pub fn from_text(text: &str, is_wrapped: bool) -> Self {
        Self {
            cells: text
                .chars()
                .map(|c| BufferCell::new(c.to_string(), 1))
                .collect(),
            is_wrapped,
        }
    }

    pub fn length(&self) -> usize {
        self.cells.len()
    }
}

/// Minimal buffer view these functions need (xterm's `buffer.active` shape).
pub trait Buffer {
    fn get_line(&self, y: usize) -> Option<&BufferRow>;
}

impl Buffer for [BufferRow] {
    fn get_line(&self, y: usize) -> Option<&BufferRow> {
        self.get(y)
    }
}

impl Buffer for Vec<BufferRow> {
    fn get_line(&self, y: usize) -> Option<&BufferRow> {
        self.get(y)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslatedRow {
    pub text: String,
    /// One more entry than there are UTF-16 code units in `text`: entry `i` is
    /// the buffer column of character `i`, and the last is the column just past
    /// the row.
    pub columns: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalRow {
    pub y: usize,
    pub text: String,
    /// The row's full text, before any trimming. Used for the fingerprint.
    pub source_text: String,
    pub columns: Vec<usize>,
    /// Offset of this row's text within the logical line (UTF-16 units).
    pub start_index: usize,
    pub is_wrapped: bool,
    pub line_length: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalLine {
    pub text: String,
    pub rows: Vec<LogicalRow>,
    pub fingerprint: String,
}

const MAX_SOFT_WRAPPED_ROWS: usize = 200;
const MAX_SOFT_WRAPPED_CHARS: usize = 6_000;
const MAX_HARD_WRAPPED_ROWS: usize = 8;

/// Translate one buffer row, keeping the column of every UTF-16 code unit.
pub fn translate_line_with_columns(line: &BufferRow) -> Option<TranslatedRow> {
    if line.cells.is_empty() {
        return Some(TranslatedRow {
            text: String::new(),
            columns: vec![0],
        });
    }

    let mut text = String::new();
    let mut columns: Vec<usize> = Vec::new();
    let mut end_column = 0usize;

    for x in 0..line.length() {
        let cell = line.cells.get(x)?;
        let width = cell.width;
        if width == 0 {
            continue;
        }
        let chars = if cell.chars.is_empty() {
            " "
        } else {
            cell.chars.as_str()
        };
        text.push_str(chars);
        // Every UTF-16 code unit of a character maps to the same cell.
        for _ in 0..utf16_len(chars) {
            columns.push(x);
        }
        end_column = x + width.max(1) as usize;
    }

    columns.push(end_column);
    Some(TranslatedRow { text, columns })
}

fn fingerprint_rows(rows: &[LogicalRow]) -> String {
    rows.iter()
        .map(|row| {
            format!(
                "{}:{}:{}:{}\0{}",
                row.y,
                if row.is_wrapped { 1 } else { 0 },
                row.line_length,
                row.source_text,
                row.text
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn to_logical_line(rows: Vec<LogicalRow>, text: String) -> LogicalLine {
    let fingerprint = fingerprint_rows(&rows);
    LogicalLine {
        text,
        rows,
        fingerprint,
    }
}

/// The rows the terminal wrapped FOR the program, joined into the line the user
/// sees. `buffer_line_number` is 1-based (xterm's `provideLinks` convention).
pub fn build_wrapped_logical_line(
    buffer: &dyn Buffer,
    buffer_line_number: usize,
) -> Option<LogicalLine> {
    let y = buffer_line_number.checked_sub(1)?;
    buffer.get_line(y)?;

    let mut start_y = y;
    let mut row_count = 1usize;
    while start_y > 0
        && buffer
            .get_line(start_y)
            .map(|line| line.is_wrapped)
            .unwrap_or(false)
    {
        if row_count >= MAX_SOFT_WRAPPED_ROWS {
            return None;
        }
        start_y -= 1;
        row_count += 1;
    }

    let mut end_y = y;
    while buffer
        .get_line(end_y + 1)
        .map(|line| line.is_wrapped)
        .unwrap_or(false)
    {
        if row_count >= MAX_SOFT_WRAPPED_ROWS {
            return None;
        }
        end_y += 1;
        row_count += 1;
    }

    let mut text = String::new();
    let mut rows: Vec<LogicalRow> = Vec::new();
    for row_y in start_y..=end_y {
        let line = buffer.get_line(row_y)?;
        let translated = translate_line_with_columns(line)?;
        if utf16_len(&text) + utf16_len(&translated.text) > MAX_SOFT_WRAPPED_CHARS {
            return None;
        }
        rows.push(LogicalRow {
            y: row_y,
            text: translated.text.clone(),
            source_text: translated.text.clone(),
            columns: translated.columns,
            start_index: utf16_len(&text),
            is_wrapped: line.is_wrapped,
            line_length: line.length(),
        });
        text.push_str(&translated.text);
    }

    Some(to_logical_line(rows, text))
}

// ---------------------------------------------------------------------------
// The rows a program wrapped ITSELF
// ---------------------------------------------------------------------------

static RE_PATH_FRAGMENT: StaticRegex = StaticRegex::new(|| Regex::new(r"^[A-Za-z0-9._~@%+=:,/\\-]+$").ok());
static RE_HAS_ALNUM: StaticRegex = StaticRegex::new(|| Regex::new(r"[A-Za-z0-9]").ok());
static RE_INCOMPLETE_PATH_START: StaticRegex = StaticRegex::new(|| Regex::new(r"^(?:[/\\]|\.{1,2}/|~/|[A-Za-z]:)$").ok());
static RE_CAN_START_PATH: StaticRegex = StaticRegex::new(|| {
    Regex::new(&format!(
        r"(?:^|[{}•*>])(?:/|\.{{1,2}}/|[A-Za-z0-9._-]+/)[A-Za-z0-9._~@%+=:,/\\-]*$",
        js_ws_class()
    )).ok()
});

fn is_path_fragment(text: &str) -> bool {
    RE_PATH_FRAGMENT.is_match(text) && RE_HAS_ALNUM.is_match(text)
}

/// A fragment that could only be the START of a path (`/`, `./`, `C:`).
fn is_incomplete_path_start(text: &str) -> bool {
    RE_INCOMPLETE_PATH_START.is_match(text)
}

fn is_path_continuation(text: &str) -> bool {
    is_path_fragment(text) || is_incomplete_path_start(text)
}

/// Whether a row could start a path, either as a whole row or from a boundary.
fn can_start_path(text: &str) -> bool {
    if !is_path_fragment(text) {
        return RE_CAN_START_PATH.is_match(text);
    }
    text.contains('/') || text.contains('\\')
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TrimmedRow {
    text: String,
    source_text: String,
    columns: Vec<usize>,
    is_wrapped: bool,
    line_length: usize,
}

fn slice_row(row: &TrimmedRow, start_index: usize, end_index: usize) -> TrimmedRow {
    let text = utf16_slice(&row.text, start_index, end_index);
    let col_start = start_index.min(row.columns.len());
    let col_end = (end_index + 1).min(row.columns.len());
    let columns = if col_start <= col_end {
        row.columns[col_start..col_end].to_vec()
    } else {
        Vec::new()
    };
    TrimmedRow {
        text,
        source_text: row.source_text.clone(),
        columns,
        is_wrapped: row.is_wrapped,
        line_length: row.line_length,
    }
}

fn is_fragment_unit(unit: u16) -> bool {
    if unit >= 128 {
        return false;
    }
    let b = unit as u8;
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'.' | b'_' | b'~' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'/' | b'\\' | b'-'
        )
}

/// The trailing path-fragment run of a row — where a split path resumes.
fn path_suffix(row: &TrimmedRow) -> Option<TrimmedRow> {
    let units: Vec<u16> = row.text.encode_utf16().collect();
    let mut start_index = units.len();
    while start_index > 0 && is_fragment_unit(units[start_index - 1]) {
        start_index -= 1;
    }
    let suffix = slice_row(row, start_index, units.len());
    if is_path_continuation(&suffix.text) {
        Some(suffix)
    } else {
        None
    }
}

/// The leading path-fragment run of a row — where a split path ends.
fn path_prefix(row: &TrimmedRow) -> Option<TrimmedRow> {
    let units: Vec<u16> = row.text.encode_utf16().collect();
    let mut end_index = 0usize;
    while end_index < units.len() && is_fragment_unit(units[end_index]) {
        end_index += 1;
    }
    let prefix = slice_row(row, 0, end_index);
    if is_path_continuation(&prefix.text) {
        Some(prefix)
    } else {
        None
    }
}

/// A row with its surrounding whitespace dropped, columns kept in step.
fn trim_row(line: &BufferRow) -> Option<TrimmedRow> {
    let translated = translate_line_with_columns(line)?;
    let chars: Vec<char> = translated.text.chars().collect();
    let start_char = chars.iter().position(|c| !is_js_whitespace(*c))?;
    let mut end_char = chars.len();
    while end_char > start_char && is_js_whitespace(chars[end_char - 1]) {
        end_char -= 1;
    }

    let start_index: usize = chars[..start_char].iter().map(|c| c.len_utf16()).sum();
    let end_index: usize = chars[..end_char].iter().map(|c| c.len_utf16()).sum();
    let text = utf16_slice(&translated.text, start_index, end_index);
    let columns = translated
        .columns
        .get(start_index..=end_index)
        .map(|s| s.to_vec())
        .unwrap_or_default();

    Some(TrimmedRow {
        text,
        source_text: translated.text,
        columns,
        is_wrapped: line.is_wrapped,
        line_length: line.length(),
    })
}

fn with_start_index(row: &TrimmedRow, y: usize, start_index: usize) -> LogicalRow {
    LogicalRow {
        y,
        text: row.text.clone(),
        source_text: row.source_text.clone(),
        columns: row.columns.clone(),
        start_index,
        is_wrapped: row.is_wrapped,
        line_length: row.line_length,
    }
}

/// Every reading of a hard-wrapped path that ENDS on this buffer row.
///
/// Longest first, because `prefer_longest_non_overlapping_links` keeps the first
/// reading that resolves. `buffer_line_number` is 1-based.
pub fn build_hard_wrapped_candidates(
    buffer: &dyn Buffer,
    buffer_line_number: usize,
) -> Vec<LogicalLine> {
    let Some(current_y) = buffer_line_number.checked_sub(1) else {
        return Vec::new();
    };
    if buffer.get_line(current_y).is_none() {
        return Vec::new();
    }

    let min_y = current_y.saturating_sub(MAX_HARD_WRAPPED_ROWS - 1);
    let mut candidates: Vec<LogicalLine> = Vec::new();

    for start_y in (min_y..=current_y).rev() {
        let Some(start_line) = buffer.get_line(start_y) else {
            continue;
        };
        let Some(start) = trim_row(start_line) else {
            continue;
        };

        let whole_row_start = can_start_path(&start.text);
        let suffix = path_suffix(&start);
        let boundary_start = suffix
            .as_ref()
            .map(|s| can_start_path(&s.text) || is_incomplete_path_start(&s.text))
            .unwrap_or(false);
        if !whole_row_start && !boundary_start {
            continue;
        }

        let mut source_rows: Vec<(TrimmedRow, usize)> = vec![(start, start_y)];
        let mut row_y = start_y + 1;
        while row_y < start_y + MAX_HARD_WRAPPED_ROWS {
            let Some(line) = buffer.get_line(row_y) else {
                break;
            };
            let Some(row) = trim_row(line) else {
                break;
            };
            let is_cont = is_path_continuation(&row.text);
            source_rows.push((row, row_y));
            if !is_cont {
                break;
            }
            row_y += 1;
        }

        let mut last_whole_text: Option<String> = None;
        if whole_row_start {
            let mut text = String::new();
            let mut rows: Vec<LogicalRow> = Vec::new();
            for (row, source_y) in &source_rows {
                // Once a row stops being an unbroken fragment the path has ended.
                if *source_y > start_y && !is_path_fragment(&row.text) {
                    break;
                }
                rows.push(with_start_index(row, *source_y, utf16_len(&text)));
                text.push_str(&row.text);
                if *source_y >= current_y {
                    candidates.push(to_logical_line(rows.clone(), text.clone()));
                    last_whole_text = Some(text.clone());
                }
            }
        }

        let Some(suffix) = suffix else {
            continue;
        };
        if !boundary_start {
            continue;
        }

        let mut boundary_text = suffix.text.clone();
        let mut boundary_rows: Vec<LogicalRow> = vec![with_start_index(&suffix, start_y, 0)];
        let mut reached_mixed_continuation = false;

        for (row, source_y) in source_rows.iter().skip(1) {
            if is_path_continuation(&row.text) {
                boundary_rows.push(with_start_index(row, *source_y, utf16_len(&boundary_text)));
                boundary_text.push_str(&row.text);
                continue;
            }
            // This row has prose, so the path can at most continue into its
            // leading fragment and then stops.
            reached_mixed_continuation = true;
            if let Some(prefix) = path_prefix(row) {
                if utf16_len(&prefix.text) < utf16_len(&row.text) {
                    boundary_rows.push(with_start_index(
                        &prefix,
                        *source_y,
                        utf16_len(&boundary_text),
                    ));
                    boundary_text.push_str(&prefix.text);
                    if *source_y >= current_y && can_start_path(&boundary_text) {
                        candidates.push(to_logical_line(
                            boundary_rows.clone(),
                            boundary_text.clone(),
                        ));
                    }
                }
            }
            break;
        }

        let last_boundary_row = boundary_rows.last();
        if !reached_mixed_continuation
            && is_incomplete_path_start(&suffix.text)
            && boundary_rows.len() >= 2
            && last_boundary_row
                .map(|row| row.y >= current_y)
                .unwrap_or(false)
            && can_start_path(&boundary_text)
            && last_whole_text.as_deref() != Some(boundary_text.as_str())
        {
            candidates.push(to_logical_line(boundary_rows, boundary_text));
        }
    }

    candidates.sort_by_key(|line| std::cmp::Reverse(line.rows.len()));
    candidates
}

fn dedupe_logical_lines(logical_lines: Vec<LogicalLine>) -> Vec<LogicalLine> {
    let mut seen: HashSet<String> = HashSet::new();
    logical_lines
        .into_iter()
        .filter(|line| seen.insert(line.fingerprint.clone()))
        .collect()
}

/// Every reading of the line at this buffer row, hard-wrapped ones first.
///
/// Order matters: the fingerprint check after the async existence probe
/// re-derives this same list, and it must come back in the same order.
pub fn build_candidate_logical_lines(
    buffer: &dyn Buffer,
    buffer_line_number: usize,
) -> Vec<LogicalLine> {
    let hard_wrapped = build_hard_wrapped_candidates(buffer, buffer_line_number);
    let soft_wrapped = build_wrapped_logical_line(buffer, buffer_line_number);
    let mut all = hard_wrapped;
    if let Some(soft) = soft_wrapped {
        all.push(soft);
    }
    dedupe_logical_lines(all)
}

// ---------------------------------------------------------------------------
// Logical index -> buffer range
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bias {
    Start,
    End,
}

/// A buffer cell position. `y` is 1-based (buffer line); `x` is 0-based here
/// (matching the original's internal helper); `range_for` adds the +1 for the
/// range start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BufferPos {
    pub x: usize,
    pub y: usize,
}

/// The range for a candidate: `start` inclusive, `end` exclusive, in xterm's
/// 1-based cell coordinates (same shape as `IBufferRange`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BufferRange {
    pub start: BufferPos,
    pub end: BufferPos,
}

/// Where a logical-line character offset lands in the buffer.
///
/// The `bias` asymmetry is the whole trick: for a start, an offset exactly on a
/// row boundary belongs to the row that ENDS there; for an end, it belongs to
/// the row that starts there.
pub fn map_index_to_buffer(
    logical_line: &LogicalLine,
    index: usize,
    bias: Bias,
) -> Option<BufferPos> {
    for (row_index, row) in logical_line.rows.iter().enumerate() {
        let row_start = row.start_index;
        let row_end = row_start + utf16_len(&row.text);
        let in_row = match bias {
            Bias::Start => {
                index < row_end || (index == row_end && row_index == logical_line.rows.len() - 1)
            }
            Bias::End => index <= row_end && (index > row_start || row_index == 0),
        };
        if !in_row {
            continue;
        }

        let signed = index as isize - row_start as isize;
        let local = signed.max(0) as usize;
        let local_index = local.min(row.columns.len().saturating_sub(1));
        return Some(BufferPos {
            x: row.columns.get(local_index).copied().unwrap_or(local_index),
            y: row.y + 1,
        });
    }
    None
}

/// The xterm range for a candidate: `start` inclusive, `end` exclusive.
pub fn range_for(
    logical_line: &LogicalLine,
    start_index: usize,
    end_index: usize,
) -> Option<BufferRange> {
    let start = map_index_to_buffer(logical_line, start_index, Bias::Start)?;
    let end = map_index_to_buffer(logical_line, end_index, Bias::End)?;
    Some(BufferRange {
        start: BufferPos {
            x: start.x + 1,
            y: start.y,
        },
        end: BufferPos { x: end.x, y: end.y },
    })
}

pub fn ranges_overlap(left: &BufferRange, right: &BufferRange) -> bool {
    let left_ends_before_right =
        left.end.y < right.start.y || (left.end.y == right.start.y && left.end.x <= right.start.x);
    let right_ends_before_left =
        right.end.y < left.start.y || (right.end.y == left.start.y && right.end.x <= left.start.x);
    !left_ends_before_right && !right_ends_before_left
}

/// What `prefer_longest_non_overlapping_links` needs of a candidate.
pub trait LinkCandidate {
    fn range(&self) -> &BufferRange;
    fn display_text(&self) -> &str;
}

/// Keep the longest readings that do not overlap each other.
///
/// Ties go to the earlier start; the selected list is returned in reading order.
pub fn prefer_longest_non_overlapping_links<T: LinkCandidate + Clone>(candidates: &[T]) -> Vec<T> {
    let mut by_length: Vec<T> = candidates.to_vec();
    by_length.sort_by(|a, b| {
        utf16_len(b.display_text())
            .cmp(&utf16_len(a.display_text()))
            .then(a.range().start.y.cmp(&b.range().start.y))
            .then(a.range().start.x.cmp(&b.range().start.x))
    });

    let mut selected: Vec<T> = Vec::new();
    for candidate in by_length {
        if selected
            .iter()
            .any(|existing| ranges_overlap(existing.range(), candidate.range()))
        {
            continue;
        }
        selected.push(candidate);
    }

    selected.sort_by(|a, b| {
        a.range()
            .start
            .y
            .cmp(&b.range().start.y)
            .then(a.range().start.x.cmp(&b.range().start.x))
    });
    selected
}

/// The form two paths are compared in, for the existence cache.
pub fn comparison_key_for(absolute_path: &str) -> String {
    normalize_absolute_path(absolute_path)
        .map(|normalized| normalized.comparison_key)
        .unwrap_or_else(|| absolute_path.to_string())
}

#[cfg(test)]
mod regex_tests {
    use super::*;

    #[test]
    fn all_static_logical_line_regexes_compile() {
        for re in [&RE_PATH_FRAGMENT, &RE_HAS_ALNUM, &RE_INCOMPLETE_PATH_START, &RE_CAN_START_PATH] {
            assert!(re.is_compiled());
        }
    }
}
