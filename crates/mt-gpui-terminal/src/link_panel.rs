//! Terminal link hover panel: model, file/URL preview and placement.
//!
//! Port of the 0.9.9 renderer's `link-panel.ts` / hover half of `file-links.ts`
//! plus the surrounding-code preview this GPUI terminal offers on top:
//!
//! - [`LINK_PANEL_DWELL_MS`] (140 ms) after the pointer rests on a link;
//! - [`LINK_PANEL_GRACE_MS`] (260 ms) after it leaves, so the panel can be
//!   reached and clicked;
//! - placement beside the pointer, flipping left/up when the host runs out of
//!   room and clamped to the edge (same arithmetic as `place` in link-panel.ts);
//! - files show the resolved path with `:line[:col]`, a read-only snippet
//!   around the line (bounded size, binary guard, encoding guard) and action
//!   rows; URLs show host/path and open/copy rows.
//!
//! Everything here is pure state and filesystem reads; the GPUI view wires
//! pointer events and timers to [`LinkPanelState`], paints
//! [`LinkPanelContent`], and emits [`crate::view::TerminalPanelEvent`] for
//! picked rows. Rendering lives in `element.rs`.

use std::fs;
use std::io::ErrorKind;
use std::path::Path as FsPath;

use mt_workspace_model::logical_lines::BufferRange;

use crate::links::LinkTarget;

/// How long the pointer must rest on a link before the panel appears.
pub const LINK_PANEL_DWELL_MS: u64 = 140;
/// How long the panel survives the pointer leaving the link.
pub const LINK_PANEL_GRACE_MS: u64 = 260;
/// Gap between the pointer and the panel's corner.
pub const PANEL_OFFSET: f64 = 12.0;
/// Closest the panel may come to an edge of its host.
pub const PANEL_EDGE: f64 = 6.0;
/// Height of one action row (shared by painting and hit testing).
pub const PANEL_ROW_H: f64 = 24.0;
/// How far the second level overlaps the panel that opened it (old
/// `SUBMENU_OVERLAP`): the pointer never crosses a gap between the two.
pub const SUBMENU_OVERLAP: f64 = 8.0;
/// Inner padding above/below the second-level rows.
pub const SUBMENU_PAD: f64 = 8.0;

/// Read limits for the snippet preview. These bound work on program-controlled
/// paths printed in terminal output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewLimits {
    /// Larger files are refused (no partial reads that could mislead).
    pub max_bytes: u64,
    /// Maximum snippet lines shown.
    pub max_lines: usize,
    /// Context lines before and after the focus line.
    pub context_lines: usize,
    /// Maximum characters per displayed line (truncation appends `…`).
    pub max_line_chars: usize,
}

