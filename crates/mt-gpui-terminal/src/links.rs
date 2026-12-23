//! File and URL link detection for the GPUI terminal grid.
//!
//! The heavy lifting lives in `mt_workspace_model::{file_links, logical_lines}`
//! (the same code the TypeScript renderer was ported to). This module is the
//! thin adapter:
//!
//! - turn a [`GridSnapshot`] into `logical_lines` buffer rows (including the
//!   soft-wrap flag captured from alacritty's `WRAPLINE`),
//! - resolve file candidates against the session cwd/home and extract validated
//!   `http` / `https` / `mailto` URLs,
//! - map logical character ranges onto absolute buffer-cell ranges and carry
//!   them back to the visible viewport for hit-testing and hover underline.

use std::path::Path as FsPath;

use mt_workspace_model::file_links::{
    buffer_cell_at, extract_file_link_candidates, extract_file_links, normalize_absolute_path,
    resolve_file_link, ParsedLink,
};
use mt_workspace_model::logical_lines::{
    build_candidate_logical_lines, prefer_longest_non_overlapping_links, range_for, Buffer,
    BufferCell, BufferRange, BufferRow, LinkCandidate, LogicalLine,
};

pub use mt_workspace_model::file_links::{Grid, Point, ScreenBox};
use crate::terminal::GridSnapshot;

/// Where a validated terminal link points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// An absolute, normalized path (`C:/...`, `//server/share/...`, `/...`).
    File {
        path: String,
        line: Option<i64>,
        column: Option<i64>,
    },
    /// A URL whose scheme is one of `http`, `https`, `mailto`.
    Url { url: String },
}

/// A link found in the terminal grid, in absolute buffer-cell coordinates.
///
/// `range.start` is the first cell (1-based column, 1-based buffer line) and
/// `range.end` is the last cell, inclusive — the same shape as xterm's
/// `IBufferRange` and `logical_lines::range_for`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalLink {
    pub target: LinkTarget,
    pub display_text: String,
    pub range: BufferRange,
}

impl LinkCandidate for TerminalLink {
    fn range(&self) -> &BufferRange {
        &self.range
    }

    fn display_text(&self) -> &str {
        &self.display_text
    }
}

/// A link found in a single logical line, in UTF-16 character offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineLink {
    pub target: LinkTarget,
    pub display_text: String,
    /// Half-open UTF-16 range into the line.
    pub start_index: usize,
    pub end_index: usize,
}

/// A URL candidate as written in the line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUrl {
    pub url: String,
    pub start_index: usize,
    pub end_index: usize,
    pub display_text: String,
}

/// Visible (viewport) coordinates of a link range, 0-based and inclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewportRange {
    pub start_row: usize,
    pub start_col: usize,
    pub end_row: usize,
    pub end_col: usize,
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn count_char(text: &str, needle: char) -> usize {
    text.chars().filter(|c| *c == needle).count()
}

// ---------------------------------------------------------------------------
// URLs
// ---------------------------------------------------------------------------

/// Validated URL schemes accepted as terminal links. Anything else
/// (`javascript:`, `file:`, `ftp:`, custom handlers) is left as plain text.
pub fn validate_link_url(url: &str) -> bool {
    if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => {
            let Some(after) = rest.strip_prefix("//") else {
                return false;
            };
            let host = after.split(['/', '?', '#']).next().unwrap_or("");
            !(host.is_empty() || host.starts_with(':') || host.contains('\\'))
        }
        "mailto" => {
            let address = rest.split('?').next().unwrap_or("");
            match address.split_once('@') {
                Some((local, domain)) => !local.is_empty() && !domain.is_empty(),
                None => false,
            }
        }
        _ => false,
    }
}

fn url_boundary_ok(bytes: &[u8], index: usize) -> bool {
    if index == 0 {
        return true;
    }
    let prev = bytes[index - 1];
    !(prev.is_ascii_alphanumeric() || matches!(prev, b'+' | b'-' | b'.'))
}