impl Default for PreviewLimits {
    fn default() -> Self {
        Self {
            max_bytes: 256 * 1024,
            max_lines: 12,
            context_lines: 3,
            max_line_chars: 200,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewError {
    Missing,
    IsDirectory,
    Binary,
    TooLarge,
    LineOutOfRange,
    Unreadable(String),
}

impl PreviewError {
    /// Short English reason shown in the panel.
    pub fn message(&self) -> String {
        match self {
            PreviewError::Missing => "File not found".to_owned(),
            PreviewError::IsDirectory => "Directory".to_owned(),
            PreviewError::Binary => "Binary file".to_owned(),
            PreviewError::TooLarge => "File too large to preview".to_owned(),
            PreviewError::LineOutOfRange => "Line is outside this file".to_owned(),
            PreviewError::Unreadable(reason) => format!("Cannot read file: {reason}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewLine {
    /// 1-based line number in the file.
    pub number: usize,
    pub text: String,
    /// True for the line the link points at (highlighted).
    pub focus: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilePreview {
    pub path: String,
    /// Native separators for display (Windows `\`), normalized path otherwise.
    pub display_path: String,
    pub line: Option<i64>,
    pub column: Option<i64>,
    pub is_directory: bool,
    pub lines: Vec<PreviewLine>,
    pub total_lines: Option<usize>,
    pub truncated: bool,
    pub error: Option<PreviewError>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlPreview {
    pub url: String,
    pub scheme: String,
    pub host: String,
    pub path: String,
}

/// An installed program that can open files (`mt-core` `OpenerOption` with
/// `files == true`). The terminal only reports the pick; the shell opens it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkOpenEditor {
    pub id: String,
    pub label: String,
}

/// Presentation Reviewer menu availability reported by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReviewerMenu {
    /// Plugin is enabled in Settings → Plugins.
    pub enabled: bool,
    /// Lowercase extensions accepted by the plugin (`SUPPORTED_EXTENSIONS`).
    pub extensions: &'static [&'static str],
}

impl Default for ReviewerMenu {
    fn default() -> Self {
        Self { enabled: false, extensions: &[] }
    }
}

impl ReviewerMenu {
    /// Whether the file at `path` should get the reviewer row.
    pub fn allows(&self, path: &str) -> bool {
        if !self.enabled {
            return false;
        }
        let Some(ext) = FsPath::new(path).extension().and_then(|e| e.to_str()) else {
            return false;
        };
        let ext = ext.to_ascii_lowercase();
        self.extensions.iter().any(|allowed| allowed.eq_ignore_ascii_case(&ext))
    }
}

/// One action row in the panel (mirrors `FileLinkRow`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkPanelRow {
    pub id: String,
    pub label: String,
    pub hint: Option<String>,
    pub action: LinkPanelAction,
    /// Second-level rows drawn beside this row (old `FileLinkRow.submenu`).
    /// Non-empty only on a row whose action is [`LinkPanelAction::Submenu`].
    pub submenu: Vec<LinkPanelRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkPanelAction {
    /// Open the file/URL (folder and URL rows; Ctrl+click runs this directly).
    Open,
    /// Open with the OS default program (Shift+Ctrl+click).
    OpenWithDefault,
    /// Open the file in the built-in Presentation Reviewer plugin.
    OpenInReviewer,
    /// Row that only opens its second level; never emitted as a picked action.
    Submenu,
    /// Open the file in a named installed editor (`openFileWith` in 0.9.9).
    /// Emitted as [`crate::view::TerminalPanelEvent::Action`]; the view itself
    /// never launches a program.
    OpenInEditor {
        opener_id: String,
        line: Option<i64>,
        column: Option<i64>,
    },
    Reveal,
    CopyPath,
    OpenUrl,
    CopyUrl,
}

/// What the panel shows once visible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkPanelContent {
    pub target: LinkTarget,
    /// Header: display path with `:line[:col]` or the URL.
    pub header: String,
    pub preview: Option<FilePreview>,
    pub url: Option<UrlPreview>,
    pub rows: Vec<LinkPanelRow>,
}

/// The display path with native separators (Windows backslashes).
pub fn display_path(path: &str, windows: bool) -> String {
    if windows {
        path.replace('/', "\\")
    } else {
        path.to_owned()
    }
}

fn is_windows_platform() -> bool {
    cfg!(windows)
}

/// Header for a file target: native path plus `:line[:col]`.
pub fn file_link_label(path: &str, line: Option<i64>, column: Option<i64>, windows: bool) -> String {
    let base = display_path(path, windows);
    match line {
        None => base,
        Some(line) => match column {
            None => format!("{base}:{line}"),
            Some(column) => format!("{base}:{line}:{column}"),
        },
    }
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn lines_from_text(
    text: &str,
    focus_line: Option<usize>,
    limits: PreviewLimits,
) -> (Vec<PreviewLine>, usize) {
    if text.is_empty() {
        return (Vec::new(), 0);
    }
    let all: Vec<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    // A trailing newline yields one empty phantom line; don't count it.
    let total = if text.ends_with('\n') && all.len() > 1 {
        all.len() - 1
    } else {
        all.len()
    };
    if total == 0 {
        return (Vec::new(), 0);
    }
    let (start, end) = match focus_line {
        Some(line) => {
            let line = line.clamp(1, total);
            let start = line.saturating_sub(limits.context_lines + 1) + 1;
            let end = (line + limits.context_lines).min(total);
            (start, end)
        }
        None => (1, total.min(limits.max_lines)),
    };
    let mut window_end = end;
    if window_end - start + 1 > limits.max_lines {
        window_end = start + limits.max_lines - 1;
    }
    let mut lines = Vec::with_capacity(window_end.saturating_sub(start) + 1);
    for number in start..=window_end {
        let raw = all.get(number - 1).copied().unwrap_or("");
        lines.push(PreviewLine {
            number,
            text: truncate_chars(raw, limits.max_line_chars),
            focus: focus_line == Some(number),
        });
    }
    (lines, total)
}

fn io_error_to_preview_error(error: &std::io::Error) -> PreviewError {
    match error.kind() {
        ErrorKind::NotFound => PreviewError::Missing,
        ErrorKind::PermissionDenied => PreviewError::Unreadable("permission denied".to_owned()),
        other => PreviewError::Unreadable(other.to_string()),
    }
}

/// Extract a snippet preview from decoded file bytes. Pure so tests can pin
/// binary / line-range rules without touching the filesystem.
pub fn preview_from_bytes(
    path: &str,
    bytes: &[u8],
    line: Option<i64>,
    column: Option<i64>,
    is_directory: bool,
    limits: PreviewLimits,
) -> FilePreview {
    let base = FilePreview {
        path: path.to_owned(),
        display_path: display_path(path, is_windows_platform()),
        line,
        column,
        is_directory,
        lines: Vec::new(),
        total_lines: None,
        truncated: false,
        error: None,
    };
    let mut preview = base;
    // NUL in the first chunk is the binary guard (matches git/xterm heuristics).
    if bytes.iter().take(8192).any(|&b| b == 0) {
        preview.error = Some(PreviewError::Binary);
        return preview;
    }
    let text = String::from_utf8_lossy(bytes);
    let focus = line.filter(|&n| n >= 1).map(|n| n as usize);
    if line.is_some_and(|n| n < 1) {
        preview.error = Some(PreviewError::LineOutOfRange);
        return preview;
    }
    // Count lines first so an out-of-range focus can be reported (not clamped
    // silently, which would open the panel on the wrong line).
    let (lines, total) = lines_from_text(&text, focus, limits);
    if let Some(focus) = focus {
        if focus > total {
            preview.total_lines = Some(total);
            preview.error = Some(PreviewError::LineOutOfRange);
            return preview;
        }
    }
    preview.lines = lines;
    preview.total_lines = Some(total);
    let wanted_lines = match focus {
        Some(_) => (2 * limits.context_lines + 1).min(limits.max_lines),
        None => limits.max_lines,
    };
    preview.truncated = total > wanted_lines;
    preview
}

/// Read a bounded snippet preview of `path` (read-only).
pub fn read_file_preview(
    path: &str,
    line: Option<i64>,
    column: Option<i64>,
    limits: PreviewLimits,
) -> FilePreview {
    let fs_path = FsPath::new(path);
    let meta = match fs::metadata(fs_path) {
        Ok(meta) => meta,
        Err(error) => {
            let mut preview = preview_from_bytes(path, &[], line, column, false, limits);
            preview.error = Some(io_error_to_preview_error(&error));
            return preview;
        }
    };
    if meta.is_dir() {
        let mut preview = preview_from_bytes(path, &[], line, column, true, limits);
        preview.error = None;
        return preview;
    }
    if meta.len() > limits.max_bytes {
        let mut preview = preview_from_bytes(path, &[], line, column, false, limits);
        preview.error = Some(PreviewError::TooLarge);
        return preview;
    }
    match fs::read(fs_path) {
        Ok(bytes) => preview_from_bytes(path, &bytes, line, column, false, limits),
        Err(error) => {
            let mut preview = preview_from_bytes(path, &[], line, column, false, limits);
            preview.error = Some(io_error_to_preview_error(&error));
            preview
        }
    }
}

/// Parse a validated URL into scheme/host/path for the panel header.
pub fn preview_url(url: &str) -> UrlPreview {
    let (scheme, rest) = url
        .split_once(':')
        .map(|(s, r)| (s.to_ascii_lowercase(), r))
        .unwrap_or_else(|| (String::new(), url));
    if scheme == "mailto" {
        let address = rest.split('?').next().unwrap_or(rest);
        return UrlPreview {
            url: url.to_owned(),
            scheme,
            host: address.to_owned(),
            path: String::new(),
        };
    }
    let after = rest.trim_start_matches("//");
    let (host_port, path_and_query) = match after.find(['/', '?', '#']) {
        Some(idx) => (&after[..idx], &after[idx..]),
        None => (after, ""),
    };
    let host = host_port.split(['?', '#']).next().unwrap_or(host_port);
    UrlPreview {
        url: url.to_owned(),
        scheme,
        host: host.to_owned(),
        path: path_and_query.to_owned(),
    }
}

fn ctrl_hint() -> String {
    if cfg!(target_os = "macos") {
        "⌘ + Click".to_owned()
    } else {
        "Ctrl + Click".to_owned()
    }
}

fn shift_ctrl_hint() -> String {
    if cfg!(target_os = "macos") {
        "⇧⌘ + Click".to_owned()
    } else {
        "Shift + Ctrl + Click".to_owned()
    }
}

/// Hint shown in place of a shortcut on a missing target's only row.
pub const MISSING_FILE_HINT: &str = "not on this machine";

fn leaf_row(
    id: &str,
    label: &str,
    hint: Option<String>,
    action: LinkPanelAction,
) -> LinkPanelRow {
    LinkPanelRow {
        id: id.to_owned(),
        label: label.to_owned(),
        hint,
        action,
        submenu: Vec::new(),
    }
}

/// Rows for a path that is named but absent from this disk (old
/// `fileLinkRows` missing branch): nothing on disk can open it, so the path
/// itself is the only action, with the reason in the hint slot.
pub fn missing_file_link_rows() -> Vec<LinkPanelRow> {
    vec![leaf_row(
        "link:copy",
        "Copy path",
        Some(MISSING_FILE_HINT.to_owned()),
        LinkPanelAction::CopyPath,
    )]
}

/// Action rows for a file/directory target, matching `fileLinkRows` (without
/// installed editors; see [`file_link_rows_for`]).
pub fn file_link_rows(is_directory: bool) -> Vec<LinkPanelRow> {
    file_link_rows_for(is_directory, false, &[], None, None, false)
}

/// Full old `fileLinkRows`: missing → Copy path only; directory → Open folder,
/// reveal, and copy (no editor/default rows); existing file → editor submenu
/// (when installed editors exist), default app, reveal, and copy.
pub fn file_link_rows_for(
    is_directory: bool,
    missing: bool,
    editors: &[LinkOpenEditor],
    line: Option<i64>,
    column: Option<i64>,
    reviewer_eligible: bool,
) -> Vec<LinkPanelRow> {
    if missing {
        return missing_file_link_rows();
    }
    let mut rows = Vec::new();
    if !is_directory && reviewer_eligible {
        rows.push(leaf_row(
            "link:reviewer",
            "Open in Presentation Reviewer",
            Some(ctrl_hint()),
            LinkPanelAction::OpenInReviewer,
        ));
    }
    if is_directory {
        rows.push(leaf_row(
            "link:folder",
            "Open folder",
            Some(ctrl_hint()),
            LinkPanelAction::Open,
        ));
    } else {
        if !editors.is_empty() {
            let submenu = editors
                .iter()
                .enumerate()
                .map(|(index, editor)| {
                    leaf_row(
                        &format!("link:editor:{}", editor.id),
                        &format!("Open in {}", editor.label),
                        // Only the first editor carries the shortcut: Ctrl+click
                        // runs that one without opening the flyout.
                        (index == 0).then(ctrl_hint),
                        LinkPanelAction::OpenInEditor {
                            opener_id: editor.id.clone(),
                            line,
                            column,
                        },
                    )
                })
                .collect();
            rows.push(LinkPanelRow {
                id: "link:editor".to_owned(),
                label: "Open in…".to_owned(),
                hint: None,
                action: LinkPanelAction::Submenu,
                submenu,
            });
        }
        rows.push(leaf_row(
            "link:default",
            "Open with default app",
            Some(shift_ctrl_hint()),
            LinkPanelAction::OpenWithDefault,
        ));
    }
    rows.push(leaf_row(
        "link:reveal",
        if cfg!(target_os = "macos") {
            "Reveal in Finder"
        } else {
            "Reveal in File Explorer"
        },
        None,
        LinkPanelAction::Reveal,
    ));
    rows.push(leaf_row(
        "link:copy",
        "Copy path",
        None,
        LinkPanelAction::CopyPath,
    ));
    rows
}

/// Action rows for a URL target.
pub fn url_link_rows() -> Vec<LinkPanelRow> {
    vec![
        leaf_row(
            "link:open-url",
            "Open link",
            Some(ctrl_hint()),
            LinkPanelAction::OpenUrl,
        ),
        leaf_row(
            "link:copy-url",
            "Copy link",
            None,
            LinkPanelAction::CopyUrl,
        ),
    ]
}

/// Build the panel content for a resolved target (no installed editors).
pub fn content_for_target(target: &LinkTarget, limits: PreviewLimits) -> LinkPanelContent {
    content_for_target_with(target, limits, &[], ReviewerMenu::default())
}

/// Build the panel content for a resolved target with the installed editors
/// the host reported. A missing file keeps only `Copy path` and shows no
/// preview ("File not found" would be noise on a path quoted from another
/// machine).
pub fn content_for_target_with(
    target: &LinkTarget,
    limits: PreviewLimits,
    editors: &[LinkOpenEditor],
    reviewer: ReviewerMenu,
) -> LinkPanelContent {
    match target {
        LinkTarget::File {
            path,
            line,
            column,
        } => {
            let preview = read_file_preview(path, *line, *column, limits);
            let missing = preview.error == Some(PreviewError::Missing);
            let is_directory = !missing && preview.is_directory;
            let reviewer_eligible = !missing && !is_directory && reviewer.allows(path);
            LinkPanelContent {
                target: target.clone(),
                header: file_link_label(path, *line, *column, is_windows_platform()),
                preview: (!missing).then_some(preview),
                url: None,
                rows: file_link_rows_for(is_directory, missing, editors, *line, *column, reviewer_eligible),
            }
        }
        LinkTarget::Url { url } => {
            let parsed = preview_url(url);
            LinkPanelContent {
                target: target.clone(),
                header: url.clone(),
                preview: None,
                url: Some(parsed),
                rows: url_link_rows(),
            }
        }
    }
}

/// A rectangle in host-relative logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.x + self.width && y >= self.y && y <= self.y + self.height
    }
}

/// Place a panel of `panel_w` × `panel_h` beside pointer `(px, py)` inside a
/// host of `host_w` × `host_h`, in host-relative coordinates.
///
/// Mirrors `place()` in link-panel.ts: offset down-right, flip left when the
/// right edge runs out, flip up when the bottom runs out, clamp to the edge.
pub fn place_panel(
    px: f64,
    py: f64,
    panel_w: f64,
    panel_h: f64,
    host_w: f64,
    host_h: f64,
) -> Rect {
    let mut left = px + PANEL_OFFSET;
    let mut top = py + PANEL_OFFSET;
    if left + panel_w > host_w - PANEL_EDGE {
        left = px - panel_w - PANEL_OFFSET;
    }
    if top + panel_h > host_h - PANEL_EDGE {
        top = py - panel_h - PANEL_OFFSET;
    }
    let max_left = (host_w - panel_w - PANEL_EDGE).max(PANEL_EDGE);
    let max_top = (host_h - panel_h - PANEL_EDGE).max(PANEL_EDGE);
    Rect {
        x: left.clamp(PANEL_EDGE, max_left),
        y: top.clamp(PANEL_EDGE, max_top),
        width: panel_w,
        height: panel_h,
    }
}

/// Measured size of a second-level flyout (rows only, no header). Matches
/// the old `.term-link-panel.is-submenu` clamp (190–320 px wide).
pub fn submenu_size(rows: &[LinkPanelRow]) -> (f64, f64) {
    const CHAR_W: f64 = 7.4;
    let row_width = rows
        .iter()
        .map(|r| {
            (r.label.chars().count()
                + r.hint.as_deref().map(|h| h.chars().count() + 2).unwrap_or(0))
                as f64
                * CHAR_W
                + 32.0
        })
        .fold(0.0, f64::max);
    let width = row_width.clamp(190.0, 320.0);
    let height = SUBMENU_PAD * 2.0 + rows.len() as f64 * PANEL_ROW_H;
    (width, height)
}

/// Place a submenu beside the row that opened it: overlapped onto the panel's
/// edge on the right, flipped to the left when the host runs out of room, and
/// aligned with the row top (clamped into the host). Mirrors `onRowEnter`'s
/// placement arithmetic in `link-panel.ts`.
pub fn place_submenu(
    panel: Rect,
    row_top_in_panel: f64,
    sub_w: f64,
    sub_h: f64,
    host_w: f64,
    host_h: f64,
) -> Rect {
    let fits_right = panel.x + panel.width + sub_w - SUBMENU_OVERLAP <= host_w - PANEL_EDGE;
    let requested_left = if fits_right {
        panel.x + panel.width - SUBMENU_OVERLAP
    } else {
        panel.x - sub_w + SUBMENU_OVERLAP
    };
    let max_left = (host_w - sub_w - PANEL_EDGE).max(PANEL_EDGE);
    let left = requested_left.clamp(PANEL_EDGE, max_left);
    let wanted_top = panel.y + row_top_in_panel;
    let max_top = (host_h - sub_h - PANEL_EDGE).max(PANEL_EDGE);
    let top = wanted_top.clamp(PANEL_EDGE, max_top);
    Rect {
        x: left,
        y: top,
        width: sub_w,
        height: sub_h,
    }
}

/// Row index under a host-relative point for a rect of `row_count` rows.
pub fn panel_row_index(
    pointer: PanelPoint,
    rect: Rect,
    rows_top: f64,
    row_height: f64,
    row_count: usize,
) -> Option<usize> {
    if !rect.contains(pointer.x, pointer.y) || pointer.y < rect.y + rows_top {
        return None;
    }
    let rel = pointer.y - rect.y - rows_top;
    let index = (rel / row_height.max(1.0)).floor() as usize;
    (index < row_count).then_some(index)
}

/// Pointer position in host-relative pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelPoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Debug, PartialEq)]
#[derive(Default)]
enum PanelPhase {
    #[default]
    Hidden,
    Waiting {
        target: LinkTarget,
        range: BufferRange,
        pointer: PanelPoint,
        deadline_ms: u64,
    },
    Visible {
        content: Box<LinkPanelContent>,
        range: BufferRange,
        pointer: PanelPoint,
    },
}

/// Pure hover-panel state machine.
///
/// The view calls [`hover`](Self::hover) on pointer moves over a link,
/// [`tick`](Self::tick) when the returned deadline elapses, [`leave`](Self::leave)
/// / [`panel_enter`](Self::panel_enter) / [`panel_leave`](Self::panel_leave)
/// as the pointer crosses the panel boundary, and [`dismiss`](Self::dismiss)
/// on scroll, Escape, click or output invalidation.
#[derive(Clone, Debug, Default)]
pub struct LinkPanelState {
    phase: PanelPhase,
    /// Pointer is over the panel itself (cancels grace and keeps it open).
    over_panel: bool,
    /// Position of a link activation that just dismissed the panel: hovering the
    /// same spot again must not pop it back up until the pointer moves.
    dismissed_at: Option<PanelPoint>,
    grace_deadline_ms: Option<u64>,
    limits: PreviewLimits,
    openers: Vec<LinkOpenEditor>,
    reviewer: ReviewerMenu,
}


impl LinkPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_limits(limits: PreviewLimits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }

    /// Installed file-opening editors supplied by the host; used when the
    /// panel content is built on show.
    pub fn set_openers(&mut self, openers: Vec<LinkOpenEditor>) {
        self.openers = openers;
    }

    pub fn openers(&self) -> &[LinkOpenEditor] {
        &self.openers
    }

    pub fn set_reviewer_menu(&mut self, reviewer: ReviewerMenu) {
        self.reviewer = reviewer;
    }

    pub fn reviewer_menu(&self) -> ReviewerMenu {
        self.reviewer
    }

    pub fn is_visible(&self) -> bool {
        matches!(self.phase, PanelPhase::Visible { .. })
    }

    pub fn is_waiting(&self) -> bool {
        matches!(self.phase, PanelPhase::Waiting { .. })
    }

    pub fn content(&self) -> Option<&LinkPanelContent> {
        match &self.phase {
            PanelPhase::Visible { content, .. } => Some(content),
            _ => None,
        }
    }

    pub fn pointer(&self) -> Option<PanelPoint> {
        match &self.phase {
            PanelPhase::Waiting { pointer, .. } | PanelPhase::Visible { pointer, .. } => {
                Some(*pointer)
            }
            PanelPhase::Hidden => None,
        }
    }

    /// The buffer range the panel currently describes (visible or waiting).
    pub fn range(&self) -> Option<&BufferRange> {
        match &self.phase {
            PanelPhase::Waiting { range, .. } | PanelPhase::Visible { range, .. } => Some(range),
            PanelPhase::Hidden => None,
        }
    }

    pub fn target(&self) -> Option<&LinkTarget> {
        match &self.phase {
            PanelPhase::Waiting { target, .. } => Some(target),
            PanelPhase::Visible { content, .. } => Some(&content.target),
            PanelPhase::Hidden => None,
        }
    }

    pub fn over_panel(&self) -> bool {
        self.over_panel
    }

    /// Remember where a link was activated so the same stationary pointer does
    /// not immediately re-open the panel.
    pub fn dismiss_at(&mut self, pointer: PanelPoint) {
        self.dismissed_at = Some(pointer);
        self.hide();
    }

    /// Pointer moved: clears the dismissal guard once it is a new position.
    pub fn pointer_moved(&mut self, pointer: PanelPoint) {
        if let Some(at) = self.dismissed_at {
            if at != pointer {
                self.dismissed_at = None;
            }
        }
    }

    pub fn dismissed_at(&self) -> Option<PanelPoint> {
        self.dismissed_at
    }

    fn hide(&mut self) {
        self.phase = PanelPhase::Hidden;
        self.over_panel = false;
        self.grace_deadline_ms = None;
    }

    /// Explicit dismiss (scroll, Escape, click, output changed under pointer).
    pub fn dismiss(&mut self) {
        self.hide();
    }

    /// Pointer hovered a link at `pointer`. Returns `Some(deadline_ms)` when the
    /// caller must schedule a timer for [`tick`](Self::tick) at that time.
    ///
    /// Returns `None` when no timer is needed: the panel is already waiting for
    /// this exact link, is already showing it, or the pointer is at the
    /// just-dismissed position.
    pub fn hover(
        &mut self,
        target: LinkTarget,
        range: BufferRange,
        pointer: PanelPoint,
        now_ms: u64,
    ) -> Option<u64> {
        self.pointer_moved(pointer);
        if self.dismissed_at == Some(pointer) {
            return None;
        }
        self.over_panel = false;
        self.grace_deadline_ms = None;
        match &self.phase {
            PanelPhase::Visible { content, range: r, .. }
                if content.target == target && *r == range =>
            {
                // Still on the same link: follow the pointer for placement.
                if let PanelPhase::Visible { pointer: p, .. } = &mut self.phase {
                    *p = pointer;
                }
                return None;
            }
            PanelPhase::Waiting {
                target: t,
                range: r,
                ..
            } if *t == target && *r == range => {
                if let PanelPhase::Waiting { pointer: p, .. } = &mut self.phase {
                    *p = pointer;
                }
                return None;
            }
            _ => {}
        }
        let deadline = now_ms.saturating_add(LINK_PANEL_DWELL_MS);
        self.phase = PanelPhase::Waiting {
            target,
            range,
            pointer,
            deadline_ms: deadline,
        };
        Some(deadline)
    }

    /// Advance timers. Returns `true` when the visible panel just appeared.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        let show = match &self.phase {
            PanelPhase::Waiting {
                target,
                range,
                pointer,
                deadline_ms,
            } if now_ms >= *deadline_ms => Some((target.clone(), *range, *pointer)),
            PanelPhase::Waiting { .. } => None,
            _ => {
                if let Some(deadline) = self.grace_deadline_ms {
                    if now_ms >= deadline && !self.over_panel {
                        self.hide();
                    }
                }
                None
            }
        };
        if let Some((target, range, pointer)) = show {
            let content = content_for_target_with(&target, self.limits, &self.openers, self.reviewer);
            self.phase = PanelPhase::Visible {
                content: Box::new(content),
                range,
                pointer,
            };
            self.grace_deadline_ms = None;
            true
        } else {
            false
        }
    }

    /// Pointer left the link. Returns a grace deadline to schedule when the
    /// panel is visible; `None` when it was only waiting (cancelled at once).
    pub fn leave(&mut self, now_ms: u64) -> Option<u64> {
        match self.phase {
            PanelPhase::Waiting { .. } => {
                self.phase = PanelPhase::Hidden;
                None
            }
            PanelPhase::Visible { .. } => {
                if self.over_panel {
                    return None;
                }
                let deadline = now_ms.saturating_add(LINK_PANEL_GRACE_MS);
                self.grace_deadline_ms = Some(deadline);
                Some(deadline)
            }
            PanelPhase::Hidden => None,
        }
    }

    /// Pointer entered the panel: stand down any scheduled hide.
    pub fn panel_enter(&mut self) {
        self.over_panel = true;
        self.grace_deadline_ms = None;
    }

    /// Pointer left the panel. Returns a grace deadline to schedule.
    pub fn panel_leave(&mut self, now_ms: u64) -> Option<u64> {
        self.over_panel = false;
        if !self.is_visible() {
            return None;
        }
        let deadline = now_ms.saturating_add(LINK_PANEL_GRACE_MS);
        self.grace_deadline_ms = Some(deadline);
        Some(deadline)
    }

    /// True when `now_ms` is past a scheduled hide (and the pointer is not on
    /// the panel). Callers can poll this instead of scheduling a second timer.
    pub fn should_hide(&self, now_ms: u64) -> bool {
        self.grace_deadline_ms
            .is_some_and(|deadline| now_ms >= deadline && !self.over_panel)
    }