fn trim_url_tail(candidate: &str) -> usize {
    let mut end = candidate.len();
    loop {
        let slice = &candidate[..end];
        let Some(ch) = slice.chars().last() else {
            break;
        };
        let trim = match ch {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' => true,
            ')' => count_char(slice, '(') < count_char(slice, ')'),
            ']' => count_char(slice, '[') < count_char(slice, ']'),
            '}' => count_char(slice, '{') < count_char(slice, '}'),
            _ => false,
        };
        if trim {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }
    end
}

/// Extract validated `http`, `https` and `mailto` URLs from one line.
pub fn extract_urls(line: &str) -> Vec<ParsedUrl> {
    let lower = line.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let scheme_len = if lower_bytes[i..].starts_with(b"https://") {
            Some(8)
        } else if lower_bytes[i..].starts_with(b"http://")
            || lower_bytes[i..].starts_with(b"mailto:")
        {
            Some(7)
        } else {
            None
        };
        let Some(slen) = scheme_len else {
            i += 1;
            continue;
        };
        if !url_boundary_ok(bytes, i) {
            i += 1;
            continue;
        }
        let mut end = i + slen;
        while end < bytes.len() {
            let byte = bytes[end];
            if byte.is_ascii_whitespace()
                || byte < 0x20
                || byte == 0x7f
                || matches!(byte, b'<' | b'>' | b'"' | b'\'' | b'`')
            {
                break;
            }
            end += 1;
        }
        let trim = trim_url_tail(&line[i..end]);
        end = i + trim;
        let candidate = &line[i..end];
        if end > i + slen && validate_link_url(candidate) {
            out.push(ParsedUrl {
                url: candidate.to_string(),
                start_index: utf16_len(&line[..i]),
                end_index: utf16_len(&line[..end]),
                display_text: candidate.to_string(),
            });
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Logical lines -> validated links
// ---------------------------------------------------------------------------

fn is_valid_file_path(path: &str) -> bool {
    !path.is_empty()
        && !path.chars().any(|c| c == '\0' || c == '\n' || c == '\r')
        && normalize_absolute_path(path).is_some()
}

fn prefer_longest_line_links(mut links: Vec<LineLink>) -> Vec<LineLink> {
    links.retain(|link| link.end_index > link.start_index);
    links.sort_by(|a, b| {
        utf16_len(&b.display_text)
            .cmp(&utf16_len(&a.display_text))
            .then(a.start_index.cmp(&b.start_index))
    });
    let mut selected: Vec<LineLink> = Vec::new();
    for link in links {
        let overlaps = selected
            .iter()
            .any(|existing| existing.start_index < link.end_index && link.start_index < existing.end_index);
        if !overlaps {
            selected.push(link);
        }
    }
    selected.sort_by(|a, b| {
        a.start_index
            .cmp(&b.start_index)
            .then(a.end_index.cmp(&b.end_index))
    });
    selected
}

fn collect_line_links(
    line: &str,
    cwd: &str,
    home: Option<&str>,
    use_candidates: bool,
    accept_file: &dyn Fn(&str) -> bool,
) -> Vec<LineLink> {
    let parsed_files: Vec<ParsedLink> = if use_candidates {
        extract_file_link_candidates(line)
    } else {
        extract_file_links(line)
    };
    let mut out = Vec::new();
    for parsed in parsed_files {
        let Some(resolved) = resolve_file_link(&parsed, cwd, home) else {
            continue;
        };
        if !is_valid_file_path(&resolved.absolute_path) {
            continue;
        }
        if !accept_file(&resolved.absolute_path) {
            continue;
        }
        out.push(LineLink {
            target: LinkTarget::File {
                path: resolved.absolute_path,
                line: resolved.line,
                column: resolved.column,
            },
            display_text: parsed.display_text,
            start_index: parsed.start_index,
            end_index: parsed.end_index,
        });
    }
    for url in extract_urls(line) {
        out.push(LineLink {
            target: LinkTarget::Url { url: url.url },
            display_text: url.display_text,
            start_index: url.start_index,
            end_index: url.end_index,
        });
    }
    prefer_longest_line_links(out)
}

/// Every validated file/URL link in one line of terminal text.
///
/// Pure: resolution uses only `cwd`/`home`, with no filesystem check. Use
/// [`extract_link_candidates_from_line`] for the hover reading that also lets a
/// caller reject paths that do not exist on disk.
pub fn extract_links_from_line(line: &str, cwd: &str, home: Option<&str>) -> Vec<LineLink> {
    collect_line_links(line, cwd, home, false, &|_| true)
}

/// The hover reading of a line: includes the extra spaced-path candidates and
/// calls `accept_file` on each resolved absolute path.
pub fn extract_link_candidates_from_line(
    line: &str,
    cwd: &str,
    home: Option<&str>,
    accept_file: impl Fn(&str) -> bool,
) -> Vec<LineLink> {
    collect_line_links(line, cwd, home, true, &accept_file)
}

// ---------------------------------------------------------------------------
// GridSnapshot adapter
// ---------------------------------------------------------------------------

/// Absolute 0-based buffer row shown at viewport row 0.
///
/// Mirrors xterm's `buffer.active.viewportY`: at the bottom of scrollback the
/// viewport starts at `history_size`; scrolling up by `display_offset` moves it
/// back toward 0. Link ranges are stored in this absolute buffer-line space so
/// they stay valid across scrolls.
pub fn snapshot_base_row(snapshot: &GridSnapshot) -> usize {
    snapshot.history_size.saturating_sub(snapshot.display_offset)
}

fn buffer_row_from_snapshot(snapshot: &GridSnapshot, row: usize) -> BufferRow {
    let mut cells = Vec::with_capacity(snapshot.cols);
    for col in 0..snapshot.cols {
        match snapshot.cell(row, col) {
            None => cells.push(BufferCell::new(" ", 1)),
            Some(cell) if cell.spacer => cells.push(BufferCell::new("", 0)),
            Some(cell) => {
                let ch = if cell.ch == '\0' { ' ' } else { cell.ch };
                let width = if cell.wide { 2 } else { 1 };
                cells.push(BufferCell::new(ch.to_string(), width));
            }
        }
    }
    // logical_lines' `is_wrapped` means "continuation of previous row"; the
    // snapshot's flag lives on the row that wrapped into this one.
    let wrapped_from_prev = row > 0
        && snapshot
            .row_wrapped
            .get(row - 1)
            .copied()
            .unwrap_or(false);
    BufferRow::new(cells, wrapped_from_prev)
}

struct SnapshotBuffer {
    base: usize,
    rows: Vec<BufferRow>,
}

impl Buffer for SnapshotBuffer {
    fn get_line(&self, y: usize) -> Option<&BufferRow> {
        let index = y.checked_sub(self.base)?;
        self.rows.get(index)
    }
}

fn resolve_logical_line(
    logical: &LogicalLine,
    cwd: &str,
    home: Option<&str>,
    use_candidates: bool,
    accept_file: &dyn Fn(&str) -> bool,
) -> Vec<TerminalLink> {
    if logical.text.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for link in collect_line_links(
        &logical.text,
        cwd,
        home,
        use_candidates,
        accept_file,
    ) {
        let Some(range) = range_for(logical, link.start_index, link.end_index) else {
            continue;
        };
        out.push(TerminalLink {
            target: link.target,
            display_text: link.display_text,
            range,
        });
    }
    out
}

fn links_from_snapshot_with(
    snapshot: &GridSnapshot,
    cwd: &str,
    home: Option<&str>,
    use_candidates: bool,
    accept_file: &dyn Fn(&str) -> bool,
) -> Vec<TerminalLink> {
    if snapshot.cols == 0 || snapshot.rows == 0 {
        return Vec::new();
    }
    let base = snapshot_base_row(snapshot);
    let rows = (0..snapshot.rows)
        .map(|row| buffer_row_from_snapshot(snapshot, row))
        .collect();
    let buffer = SnapshotBuffer { base, rows };

    let mut all: Vec<TerminalLink> = Vec::new();
    for viewport_row in 0..snapshot.rows {
        let buffer_line_number = base + viewport_row + 1;
        for logical in build_candidate_logical_lines(&buffer, buffer_line_number) {
            all.extend(resolve_logical_line(
                &logical,
                cwd,
                home,
                use_candidates,
                accept_file,
            ));
        }
    }
    prefer_longest_non_overlapping_links(&all)
}

/// Pure snapshot link extraction (no filesystem access).
pub fn links_from_snapshot(
    snapshot: &GridSnapshot,
    cwd: &str,
    home: Option<&str>,
) -> Vec<TerminalLink> {
    links_from_snapshot_with(snapshot, cwd, home, false, &|_| true)
}

/// Snapshot link extraction used by the view: hover candidates plus an
/// existence check, matching the renderer's "don't offer a version number as a
/// file link" rule.
pub fn links_from_snapshot_existing(
    snapshot: &GridSnapshot,
    cwd: &str,
    home: Option<&str>,
) -> Vec<TerminalLink> {
    links_from_snapshot_with(snapshot, cwd, home, true, &|path| {
        FsPath::new(path).exists()
    })
}

// ---------------------------------------------------------------------------
// Hit testing and viewport mapping
// ---------------------------------------------------------------------------

/// Is the 1-based buffer cell inside `range` (start and end inclusive)?
pub fn buffer_cell_in_range(range: &BufferRange, col: usize, row: usize) -> bool {
    if row < range.start.y || row > range.end.y {
        return false;
    }
    if row == range.start.y && col < range.start.x {
        return false;
    }
    if row == range.end.y && col > range.end.x {
        return false;
    }
    true
}

/// The link covering a 1-based buffer cell, if any.
pub fn link_at_cell(links: &[TerminalLink], col: usize, row: usize) -> Option<&TerminalLink> {
    links
        .iter()
        .find(|link| buffer_cell_in_range(&link.range, col, row))
}

/// Hit-test a pointer in screen pixels against buffer-cell link ranges.
///
/// `grid.viewport_y` is the absolute 0-based top buffer line
/// ([`snapshot_base_row`]), matching `buffer_cell_at`'s contract. The pointer
/// must be inside the screen box and the resulting cell must be inside the grid.
pub fn link_at_point(
    links: &[TerminalLink],
    pointer: Point,
    screen_box: ScreenBox,
    grid: Grid,
) -> Option<&TerminalLink> {
    if !pointer.x.is_finite() || !pointer.y.is_finite() {
        return None;
    }
    if screen_box.width <= 0.0 || screen_box.height <= 0.0 || grid.cols <= 0.0 || grid.rows <= 0.0 {
        return None;
    }
    let cell = buffer_cell_at(pointer, screen_box, grid)?;
    if !cell.x.is_finite() || !cell.y.is_finite() {
        return None;
    }
    if cell.x < 1.0 || cell.y < 1.0 {
        return None;
    }
    if cell.x > grid.cols || cell.y > grid.viewport_y + grid.rows {
        return None;
    }
    link_at_cell(links, cell.x.floor() as usize, cell.y.floor() as usize)
}

/// Viewport row (0-based) for a 1-based absolute buffer row.
pub fn viewport_row_for_buffer_row(
    snapshot: &GridSnapshot,
    buffer_row_1based: usize,
) -> Option<usize> {
    let base = snapshot_base_row(snapshot);
    let row0 = buffer_row_1based.checked_sub(1)?.checked_sub(base)?;
    (row0 < snapshot.rows).then_some(row0)
}

/// Convert an absolute buffer range to 0-based viewport coordinates.
pub fn viewport_range_for(snapshot: &GridSnapshot, range: &BufferRange) -> Option<ViewportRange> {
    let start_row = viewport_row_for_buffer_row(snapshot, range.start.y)?;
    let end_row = viewport_row_for_buffer_row(snapshot, range.end.y)?;
    Some(ViewportRange {
        start_row,
        start_col: range.start.x.saturating_sub(1),
        end_row,
        end_col: range.end.x.saturating_sub(1),
    })
}

/// Is the 0-based viewport cell covered by an absolute buffer range?
pub fn range_contains_viewport_cell(
    snapshot: &GridSnapshot,
    range: &BufferRange,
    row0: usize,
    col0: usize,
) -> bool {
    let base = snapshot_base_row(snapshot);
    let row1 = base + row0 + 1;
    buffer_cell_in_range(range, col0 + 1, row1)
}

/// The link-opening gesture, matching the TypeScript renderer:
/// Ctrl+click on Windows/Linux, Cmd+click on macOS. Shift is deliberately
/// excluded: Shift+click forces terminal text selection, and a link modifier
/// combined with Shift must not steal that selection.
pub fn is_link_activation(control: bool, platform: bool, shift: bool, is_mac: bool) -> bool {
    let primary = if is_mac { platform } else { control };
    primary && !shift
}

/// The pure link-modifier half of the gesture: Ctrl on Windows/Linux, Cmd on
/// macOS (never the Windows key, never bare Ctrl on macOS). Unlike
/// [`is_link_activation`] this leaves Shift out of the decision: in the 0.9.9
/// renderer `isLinkActivation` ignores Shift and `openFilePathDirect` checks it
/// afterwards, so Shift+Ctrl+click activates the link with the OS-default
/// program instead of selecting text.
pub fn is_link_modifier(control: bool, platform: bool, is_mac: bool) -> bool {
    if is_mac { platform } else { control }
}

/// Map a press to the old `openFilePathDirect` split: `Some(false)` is the
/// plain link gesture (Ctrl/Cmd+click), `Some(true)` is Shift+Ctrl/Cmd+click
/// (force the OS default program), `None` means not a link activation.
pub fn link_activation_shift(
    control: bool,
    platform: bool,
    shift: bool,
    is_mac: bool,
) -> Option<bool> {
    is_link_modifier(control, platform, is_mac).then_some(shift)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::colors::TermColors;
    use crate::terminal::Terminal;

    const CWD: &str = "C:/Users/alice/projects/MultiTerminals";
    const HOME: &str = "C:/Users/alice";

    fn file_links(line: &str, cwd: &str, home: Option<&str>) -> Vec<(String, Option<i64>, Option<i64>)> {
        extract_links_from_line(line, cwd, home)
            .into_iter()
            .filter_map(|link| match link.target {
                LinkTarget::File { path, line, column } => Some((path, line, column)),
                LinkTarget::Url { .. } => None,
            })
            .collect()
    }

    fn url_links(line: &str) -> Vec<String> {
        extract_urls(line).into_iter().map(|url| url.url).collect()
    }

    #[test]
    fn extracts_relative_path_with_line_and_column() {
        let links = extract_links_from_line("see src/renderer/term.ts:12:5 ok", CWD, Some(HOME));
        assert_eq!(links.len(), 1, "{links:?}");
        let link = &links[0];
        assert_eq!(link.display_text, "src/renderer/term.ts:12:5");
        assert_eq!(
            link.target,
            LinkTarget::File {
                path: format!("{CWD}/src/renderer/term.ts"),
                line: Some(12),
                column: Some(5),
            }
        );
        assert_eq!(&"see src/renderer/term.ts:12:5 ok"[link.start_index..link.end_index], link.display_text);
    }

    #[test]
    fn strips_quotes_parentheses_and_trailing_punctuation() {
        let line = r#"see ("src/a.ts:3"), and (C:/tmp/b.rs)."#;
        let links = file_links(line, CWD, Some(HOME));
        assert!(links.contains(&(format!("{CWD}/src/a.ts"), Some(3), None)), "{links:?}");
        assert!(links.contains(&("C:/tmp/b.rs".to_string(), None, None)), "{links:?}");
        // None of the punctuation is part of any link.
        for link in extract_links_from_line(line, CWD, Some(HOME)) {
            assert!(!link.display_text.ends_with('.'));
            assert!(!link.display_text.ends_with('"'));
            assert!(!link.display_text.ends_with(')'));
        }
    }

    #[test]
    fn absolute_windows_unc_and_parent_relative_paths() {
        let links = file_links(r"open C:\Users\me\a.ts", CWD, Some(HOME));
        assert_eq!(links[0].0, "C:/Users/me/a.ts");

        let unc = file_links(r"\\srv\share\dir\a.ts", CWD, Some(HOME));
        assert_eq!(unc[0].0, "//srv/share/dir/a.ts");

        let relative = file_links("see ../other/a.ts", CWD, Some(HOME));
        assert_eq!(relative[0].0, "C:/Users/alice/projects/other/a.ts");
    }

    #[test]
    fn tilde_links_use_home_or_infer_it_from_cwd() {
        assert_eq!(
            file_links("cat ~/notes.md", CWD, Some(HOME)),
            vec![(format!("{HOME}/notes.md"), None, None)]
        );
        assert_eq!(
            file_links("cat ~\\notes.md", CWD, Some(HOME)),
            vec![(format!("{HOME}/notes.md"), None, None)]
        );
        assert_eq!(
            file_links("cat ~/notes.md", "C:/Users/alice/proj", None),
            vec![(format!("{HOME}/notes.md"), None, None)]
        );
        assert!(file_links("cat ~/notes.md", "/opt/build", None).is_empty());
    }

    #[test]
    fn urls_http_https_and_mailto_are_trimmed_and_validated() {
        let line = "see https://example.com/docs/page.html, or (http://localhost:8080/x). mailto:dev@example.com.";
        let urls = url_links(line);
        assert_eq!(
            urls,
            vec![
                "https://example.com/docs/page.html",
                "http://localhost:8080/x",
                "mailto:dev@example.com",
            ]
        );
        let links = extract_links_from_line(line, CWD, Some(HOME));
        assert_eq!(links.len(), 3);
        assert!(links.iter().all(|link| matches!(link.target, LinkTarget::Url { .. })));
    }

    #[test]
    fn invalid_urls_and_unsupported_schemes_are_rejected() {
        for bad in [
            "javascript:alert(1)",
            "ftp://example.com/a",
            "file:///C:/tmp/a.ts",
            "https://",
            "http:///missing-host",
            "mailto:no-at-sign",
            "https://example.com/a b",
        ] {
            assert!(!validate_link_url(bad), "{bad} should be rejected");
        }
        let urls = extract_urls("javascript:alert(1) ftp://example.com/a https://");
        assert!(urls.is_empty(), "{urls:?}");
    }

    #[test]
    fn url_does_not_leak_a_file_link_from_its_path_segments() {
        let line = "https://github.com/owner/repo/blob/main/src/a.ts";
        let links = extract_links_from_line(line, CWD, Some(HOME));
        assert_eq!(links.len(), 1, "{links:?}");
        assert_eq!(
            links[0].target,
            LinkTarget::Url {
                url: line.to_string()
            }
        );
    }

    #[test]
    fn cjk_path_survives_extraction() {
        let links = file_links("打开 src/中文文件.ts:7 完成", CWD, Some(HOME));
        assert_eq!(
            links,
            vec![(format!("{CWD}/src/中文文件.ts"), Some(7), None)]
        );
    }

    #[test]
    fn snapshot_links_map_to_cells_with_wide_characters() {
        let mut terminal = Terminal::new(40, 4);
        terminal.feed("查看 src/中文.ts:3\r\n".as_bytes());
        let snapshot = terminal.snapshot(&TermColors::dark());
        let links = links_from_snapshot(&snapshot, CWD, Some(HOME));
        assert_eq!(links.len(), 1, "{links:?}");
        let link = &links[0];
        // 查(2 cells) 看(2 cells) space(1) -> "src" starts at 0-based col 5 / 1-based col 6.
        assert_eq!(link.range.start.y, 1);
        assert_eq!(link.range.start.x, 6);
        assert_eq!(link.range.end.y, 1);
        assert!(range_contains_viewport_cell(&snapshot, &link.range, 0, 5));
        assert!(!range_contains_viewport_cell(&snapshot, &link.range, 0, 4));
    }

    #[test]
    fn soft_wrapped_path_spans_two_rows() {
        let mut terminal = Terminal::new(8, 4);
        terminal.feed(b"src/abcdefghij");
        let snapshot = terminal.snapshot(&TermColors::dark());
        assert!(snapshot.row_wrapped[0], "WRAPLINE not captured");
        let links = links_from_snapshot(&snapshot, CWD, Some(HOME));
        assert_eq!(links.len(), 1, "{links:?}");
        let range = links[0].range;
        assert_eq!((range.start.x, range.start.y), (1, 1));
        assert_eq!((range.end.x, range.end.y), (6, 2));
        assert_eq!(links[0].display_text, "src/abcdefghij");
        assert!(buffer_cell_in_range(&range, 8, 1));
        assert!(buffer_cell_in_range(&range, 1, 2));
        assert!(buffer_cell_in_range(&range, 6, 2));
        assert!(!buffer_cell_in_range(&range, 7, 2));
    }

    #[test]
    fn scrolled_viewport_offsets_keep_links_hit_testable() {
        let mut terminal = Terminal::with_scrollback(30, 4, 100);
        for i in 0..6 {
            if i == 2 {
                terminal.feed(b"src/scrolled.ts:9\r\n");
            } else {
                terminal.feed(format!("line{i}\r\n").as_bytes());
            }
        }
        assert!(terminal.history_size() >= 3, "history={}", terminal.history_size());
        terminal.scroll_to_top();
        let snapshot = terminal.snapshot(&TermColors::dark());
        let base = snapshot_base_row(&snapshot);
        assert!(snapshot.display_offset > 0);
        assert_eq!(base + snapshot.display_offset, snapshot.history_size);

        let links = links_from_snapshot(&snapshot, CWD, Some(HOME));
        assert_eq!(links.len(), 1, "{links:?}");
        let range = links[0].range;
        let viewport_row = viewport_row_for_buffer_row(&snapshot, range.start.y).unwrap();
        assert_eq!(range.start.y, base + viewport_row + 1);
        assert_eq!(
            viewport_range_for(&snapshot, &range),
            Some(ViewportRange {
                start_row: viewport_row,
                start_col: 0,
                end_row: viewport_row,
                end_col: 16,
            })
        );

        // The pointer on that visible row must find the link once the absolute
        // viewport offset is applied, not treat it as row 0.
        let grid = Grid {
            cols: snapshot.cols as f64,
            rows: snapshot.rows as f64,
            viewport_y: base as f64,
        };
        let cell_w = 10.0;
        let cell_h = 20.0;
        let screen_box = ScreenBox {
            left: 0.0,
            top: 0.0,
            width: snapshot.cols as f64 * cell_w,
            height: snapshot.rows as f64 * cell_h,
        };
        let pointer = Point {
            x: 0.5 * cell_w,
            y: (viewport_row as f64 + 0.5) * cell_h,
        };
        assert_eq!(link_at_point(&links, pointer, screen_box, grid), Some(&links[0]));
        let wrong_row = Point {
            x: 0.5 * cell_w,
            y: ((viewport_row + 1) as f64 + 0.5) * cell_h,
        };
        if viewport_row + 1 < snapshot.rows {
            assert!(link_at_point(&links, wrong_row, screen_box, grid).is_none());
        }
    }

    #[test]
    fn hit_testing_uses_buffer_cell_at_and_pointer_bounds() {
        let links = vec![TerminalLink {
            target: LinkTarget::Url {
                url: "https://example.com".to_string(),
            },
            display_text: "https://example.com".to_string(),
            range: BufferRange {
                start: mt_workspace_model::logical_lines::BufferPos { x: 5, y: 5023 },
                end: mt_workspace_model::logical_lines::BufferPos { x: 9, y: 5023 },
            },
        }];
        let screen_box = ScreenBox {
            left: 0.0,
            top: 0.0,
            width: 1000.0,
            height: 460.0,
        };
        let grid = Grid {
            cols: 100.0,
            rows: 46.0,
            viewport_y: 4977.0,
        };
        // col 4 (0-based) -> x=5, row 45 -> y=5023.
        let inside = Point {
            x: 45.0,
            y: 455.0,
        };
        assert!(link_at_point(&links, inside, screen_box, grid).is_some());
        let before = Point {
            x: 35.0,
            y: 455.0,
        };
        assert!(link_at_point(&links, before, screen_box, grid).is_none());
        let above = Point {
            x: 45.0,
            y: 435.0,
        };
        assert!(link_at_point(&links, above, screen_box, grid).is_none());
        let outside = Point {
            x: -5.0,
            y: 455.0,
        };
        assert!(link_at_point(&links, outside, screen_box, grid).is_none());
        let flat = ScreenBox {
            width: 0.0,
            ..screen_box
        };
        assert!(link_at_point(&links, inside, flat, grid).is_none());
    }

    #[test]
    fn invalid_and_unresolvable_links_are_rejected() {
        assert!(file_links("ls /", CWD, Some(HOME)).is_empty());
        assert!(file_links("cd C:/", CWD, Some(HOME)).is_empty());
        assert!(file_links("src/a.ts", "relative/dir", None).is_empty());
        assert!(file_links("cat ~/notes.md", "/opt/build", None).is_empty());
        assert!(file_links("hello world", CWD, Some(HOME)).is_empty());
    }

    #[test]
    fn multiple_paths_and_urls_do_not_overlap() {
        let line = "check src/a.ts and https://example.com/a/b.ts plus src/b.ts:2";
        let links = extract_links_from_line(line, CWD, Some(HOME));
        assert_eq!(links.len(), 3, "{links:?}");
        for pair in links.windows(2) {
            assert!(pair[0].end_index <= pair[1].start_index, "{links:?}");
        }
        assert!(matches!(&links[0].target, LinkTarget::File { path, .. } if path.ends_with("/src/a.ts")));
        assert!(matches!(&links[1].target, LinkTarget::Url { url } if url == "https://example.com/a/b.ts"));
        assert!(matches!(&links[2].target, LinkTarget::File { line: Some(2), .. }));
    }

    #[test]
    fn existing_link_filter_uses_disk_and_hover_candidates() {
        let mut terminal = Terminal::new(60, 4);
        terminal.feed(b"diff src/a.ts src/b.ts\r\n");
        let snapshot = terminal.snapshot(&TermColors::dark());
        // With no real files on disk, only URL links survive the existence check.
        let existing = links_from_snapshot_existing(&snapshot, CWD, Some(HOME));
        assert!(existing.is_empty(), "{existing:?}");

        let dir = std::env::temp_dir().join(format!(
            "mt-links-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.ts"), "x").unwrap();
        std::fs::write(dir.join("src/b.ts"), "y").unwrap();
        let cwd = dir.to_string_lossy().replace('\\', "/");
        let links = links_from_snapshot_existing(&snapshot, &cwd, Some(HOME));
        let paths: Vec<&str> = links
            .iter()
            .filter_map(|link| match &link.target {
                LinkTarget::File { path, .. } => Some(path.as_str()),
                LinkTarget::Url { .. } => None,
            })
            .collect();
        assert!(paths.contains(&format!("{cwd}/src/a.ts").as_str()), "{paths:?}");
        assert!(paths.contains(&format!("{cwd}/src/b.ts").as_str()), "{paths:?}");
        assert_eq!(links.len(), 2, "{links:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn link_activation_matches_platform_modifier_rule() {
        assert!(is_link_activation(true, false, false, false));
        assert!(!is_link_activation(true, false, true, false), "Shift selects text");
        assert!(!is_link_activation(false, true, false, false), "Windows key is not Ctrl");
        assert!(is_link_activation(false, true, false, true), "Cmd on macOS");
        assert!(!is_link_activation(true, false, false, true), "Ctrl is not the mac modifier");
        assert!(!is_link_activation(false, true, true, true));
    }

    #[test]
    fn shift_ctrl_activation_maps_to_open_with_default() {
        assert_eq!(link_activation_shift(true, false, false, false), Some(false));
        assert_eq!(link_activation_shift(true, false, true, false), Some(true));
        assert_eq!(link_activation_shift(false, true, false, false), None);
        assert_eq!(link_activation_shift(false, true, false, true), Some(false));
        assert_eq!(link_activation_shift(false, true, true, true), Some(true));
        assert_eq!(link_activation_shift(true, false, false, true), None);
        assert_eq!(link_activation_shift(false, false, false, false), None);
        assert_eq!(link_activation_shift(false, false, true, false), None);
    }

    #[test]
    fn balanced_parentheses_in_url_keep_inner_paren_and_trim_outer() {
        let line = "see (https://en.wikipedia.org/wiki/Rust_(lang)) for more";
        let urls = url_links(line);
        assert_eq!(urls, vec!["https://en.wikipedia.org/wiki/Rust_(lang)"]);

        let bracketed = "check [https://example.com/a[1]].";
        assert_eq!(url_links(bracketed), vec!["https://example.com/a[1]"]);

        let upper = "open HTTP://EXAMPLE.COM/Path,";
        assert_eq!(url_links(upper), vec!["HTTP://EXAMPLE.COM/Path"]);
    }

    #[test]
    fn mailto_trims_trailing_punctuation_and_rejects_empty_parts() {
        assert_eq!(
            url_links("email mailto:user@host.com, or mailto:a@b.org?subject=hi."),
            vec!["mailto:user@host.com", "mailto:a@b.org?subject=hi"]
        );
        assert!(!validate_link_url("mailto:user@"));
        assert!(!validate_link_url("mailto:@host.com"));
        assert!(!validate_link_url("mailto:"));
        assert!(url_links("mailto:user@ mailto:@host.com").is_empty());
    }

    #[test]
    fn existing_snapshot_links_keep_duplicate_file_occurrences_drop_missing_and_deleted() {
        let dir = std::env::temp_dir().join(format!(
            "mt-links-mjs-parity-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let present = dir.join("probe.rs");
        std::fs::write(&present, "fn main() {}\n").unwrap();
        let present_str = present.to_string_lossy().replace('\\', "/");
        let missing_str = format!("{present_str}.nope-not-here-9931");
        let cwd = dir.to_string_lossy().replace('\\', "/");

        let mut terminal = Terminal::new(220, 4);
        let line = format!("at {present_str} and {missing_str} and {present_str}:12:5 end\r\n");
        terminal.feed(line.as_bytes());
        let snapshot = terminal.snapshot(&TermColors::dark());
        let links = links_from_snapshot_existing(&snapshot, &cwd, Some(HOME));

        // Plain occurrence and :12:5 occurrence both survive; missing file is dropped.
        assert!(
            links.iter().any(|l| matches!(
                &l.target,
                LinkTarget::File { path, line: None, column: None } if path == &present_str
            )),
            "expected plain occurrence in {links:?}"
        );
        assert!(
            links.iter().any(|l| matches!(
                &l.target,
                LinkTarget::File { path, line: Some(12), column: Some(5) } if path == &present_str
            )),
            "expected :12:5 occurrence in {links:?}"
        );
        assert!(
            !links.iter().any(|l| matches!(
                &l.target,
                LinkTarget::File { path, .. } if path.contains("nope-not-here")
            )),
            "missing file must not become a link: {links:?}"
        );
        // Each spot on the line yields one link (unique ranges).
        let unique_ranges: std::collections::HashSet<_> = links
            .iter()
            .map(|l| (l.range.start.x, l.range.start.y, l.range.end.x, l.range.end.y))
            .collect();
        assert_eq!(unique_ranges.len(), links.len());
        assert_eq!(links.len(), 2, "{links:?}");

        // Deleting the file removes it from subsequent existence scans.
        std::fs::remove_file(&present).unwrap();
        let after_delete = links_from_snapshot_existing(&snapshot, &cwd, Some(HOME));
        assert!(after_delete.is_empty(), "{after_delete:?}");

        std::fs::remove_dir_all(&dir).ok();
    }
}