    /// The panel's current rectangle for a host of `host_w` × `host_h`.
    /// `panel_w` / `panel_h` are the measured content size.
    pub fn rect(&self, panel_w: f64, panel_h: f64, host_w: f64, host_h: f64) -> Option<Rect> {
        let pointer = self.pointer()?;
        Some(place_panel(
            pointer.x, pointer.y, panel_w, panel_h, host_w, host_h,
        ))
    }

    /// Which row (if any) is under a host-relative point, given the panel rect
    /// and the measured row height (rows start after the header + preview).
    pub fn row_at(
        &self,
        pointer: PanelPoint,
        panel_rect: Rect,
        rows_top: f64,
        row_height: f64,
    ) -> Option<usize> {
        let content = self.content()?;
        panel_row_index(pointer, panel_rect, rows_top, row_height, content.rows.len())
    }
}

/// Is a host-relative point inside the given absolute buffer range?
///
/// Pure mirror of `pointerOnLink` in file-links.ts: convert the pointer to a
/// 1-based buffer cell and compare against the range (start/end inclusive,
/// xterm style). Uses the snapshot's viewport offset represented by `grid`.
pub fn pointer_on_range(
    range: &BufferRange,
    pointer: PanelPoint,
    screen: mt_workspace_model::file_links::ScreenBox,
    grid: mt_workspace_model::file_links::Grid,
) -> bool {
    let Some(cell) = mt_workspace_model::file_links::buffer_cell_at(
        mt_workspace_model::file_links::Point {
            x: pointer.x,
            y: pointer.y,
        },
        screen,
        grid,
    ) else {
        return false;
    };
    let x = cell.x.floor() as usize;
    let y = cell.y.floor() as usize;
    if x < 1 || y < 1 || x > grid.cols as usize || y > (grid.viewport_y + grid.rows) as usize {
        return false;
    }
    let within_top = y > range.start.y || (y == range.start.y && x >= range.start.x);
    let within_bottom = y < range.end.y || (y == range.end.y && x <= range.end.x);
    within_top && within_bottom
}

/// Measured content size of a panel for `content` in logical pixels. The
/// element paints with exactly these numbers and the view hit-tests with them.
pub fn panel_size(content: &LinkPanelContent) -> (f64, f64) {
    const CHAR_W: f64 = 7.4;
    const LINE_H: f64 = 17.0;
    const ROW_H: f64 = 24.0;
    let preview_lines = content.preview.as_ref().map(|p| p.lines.len()).unwrap_or(0);
    let error_line = content
        .preview
        .as_ref()
        .and_then(|p| p.error.as_ref())
        .map(|_| 1)
        .unwrap_or(0);
    let url_lines = content
        .url
        .as_ref()
        .map(|u| if u.path.is_empty() { 1 } else { 2 })
        .unwrap_or(0);
    let header_width = content.header.chars().count() as f64 * CHAR_W + 24.0;
    let line_width = content
        .preview
        .as_ref()
        .map(|p| {
            p.lines
                .iter()
                .map(|l| l.text.chars().count() as f64 * CHAR_W + 34.0)
                .fold(0.0, f64::max)
        })
        .unwrap_or(0.0);
    let row_width = content
        .rows
        .iter()
        .map(|r| (r.label.chars().count() + r.hint.as_deref().map(|h| h.chars().count() + 2).unwrap_or(0)) as f64 * CHAR_W + 32.0)
        .fold(0.0, f64::max);
    let width = header_width
        .max(line_width)
        .max(row_width)
        .clamp(210.0, 380.0);
    let text_lines = (preview_lines + error_line + url_lines) as f64;
    let height = 12.0
        + 18.0 // header
        + if text_lines > 0.0 {
            8.0 + text_lines * LINE_H
        } else {
            0.0
        }
        + 6.0
        + content.rows.len() as f64 * ROW_H
        + 8.0;
    (width, height)
}

/// Y offset (from the panel's top) where action rows begin; matches the
/// vertical budget in [`panel_size`].
pub fn panel_rows_top(content: &LinkPanelContent) -> f64 {
    let preview_lines = content.preview.as_ref().map(|p| p.lines.len()).unwrap_or(0);
    let error_line = usize::from(
        content
            .preview
            .as_ref()
            .is_some_and(|p| p.error.is_some()),
    );
    let url_lines = content
        .url
        .as_ref()
        .map(|u| if u.path.is_empty() { 1 } else { 2 })
        .unwrap_or(0);
    let text_lines = (preview_lines + error_line + url_lines) as f64;
    12.0 + 18.0
        + if text_lines > 0.0 {
            8.0 + text_lines * 17.0
        } else {
            0.0
        }
        + 6.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mt-link-panel-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn range(start: (usize, usize), end: (usize, usize)) -> BufferRange {
        mt_workspace_model::logical_lines::BufferRange {
            start: mt_workspace_model::logical_lines::BufferPos {
                x: start.0,
                y: start.1,
            },
            end: mt_workspace_model::logical_lines::BufferPos { x: end.0, y: end.1 },
        }
    }

    fn pointer_on_file(
        target: LinkTarget,
        now_ms: u64,
    ) -> (LinkPanelState, u64) {
        let mut state = LinkPanelState::new();
        let deadline = state
            .hover(
                target,
                range((1, 1), (5, 1)),
                PanelPoint { x: 40.0, y: 30.0 },
                now_ms,
            )
            .unwrap();
        (state, deadline)
    }

    #[test]
    fn dwell_then_show_with_file_preview() {
        let dir = temp_dir("show");
        let file = dir.join("demo.rs");
        let content = "line one\nline two\nline three\nline four\nline five\nline six\n";
        fs::write(&file, content).unwrap();
        let path = file.to_string_lossy().replace('\\', "/");
        let (mut state, deadline) = pointer_on_file(
            LinkTarget::File {
                path: path.clone(),
                line: Some(3),
                column: Some(2),
            },
            1000,
        );
        assert!(state.is_waiting());
        assert!(!state.is_visible());
        assert_eq!(deadline, 1000 + LINK_PANEL_DWELL_MS);
        assert!(!state.tick(deadline - 1));
        assert!(state.tick(deadline));
        let shown = state.content().expect("panel visible");
        assert!(shown.header.ends_with(":3:2"), "{}", shown.header);
        assert!(shown.header.contains("demo.rs"));
        let preview = shown.preview.as_ref().unwrap();
        assert_eq!(preview.total_lines, Some(6));
        let numbers: Vec<usize> = preview.lines.iter().map(|l| l.number).collect();
        assert_eq!(numbers, vec![1, 2, 3, 4, 5, 6]);
        assert_eq!(preview.lines.iter().filter(|l| l.focus).count(), 1);
        assert_eq!(preview.lines[2].text, "line three");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn preview_reports_missing_binary_directory_and_too_large() {
        let limits = PreviewLimits::default();
        let missing = read_file_preview("Z:/definitely/not/here.txt", None, None, limits);
        assert_eq!(missing.error, Some(PreviewError::Missing));

        let binary = preview_from_bytes("C:/x.bin", b"abc\0def", None, None, false, limits);
        assert_eq!(binary.error, Some(PreviewError::Binary));

        let dir = temp_dir("dir");
        let dir_path = dir.to_string_lossy().replace('\\', "/");
        let directory = read_file_preview(&dir_path, None, None, limits);
        assert!(directory.is_directory);
        assert_eq!(directory.error, None);
        assert!(directory.lines.is_empty());

        let big = dir.join("big.txt");
        let text = "a".repeat((limits.max_bytes as usize) + 10);
        fs::write(&big, text).unwrap();
        let too_large = read_file_preview(&big.to_string_lossy(), None, None, limits);
        assert_eq!(too_large.error, Some(PreviewError::TooLarge));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn preview_line_range_and_out_of_range() {
        let text = "a\nb\nc\nd\ne\nf\ng\nh\n";
        let limits = PreviewLimits {
            max_lines: 5,
            context_lines: 1,
            ..PreviewLimits::default()
        };
        let around = preview_from_bytes("C:/x.txt", text.as_bytes(), Some(4), None, false, limits);
        assert_eq!(around.error, None);
        let numbers: Vec<usize> = around.lines.iter().map(|l| l.number).collect();
        assert_eq!(numbers, vec![3, 4, 5]);
        assert!(around.lines[1].focus);

        let out = preview_from_bytes("C:/x.txt", text.as_bytes(), Some(99), None, false, limits);
        assert_eq!(out.error, Some(PreviewError::LineOutOfRange));
        assert!(out.lines.is_empty());
        assert_eq!(out.total_lines, Some(8));

        let zero = preview_from_bytes("C:/x.txt", text.as_bytes(), Some(0), None, false, limits);
        assert_eq!(zero.error, Some(PreviewError::LineOutOfRange));

        let no_line = preview_from_bytes("C:/x.txt", text.as_bytes(), None, None, false, limits);
        assert_eq!(no_line.error, None);
        assert_eq!(no_line.lines.len(), 5);
        assert!(no_line.truncated);
    }

    #[test]
    fn preview_handles_crlf_encoding_and_line_truncation() {
        let limits = PreviewLimits {
            max_line_chars: 10,
            ..PreviewLimits::default()
        };
        let bytes = "héllo\r\nwörld\r\n".as_bytes();
        let preview = preview_from_bytes("C:/u.txt", bytes, Some(1), None, false, limits);
        assert_eq!(preview.lines[0].text, "héllo");
        // Lossy UTF-8 decoding keeps the panel readable for stray bytes.
        let lossy = preview_from_bytes("C:/bad.txt", &[0xff, b'a', b'\n'], None, None, false, limits);
        assert_eq!(lossy.error, None);
        assert!(lossy.lines[0].text.contains('a'));
        let long = preview_from_bytes(
            "C:/long.txt",
            "abcdefghijklmno".as_bytes(),
            None,
            None,
            false,
            limits,
        );
        assert_eq!(long.lines[0].text.chars().count(), 10);
        assert!(long.lines[0].text.ends_with('…'));
    }

    #[test]
    fn io_permission_error_maps_to_unreadable() {
        let denied = std::io::Error::new(ErrorKind::PermissionDenied, "denied");
        assert_eq!(
            io_error_to_preview_error(&denied),
            PreviewError::Unreadable("permission denied".to_owned())
        );
        let missing = std::io::Error::new(ErrorKind::NotFound, "gone");
        assert_eq!(io_error_to_preview_error(&missing), PreviewError::Missing);
    }

    #[test]
    fn hover_is_deduplicated_and_dismissal_guard_needs_pointer_movement() {
        let target = LinkTarget::Url {
            url: "https://example.com/a".into(),
        };
        let r = range((1, 1), (5, 1));
        let mut state = LinkPanelState::new();
        let p = PanelPoint { x: 10.0, y: 20.0 };
        let deadline = state.hover(target.clone(), r, p, 500).unwrap();
        assert_eq!(state.hover(target.clone(), r, p, 501), None);
        state.tick(deadline);
        assert!(state.is_visible());
        // Hovering the same link follows the pointer without restarting.
        assert_eq!(
            state.hover(target.clone(), r, PanelPoint { x: 30.0, y: 40.0 }, 700),
            None
        );
        assert_eq!(state.pointer().unwrap().x, 30.0);

        state.dismiss_at(p);
        assert!(!state.is_visible());
        assert_eq!(state.hover(target.clone(), r, p, 900), None);
        assert!(state.hover(target, r, PanelPoint { x: 11.0, y: 20.0 }, 901).is_some());
    }

    #[test]
    fn leave_starts_grace_and_panel_enter_cancels_it() {
        let target = LinkTarget::Url {
            url: "https://example.com/a".into(),
        };
        let (mut state, deadline) = pointer_on_file(target, 0);
        state.tick(deadline);
        assert!(state.is_visible());
        let grace = state.leave(1000).unwrap();
        assert_eq!(grace, 1000 + LINK_PANEL_GRACE_MS);
        assert!(state.is_visible(), "still visible during grace");
        state.panel_enter();
        let grace2 = state.panel_leave(1100).unwrap();
        assert_eq!(grace2, 1100 + LINK_PANEL_GRACE_MS);
        assert!(!state.should_hide(grace2 - 1));
        state.tick(grace2);
        assert!(!state.is_visible());
    }

    #[test]
    fn leave_while_waiting_cancels_and_scroll_or_escape_dismisses() {
        let target = LinkTarget::Url {
            url: "https://example.com/a".into(),
        };
        let (mut state, _) = pointer_on_file(target.clone(), 0);
        assert_eq!(state.leave(10), None);
        assert!(!state.is_waiting());

        let (mut state, deadline) = pointer_on_file(target, 0);
        state.tick(deadline);
        state.dismiss();
        assert!(state.content().is_none());
        assert!(!state.is_visible());
    }

    #[test]
    fn url_preview_extracts_host_and_path() {
        let preview = preview_url("https://example.com:8080/docs/page?q=1");
        assert_eq!(preview.scheme, "https");
        assert_eq!(preview.host, "example.com:8080");
        assert_eq!(preview.path, "/docs/page?q=1");
        let mail = preview_url("mailto:dev@example.com?subject=hi");
        assert_eq!(mail.host, "dev@example.com");
        assert!(mail.path.is_empty());
    }

    #[test]
    fn panel_placement_flips_and_clamps_inside_host() {
        // Fits down-right.
        let r = place_panel(10.0, 10.0, 200.0, 100.0, 800.0, 600.0);
        assert_eq!((r.x, r.y), (22.0, 22.0));
        // Near right edge flips left.
        let r = place_panel(700.0, 10.0, 200.0, 100.0, 800.0, 600.0);
        assert!(r.x <= 700.0 - 200.0, "flipped left: {}", r.x);
        assert!(r.x + r.width <= 800.0 - PANEL_EDGE + 0.001);
        // Near bottom flips up.
        let r = place_panel(10.0, 550.0, 200.0, 100.0, 800.0, 600.0);
        assert!(r.y <= 550.0 - 100.0);
        // Tiny host clamps to the edge instead of going negative.
        let r = place_panel(0.0, 0.0, 400.0, 300.0, 200.0, 150.0);
        assert_eq!((r.x, r.y), (PANEL_EDGE, PANEL_EDGE));
    }

    #[test]
    fn rows_match_platform_actions_and_row_hit_test() {
        let files = file_link_rows(false);
        let ids: Vec<&str> = files.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["link:default", "link:reveal", "link:copy"]);
        let dirs = file_link_rows(true);
        assert_eq!(dirs[0].label, "Open folder");
        assert_eq!(dirs.len(), 3, "folder: open + reveal + copy only");
        assert!(!dirs.iter().any(|r| r.id == "link:default"));
        assert!(!dirs.iter().any(|r| r.id == "link:editor"));
        let urls = url_link_rows();
        assert_eq!(urls.len(), 2);
        assert!(urls[0].hint.is_some());

        let target = LinkTarget::Url {
            url: "https://example.com".into(),
        };
        let (mut state, deadline) = pointer_on_file(target, 0);
        state.tick(deadline);
        let rect = Rect {
            x: 22.0,
            y: 22.0,
            width: 220.0,
            height: 160.0,
        };
        let row = state.row_at(PanelPoint { x: 40.0, y: 80.0 }, rect, 40.0, 24.0);
        assert_eq!(row, Some(0));
        let second = state.row_at(PanelPoint { x: 40.0, y: 100.0 }, rect, 40.0, 24.0);
        assert_eq!(second, Some(1));
        assert_eq!(
            state.row_at(PanelPoint { x: 40.0, y: 40.0 }, rect, 40.0, 24.0),
            None
        );
        assert_eq!(state.row_at(PanelPoint { x: 500.0, y: 80.0 }, rect, 40.0, 24.0), None);
    }

    #[test]
    fn pointer_on_range_uses_absolute_buffer_coordinates() {
        let range = range((5, 5023), (9, 5023));
        let screen = mt_workspace_model::file_links::ScreenBox {
            left: 0.0,
            top: 0.0,
            width: 1000.0,
            height: 460.0,
        };
        let grid = mt_workspace_model::file_links::Grid {
            cols: 100.0,
            rows: 46.0,
            viewport_y: 4977.0,
        };
        assert!(pointer_on_range(
            &range,
            PanelPoint { x: 45.0, y: 455.0 },
            screen,
            grid
        ));
        assert!(!pointer_on_range(
            &range,
            PanelPoint { x: 35.0, y: 455.0 },
            screen,
            grid
        ));
        assert!(!pointer_on_range(
            &range,
            PanelPoint { x: 45.0, y: 435.0 },
            screen,
            grid
        ));
    }

    #[test]
    fn file_link_label_formats_position_suffix() {
        assert_eq!(file_link_label("C:/a/b.ts", None, None, true), "C:\\a\\b.ts");
        assert_eq!(
            file_link_label("C:/a/b.ts", Some(12), None, true),
            "C:\\a\\b.ts:12"
        );
        assert_eq!(
            file_link_label("C:/a/b.ts", Some(12), Some(5), true),
            "C:\\a\\b.ts:12:5"
        );
    }

    #[test]
    fn missing_and_directory_rows_match_old_contract() {
        let missing = missing_file_link_rows();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].id, "link:copy");
        assert_eq!(missing[0].label, "Copy path");
        assert_eq!(missing[0].hint.as_deref(), Some("not on this machine"));
        assert_eq!(missing[0].action, LinkPanelAction::CopyPath);
        assert!(!missing.iter().any(|r| matches!(
            r.action,
            LinkPanelAction::Open
                | LinkPanelAction::OpenWithDefault
                | LinkPanelAction::Reveal
                | LinkPanelAction::OpenInEditor { .. }
        )));

        let editors = vec![LinkOpenEditor {
            id: "code".into(),
            label: "VS Code".into(),
        }];
        // Missing wins over directory and editors.
        let rows = file_link_rows_for(true, true, &editors, None, None, false);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].hint.as_deref(), Some("not on this machine"));

        let dir = file_link_rows_for(true, false, &editors, None, None, false);
        let ids: Vec<&str> = dir.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["link:folder", "link:reveal", "link:copy"]);
        assert_eq!(dir[0].label, "Open folder");
        assert!(dir[0].hint.is_some());
        assert!(dir.iter().all(|r| r.submenu.is_empty()));
    }

    #[test]
    fn existing_file_rows_have_editor_submenu_default_reveal_copy() {
        let editors = vec![
            LinkOpenEditor {
                id: "code".into(),
                label: "VS Code".into(),
            },
            LinkOpenEditor {
                id: "idea".into(),
                label: "IntelliJ".into(),
            },
        ];
        let rows = file_link_rows_for(false, false, &editors, Some(12), Some(4), false);
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["link:editor", "link:default", "link:reveal", "link:copy"]
        );
        let editor_row = &rows[0];
        assert_eq!(editor_row.label, "Open in…");
        assert!(editor_row.hint.is_none());
        assert_eq!(editor_row.action, LinkPanelAction::Submenu);
        assert_eq!(editor_row.submenu.len(), 2);
        assert_eq!(editor_row.submenu[0].id, "link:editor:code");
        assert_eq!(editor_row.submenu[0].label, "Open in VS Code");
        assert!(editor_row.submenu[0].hint.is_some());
        assert!(editor_row.submenu[1].hint.is_none());
        assert_eq!(
            editor_row.submenu[0].action,
            LinkPanelAction::OpenInEditor {
                opener_id: "code".into(),
                line: Some(12),
                column: Some(4),
            }
        );
        assert_eq!(
            editor_row.submenu[1].action,
            LinkPanelAction::OpenInEditor {
                opener_id: "idea".into(),
                line: Some(12),
                column: Some(4),
            }
        );
        assert_eq!(rows[1].label, "Open with default app");
        assert!(rows[1].hint.is_some());
        assert!(rows[2].label.starts_with("Reveal in "));
        assert!(rows[2].hint.is_none());
        assert_eq!(rows[3].label, "Copy path");
        assert!(rows[3].hint.is_none());

        // No installed editors: no submenu row, no bare "Open" row.
        let plain = file_link_rows_for(false, false, &[], Some(1), None, false);
        let ids: Vec<&str> = plain.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["link:default", "link:reveal", "link:copy"]);
    }

    #[test]
    fn presentation_reviewer_row_only_for_supported_existing_files() {
        let rows = file_link_rows_for(false, false, &[], None, None, true);
        assert_eq!(rows[0].id, "link:reviewer");
        assert_eq!(rows[0].label, "Open in Presentation Reviewer");
        assert_eq!(rows[0].action, LinkPanelAction::OpenInReviewer);
        assert!(rows[0].hint.is_some());
        assert_eq!(rows[1].id, "link:default");

        let dir = file_link_rows_for(true, false, &[], None, None, true);
        assert!(!dir.iter().any(|r| r.id == "link:reviewer"));
        let missing = file_link_rows_for(false, true, &[], None, None, true);
        assert!(!missing.iter().any(|r| r.id == "link:reviewer"));

        let menu = ReviewerMenu { enabled: true, extensions: &["pptx", "ppsx"] };
        assert!(menu.allows("C:/decks/Q4.PPTX"));
        assert!(!menu.allows("C:/decks/legacy.ppt"));
        assert!(!ReviewerMenu { enabled: false, extensions: &["pptx"] }.allows("C:/decks/Q4.pptx"));

        let plain = file_link_rows_for(false, false, &[], None, None, false);
        assert!(!plain.iter().any(|r| r.id == "link:reviewer"));
    }

    #[test]
    fn content_for_missing_directory_and_editors() {
        let limits = PreviewLimits::default();
        let editors = vec![LinkOpenEditor {
            id: "code".into(),
            label: "VS Code".into(),
        }];

        let missing = content_for_target_with(
            &LinkTarget::File {
                path: "Z:/definitely/not/here.rs".into(),
                line: Some(3),
                column: Some(2),
            },
            limits,
            &editors,
            ReviewerMenu::default(),
        );
        assert!(missing.header.contains(":3:2"));
        assert!(missing.preview.is_none(), "missing shows no error preview");
        assert_eq!(missing.rows.len(), 1);
        assert_eq!(missing.rows[0].id, "link:copy");
        assert_eq!(
            missing.rows[0].hint.as_deref(),
            Some("not on this machine")
        );

        let dir = temp_dir("rows-dir");
        let dir_path = dir.to_string_lossy().replace('\\', "/");
        let dir_content = content_for_target_with(
            &LinkTarget::File {
                path: dir_path,
                line: None,
                column: None,
            },
            limits,
            &editors,
            ReviewerMenu::default(),
        );
        let ids: Vec<&str> = dir_content.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["link:folder", "link:reveal", "link:copy"]);
        assert!(dir_content.preview.is_some());
        fs::remove_dir_all(&dir).ok();

        let file_dir = temp_dir("rows-file");
        let file = file_dir.join("demo.rs");
        fs::write(&file, "fn main() {}\n").unwrap();
        let file_path = file.to_string_lossy().replace('\\', "/");
        let file_content = content_for_target_with(
            &LinkTarget::File {
                path: file_path,
                line: Some(1),
                column: Some(1),
            },
            limits,
            &editors,
            ReviewerMenu::default(),
        );
        let ids: Vec<&str> = file_content.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["link:editor", "link:default", "link:reveal", "link:copy"]
        );
        assert!(file_content.preview.is_some());
        fs::remove_dir_all(&file_dir).ok();
    }

    #[test]
    fn state_openers_reach_panel_content() {
        let dir = temp_dir("state-openers");
        let file = dir.join("demo.rs");
        fs::write(&file, "fn main() {}\n").unwrap();
        let path = file.to_string_lossy().replace('\\', "/");
        let mut state = LinkPanelState::new();
        state.set_openers(vec![LinkOpenEditor {
            id: "code".into(),
            label: "VS Code".into(),
        }]);
        let deadline = state
            .hover(
                LinkTarget::File {
                    path,
                    line: None,
                    column: None,
                },
                range((1, 1), (1, 1)),
                PanelPoint { x: 10.0, y: 10.0 },
                0,
            )
            .unwrap();
        assert_eq!(deadline, LINK_PANEL_DWELL_MS);
        state.tick(deadline);
        let content = state.content().unwrap();
        let editor_row = content
            .rows
            .iter()
            .find(|r| r.id == "link:editor")
            .expect("editor submenu row");
        assert_eq!(editor_row.submenu.len(), 1);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn submenu_size_placement_and_hit_testing() {
        let editors = vec![
            LinkOpenEditor {
                id: "code".into(),
                label: "VS Code".into(),
            },
            LinkOpenEditor {
                id: "idea".into(),
                label: "IntelliJ IDEA".into(),
            },
        ];
        let rows = file_link_rows_for(false, false, &editors, None, None, false);
        let submenu = &rows[0].submenu;
        let (sw, sh) = submenu_size(submenu);
        assert!((190.0..=320.0).contains(&sw));
        assert_eq!(sh, SUBMENU_PAD * 2.0 + 2.0 * PANEL_ROW_H);

        let panel = Rect {
            x: 100.0,
            y: 100.0,
            width: 220.0,
            height: 180.0,
        };
        // Fits right of the panel, aligned with the row top.
        let right = place_submenu(panel, 40.0, sw, sh, 1000.0, 800.0);
        assert_eq!(right.x, 100.0 + 220.0 - SUBMENU_OVERLAP);
        assert_eq!(right.y, 140.0);
        // Near the right edge flips left.
        let left = place_submenu(panel, 40.0, sw, sh, 400.0, 800.0);
        assert!(left.x < panel.x, "flipped left: {}", left.x);
        // Near the bottom clamps inside the host.
        let low = place_submenu(panel, 150.0, sw, sh, 1000.0, 200.0);
        assert!(low.y + low.height <= 200.0 - PANEL_EDGE + 0.001);

        // Hit testing: second level rows and overlap priority.
        let p = PanelPoint {
            x: right.x + 20.0,
            y: right.y + SUBMENU_PAD + PANEL_ROW_H + 4.0,
        };
        assert_eq!(
            panel_row_index(p, right, SUBMENU_PAD, PANEL_ROW_H, submenu.len()),
            Some(1)
        );
        assert_eq!(
            panel_row_index(
                PanelPoint {
                    x: right.x + 20.0,
                    y: right.y + 2.0
                },
                right,
                SUBMENU_PAD,
                PANEL_ROW_H,
                submenu.len()
            ),
            None
        );
        let overlap_point = PanelPoint {
            x: panel.x + panel.width - 2.0,
            y: right.y + SUBMENU_PAD + 4.0,
        };
        assert!(right.contains(overlap_point.x, overlap_point.y));
        assert!(panel.contains(overlap_point.x, overlap_point.y));
    }

    #[test]
    fn panel_size_reflects_missing_compact_content() {
        let limits = PreviewLimits::default();
        let missing = content_for_target_with(
            &LinkTarget::File {
                path: "Z:/not/here.rs".into(),
                line: None,
                column: None,
            },
            limits,
            &[],
            ReviewerMenu::default(),
        );
        let (_, h) = panel_size(&missing);
        // 12 top + 18 header + 6 gap + 1 row * 24 + 8 bottom.
        assert_eq!(h, 12.0 + 18.0 + 6.0 + 24.0 + 8.0);
        assert_eq!(panel_rows_top(&missing), 36.0);
    }
}
