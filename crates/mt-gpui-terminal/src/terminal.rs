//! Terminal core: wraps `alacritty_terminal::term::Term` + `vte::ansi::Processor`.
//!
//! `Term` is the VT state machine (grid, scrollback, alternate screen, selection,
//! cursor, SGR attributes); `Processor` is the real VTE parser that turns bytes
//! into handler calls and owns partial UTF-8 / escape-sequence state between
//! `feed()` calls. Nothing here writes to stdout — terminal events (title, OSC 7
//! cwd, bell, PTY replies) are collected into [`TerminalEvent`]s.

use std::cell::RefCell;
use std::rc::Rc;

use alacritty_terminal::event::{Event as AlacEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{viewport_to_point, Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{CursorShape as VteCursorShape, CursorStyle, Processor};

use crate::colors::TermColors;

/// Default scrollback history (matches alacritty's default and `term.ts` settings).
pub const DEFAULT_SCROLLBACK: usize = 10_000;
/// Hard cap so a misconfigured settings value cannot allocate unbounded history.
pub const MAX_SCROLLBACK: usize = 100_000;

/// Dimensions passed to `Term::new` / `Term::resize`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalSize {
    pub cols: usize,
    pub rows: usize,
}

impl TerminalSize {
    pub fn new(cols: usize, rows: usize) -> Self {
        Self {
            cols: cols.max(1),
            rows: rows.max(1),
        }
    }
}

impl Dimensions for TerminalSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// Events produced while parsing PTY output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalEvent {
    /// OSC 0 / OSC 2 window title.
    Title(String),
    /// OSC 0/2 with no title (reset).
    ResetTitle,
    /// OSC 7 current working directory (decoded path).
    Cwd(String),
    /// BEL (0x07).
    Bell,
    /// Bytes the terminal wants written back to the PTY (DSR/DA/colour replies).
    PtyWrite(Vec<u8>),
    /// OSC 52 clipboard store.
    ClipboardStore(String),
    /// OSC 7501 program-status record (`state=…:app=…:kind=…`).
    ProgramStatus(crate::agent_state::ProgramStatus),
    /// DEC mode 2031 set (`true`) or reset (`false`): color-scheme reporting.
    ColorSchemeToggle(bool),
}

#[derive(Default)]
#[derive(Clone)]
struct EventProxy {
    sink: EventSink,
    colors: SharedColors,
}

impl EventProxy {
    fn new(sink: EventSink, colors: SharedColors) -> Self {
        Self { sink, colors }
    }
}

type EventSink = Rc<RefCell<Vec<TerminalEvent>>>;
type SharedColors = Rc<RefCell<Option<TermColors>>>;

impl EventListener for EventProxy {
    fn send_event(&self, event: AlacEvent) {
        let mapped = match event {
            AlacEvent::Title(title) => Some(TerminalEvent::Title(title)),
            AlacEvent::ResetTitle => Some(TerminalEvent::ResetTitle),
            AlacEvent::Bell => Some(TerminalEvent::Bell),
            AlacEvent::PtyWrite(text) => Some(TerminalEvent::PtyWrite(text.into_bytes())),
            AlacEvent::ClipboardStore(_, text) => Some(TerminalEvent::ClipboardStore(text)),
            // OSC 4 / 10 / 11 / 12 colour queries: alacritty hands us the index
            // and the reply formatter; we supply the colour from the current
            // theme palette (or a program-set override from `term.colors()`).
            AlacEvent::ColorRequest(index, format) => {
                let colors = *self.colors.borrow();
                let reply = colors
                    .as_ref()
                    .and_then(|colors| colors.rgb_for_index(index))
                    .map(|rgb| format(rgb));
                reply.map(|text| TerminalEvent::PtyWrite(text.into_bytes()))
            }
            _ => None,
        };
        if let Some(event) = mapped {
            self.sink.borrow_mut().push(event);
        }
    }
}

/// Cursor shape exposed to the renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Beam,
    HollowBlock,
    Hidden,
}

impl From<VteCursorShape> for CursorShape {
    fn from(shape: VteCursorShape) -> Self {
        match shape {
            VteCursorShape::Block => Self::Block,
            VteCursorShape::Underline => Self::Underline,
            VteCursorShape::Beam => Self::Beam,
            VteCursorShape::HollowBlock => Self::HollowBlock,
            VteCursorShape::Hidden => Self::Hidden,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CursorSnapshot {
    pub row: usize,
    pub col: usize,
    pub shape: CursorShape,
    /// DECSCUSR / `\e[?12h` blinking cursor state.
    pub blinking: bool,
}

impl CursorSnapshot {
    pub fn is_visible(&self) -> bool {
        self.shape != CursorShape::Hidden
    }
}

/// One rendered cell, with colours already resolved against the theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellSnapshot {
    pub ch: char,
    pub fg: mt_gpui_theme::Color,
    pub bg: mt_gpui_theme::Color,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub reverse: bool,
    pub dim: bool,
    pub strikethrough: bool,
    pub wide: bool,
    pub spacer: bool,
    pub selected: bool,
    /// SGR 8 (conceal): the glyph is not painted.
    pub hidden: bool,
    /// Zero-width combining characters attached to the base cell (up to four).
    pub combining: [char; 4],
    pub combining_len: u8,
}

/// Visible viewport snapshot (display offset applied).
#[derive(Clone, Debug, PartialEq)]
pub struct GridSnapshot {
    pub cols: usize,
    pub rows: usize,
    /// Row-major, `cols * rows`.
    pub cells: Vec<CellSnapshot>,
    pub cursor: Option<CursorSnapshot>,
    pub display_offset: usize,
    pub history_size: usize,
    pub alt_screen: bool,
    /// `row_wrapped[row]` is true when that row soft-wraps into the next row
    /// (alacritty's `WRAPLINE` flag lives on the wrapped row's last cell).
    /// Used by the link adapter to rebuild logical lines across soft wraps.
    pub row_wrapped: Vec<bool>,
}

impl GridSnapshot {
    pub fn cell(&self, row: usize, col: usize) -> Option<&CellSnapshot> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        self.cells.get(row * self.cols + col)
    }
}

/// OSC 7 scanner state, kept across `feed()` chunks so an OSC split over two
/// reads is still decoded. (alacritty_terminal's vte handler ignores OSC 7, so
/// this is the one OSC we observe alongside the parser.)
#[derive(Default)]
struct SequenceScanner {
    state: OscState,
    buf: Vec<u8>,
    overflow: bool,
}

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum OscState {
    #[default]
    Ground,
    Esc,
    Osc,
    OscEsc,
    Csi,
}

/// Events our own scanner observes alongside the VTE parser (which ignores
/// OSC 7/7501 and DEC mode 2031).
#[derive(Debug)]
enum ScanEvent {
    Cwd(String),
    ProgramStatus(crate::agent_state::ProgramStatus),
    ColorSchemeToggle(bool),
}

const MAX_OSC_LEN: usize = 8192;

impl SequenceScanner {
    fn reset(&mut self) {
        self.state = OscState::Ground;
        self.buf.clear();
        self.overflow = false;
    }

    fn clear_buf(&mut self) {
        self.buf.clear();
        self.overflow = false;
    }

    fn push_byte(&mut self, byte: u8) {
        if self.overflow {
            return;
        }
        if self.buf.len() >= MAX_OSC_LEN {
            self.overflow = true;
            return;
        }
        self.buf.push(byte);
    }

    fn finish_osc(&mut self, out: &mut Vec<ScanEvent>) {
        if !self.overflow {
            if let Some(cwd) = parse_osc7(&self.buf, self.overflow) {
                out.push(ScanEvent::Cwd(cwd));
            }
            if let Some(payload) = self.buf.strip_prefix(b"7501;") {
                let payload = String::from_utf8_lossy(payload);
                if let Some(status) = crate::agent_state::parse_program_status(&payload) {
                    out.push(ScanEvent::ProgramStatus(status));
                }
            }
        }
        self.clear_buf();
        self.state = OscState::Ground;
    }

    fn finish_csi(&mut self, out: &mut Vec<ScanEvent>) {
        if !self.overflow {
            if let Some(&final_byte) = self.buf.last() {
                if final_byte == b'h' || final_byte == b'l' {
                    let body = &self.buf[..self.buf.len() - 1];
                    if let Some(rest) = body.strip_prefix(b"?") {
                        for param in rest.split(|&b| b == b';') {
                            if param == b"2031" {
                                out.push(ScanEvent::ColorSchemeToggle(final_byte == b'h'));
                                break;
                            }
                        }
                    }
                }
            }
        }
        self.clear_buf();
        self.state = OscState::Ground;
    }

    fn feed(&mut self, bytes: &[u8]) -> Vec<ScanEvent> {
        let mut out = Vec::new();
        for &byte in bytes {
            match self.state {
                OscState::Ground => {
                    if byte == 0x1b {
                        self.state = OscState::Esc;
                    } else if byte == 0x9d {
                        self.clear_buf();
                        self.state = OscState::Osc;
                    } else if byte == 0x9b {
                        self.clear_buf();
                        self.state = OscState::Csi;
                    }
                }
                OscState::Esc => match byte {
                    b']' => {
                        self.clear_buf();
                        self.state = OscState::Osc;
                    }
                    b'[' => {
                        self.clear_buf();
                        self.state = OscState::Csi;
                    }
                    0x1b => self.state = OscState::Esc,
                    _ => self.state = OscState::Ground,
                },
                OscState::Osc => match byte {
                    0x07 => self.finish_osc(&mut out),
                    0x1b => self.state = OscState::OscEsc,
                    0x9c => self.finish_osc(&mut out),
                    _ => self.push_byte(byte),
                },
                OscState::OscEsc => match byte {
                    b'\\' | 0x07 => self.finish_osc(&mut out),
                    0x1b => self.state = OscState::OscEsc,
                    _ => {
                        self.push_byte(0x1b);
                        self.push_byte(byte);
                        self.state = OscState::Osc;
                    }
                },
                OscState::Csi => match byte {
                    0x1b => {
                        self.clear_buf();
                        self.state = OscState::Esc;
                    }
                    0x18 | 0x1a => {
                        self.clear_buf();
                        self.state = OscState::Ground;
                    }
                    0x40..=0x7e => {
                        self.push_byte(byte);
                        self.finish_csi(&mut out);
                    }
                    b if b < 0x20 => {}
                    _ => self.push_byte(byte),
                },
            }
        }
        out
    }
}

fn parse_osc7(buf: &[u8], overflow: bool) -> Option<String> {
    if overflow || !buf.starts_with(b"7;") {
        return None;
    }
    let payload = percent_decode(&buf[2..]);
    let path = if let Some(rest) = payload.strip_prefix("file://") {
        match rest.find('/') {
            Some(idx) => rest[idx..].to_owned(),
            None => rest.to_owned(),
        }
    } else {
        payload
    };
    // Windows OSC 7 URLs are usually `file://host/C:/Users/...`; strip the slash
    // before a drive letter so `PathBuf::from` sees `C:/Users/...`.
    let bytes = path.as_bytes();
    let path = if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        path[1..].to_owned()
    } else {
        path
    };
    if path.is_empty() {
        None
    } else {
        Some(path)
    }
}

fn percent_decode(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// One cell of a viewport row for word selection.
struct RowCell {
    ch: char,
    spacer: bool,
}

/// xterm.js default `wordSeparator` plus all whitespace: double-click stops at
/// these characters.
fn is_word_separator(ch: char) -> bool {
    ch.is_whitespace() || "()[]{}, \"'`─“”…".contains(ch)
}

/// Wrapper around the VT parser and grid.
pub struct Terminal {
    term: Term<EventProxy>,
    processor: Processor,
    events: EventSink,
    scanner: SequenceScanner,
    colors_shared: SharedColors,
    cols: usize,
    rows: usize,
    /// Anchor of the current selection in absolute buffer coordinates, used by
    /// Shift+click to extend from where the selection began.
    selection_anchor: Option<Point>,
}

impl Terminal {
    pub fn new(cols: usize, rows: usize) -> Self {
        Self::with_scrollback(cols, rows, DEFAULT_SCROLLBACK)
    }

    pub fn with_scrollback(cols: usize, rows: usize, scrollback: usize) -> Self {
        let size = TerminalSize::new(cols, rows);
        let events: EventSink = Rc::new(RefCell::new(Vec::new()));
        let colors_shared: SharedColors = Rc::new(RefCell::new(None));
        let config = Config {
            scrolling_history: scrollback.min(MAX_SCROLLBACK),
            // 0.9.9 term.ts configured xterm with `cursorStyle: 'bar'` and
            // `cursorBlink: true`; DECSCUSR still overrides this per program.
            default_cursor_style: CursorStyle {
                shape: VteCursorShape::Beam,
                blinking: true,
            },
            ..Config::default()
        };
        let term = Term::new(
            config,
            &size,
            EventProxy::new(events.clone(), colors_shared.clone()),
        );
        Self {
            term,
            processor: Processor::new(),
            events,
            scanner: SequenceScanner::default(),
            colors_shared,
            cols: size.cols,
            rows: size.rows,
            selection_anchor: None,
        }
    }

    /// Change the live scrollback history limit (clamped to MAX_SCROLLBACK).
    pub fn set_scrollback(&mut self, lines: usize) {
        let lines = lines.min(MAX_SCROLLBACK);
        self.term.grid_mut().update_history(lines);
        
    }

    /// Supply the palette used to answer OSC 4 / 10 / 11 / 12 colour queries.
    /// Call this whenever the theme or a palette override changes.
    pub fn set_colors(&mut self, colors: TermColors) {
        *self.colors_shared.borrow_mut() = Some(colors);
    }

    fn push_scan_events(&mut self, events: Vec<ScanEvent>) {
        let sink = &self.events;
        for event in events {
            let mapped = match event {
                ScanEvent::Cwd(cwd) => TerminalEvent::Cwd(cwd),
                ScanEvent::ProgramStatus(status) => TerminalEvent::ProgramStatus(status),
                ScanEvent::ColorSchemeToggle(on) => TerminalEvent::ColorSchemeToggle(on),
            };
            sink.borrow_mut().push(mapped);
        }
    }

    /// Feed PTY bytes. UTF-8 and escape sequences split across calls are kept
    /// by the VTE processor; OSC 7 is tracked by our own scanner across chunks.
    pub fn feed(&mut self, bytes: &[u8]) {
        let scanned = self.scanner.feed(bytes);
        self.push_scan_events(scanned);
        self.processor.advance(&mut self.term, bytes);
    }

    /// Feed historical replay bytes: render them without answering device
    /// queries. A reply to a replayed `ESC[6n` / `ESC[c` would be sent back to
    /// the live PTY as user input and appear at the shell prompt (observed as
    /// a stray `[?6c` after reconnect).
    pub fn feed_replay(&mut self, bytes: &[u8]) {
        let scanned = self.scanner.feed(bytes);
        self.push_scan_events(scanned);
        let start = self.events.borrow().len();
        self.processor.advance(&mut self.term, bytes);
        let mut events = self.events.borrow_mut();
        let tail = events.split_off(start);
        events.extend(tail.into_iter().filter(|event| {
            !matches!(event, TerminalEvent::PtyWrite(_))
        }));
    }

    /// Synchronize the alternate-screen flag with what the daemon reported on
    /// attach (the replay suffix rarely still contains the original `CSI ? 1049 h`).
    pub fn set_alternate_screen(&mut self, alt_screen: bool) {
        if alt_screen && !self.is_alt_screen() {
            self.feed_replay(b"\x1b[?1049h");
        } else if !alt_screen && self.is_alt_screen() {
            self.feed_replay(b"\x1b[?1049l");
        }
    }

    /// Drain terminal-originated events collected since the last call.
    pub fn drain_events(&mut self) -> Vec<TerminalEvent> {
        std::mem::take(&mut *self.events.borrow_mut())
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if cols == self.term.columns() && rows == self.term.screen_lines() {
            self.cols = cols;
            self.rows = rows;
            return;
        }
        self.term.resize(TerminalSize::new(cols, rows));
        self.cols = self.term.columns();
        self.rows = self.term.screen_lines();
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Number of scrollback lines above the viewport.
    pub fn history_size(&self) -> usize {
        self.term.history_size()
    }

    pub fn total_lines(&self) -> usize {
        self.term.total_lines()
    }

    /// How many lines the viewport is scrolled up into history (0 = bottom).
    pub fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    pub fn scroll(&mut self, delta: i32) {
        self.term.scroll_display(Scroll::Delta(delta));
    }

    pub fn scroll_page_up(&mut self) {
        self.term.scroll_display(Scroll::PageUp);
    }

    pub fn scroll_page_down(&mut self) {
        self.term.scroll_display(Scroll::PageDown);
    }

    pub fn scroll_to_top(&mut self) {
        self.term.scroll_display(Scroll::Top);
    }

    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    pub fn is_alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    pub fn bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }

    pub fn application_cursor(&self) -> bool {
        self.term.mode().contains(TermMode::APP_CURSOR)
    }

    /// Clear the visible screen and move the cursor home (CSI 2 J + CSI H).
    pub fn clear_screen(&mut self) {
        self.feed(b"\x1b[2J\x1b[H");
    }

    /// Drop the scrollback history (CSI 3 J).
    pub fn clear_scrollback(&mut self) {
        self.feed(b"\x1b[3J");
    }

    /// Reset terminal state (RIS: ESC c).
    pub fn reset(&mut self) {
        self.feed(b"\x1bc");
        self.scanner.reset();
        self.selection_anchor = None;
    }

    /// Cursor position as a viewport (row, col), accounting for display offset.
    pub fn cursor_cell(&self) -> Option<(usize, usize)> {
        let content = self.term.renderable_content();
        let row = content.cursor.point.line.0 + content.display_offset as i32;
        let col = content.cursor.point.column.0;
        if row >= 0 && (row as usize) < self.rows && col < self.cols {
            Some((row as usize, col))
        } else {
            None
        }
    }

    /// Snapshot the visible viewport with colours resolved for `colors`.
    pub fn snapshot(&self, colors: &TermColors) -> GridSnapshot {
        let content = self.term.renderable_content();
        let cols = self.cols;
        let rows = self.rows;
        let default_fg = colors.foreground();
        let default_bg = colors.background();
        let mut cells = vec![
            CellSnapshot {
                ch: ' ',
                fg: default_fg,
                bg: default_bg,
                bold: false,
                italic: false,
                underline: false,
                reverse: false,
                dim: false,
                strikethrough: false,
                wide: false,
                spacer: false,
                selected: false,
                hidden: false,
                combining: ['\0'; 4],
                combining_len: 0,
            };
            cols * rows
        ];
        let mut row_wrapped = vec![false; rows];

        let selection = content.selection;
        for indexed in content.display_iter {
            let row = indexed.point.line.0 + content.display_offset as i32;
            let col = indexed.point.column.0;
            if row < 0 || row >= rows as i32 || col >= cols {
                continue;
            }
            let cell = indexed.cell;
            let flags = cell.flags;
            let resolved = colors.resolve_cell(cell.fg, cell.bg, flags);
            let selected = selection.is_some_and(|range| {
                range.contains(indexed.point)
                    || (flags.contains(Flags::WIDE_CHAR)
                        && range.contains(Point::new(
                            indexed.point.line,
                            indexed.point.column + 1,
                        )))
                    || (flags.contains(Flags::WIDE_CHAR_SPACER)
                        && col > 0
                        && range.contains(Point::new(
                            indexed.point.line,
                            Column(col - 1),
                        )))
            });
            let mut combining = ['\0'; 4];
            let mut combining_len = 0u8;
            if let Some(extra) = cell.zerowidth() {
                for &ch in extra {
                    if combining_len < 4 {
                        combining[combining_len as usize] = ch;
                        combining_len += 1;
                    }
                }
            }
            cells[row as usize * cols + col] = CellSnapshot {
                ch: if cell.c == '\0' { ' ' } else { cell.c },
                fg: resolved.fg,
                bg: resolved.bg,
                bold: flags.contains(Flags::BOLD),
                italic: flags.contains(Flags::ITALIC),
                underline: flags.intersects(Flags::ALL_UNDERLINES),
                reverse: flags.contains(Flags::INVERSE),
                dim: flags.contains(Flags::DIM),
                strikethrough: flags.contains(Flags::STRIKEOUT),
                wide: flags.contains(Flags::WIDE_CHAR),
                spacer: flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER),
                selected,
                hidden: flags.contains(Flags::HIDDEN),
                combining,
                combining_len,
            };
            if flags.contains(Flags::WRAPLINE) {
                row_wrapped[row as usize] = true;
            }
        }

        let cursor_row = content.cursor.point.line.0 + content.display_offset as i32;
        let cursor_col = content.cursor.point.column.0;
        let cursor = if cursor_row >= 0 && (cursor_row as usize) < rows && cursor_col < cols {
            Some(CursorSnapshot {
                row: cursor_row as usize,
                col: cursor_col,
                shape: CursorShape::from(content.cursor.shape),
                blinking: self.term.cursor_style().blinking,
            })
        } else {
            None
        };

        GridSnapshot {
            cols,
            rows,
            cells,
            cursor,
            display_offset: content.display_offset,
            history_size: self.term.history_size(),
            alt_screen: content.mode.contains(TermMode::ALT_SCREEN),
            row_wrapped,
        }
    }

    /// Text of one visible row (row 0 = top of viewport), trailing spaces trimmed.
    pub fn row_text(&self, row: usize) -> String {
        if row >= self.rows {
            return String::new();
        }
        let content = self.term.renderable_content();
        let display_offset = content.display_offset as i32;
        let mut text = String::new();
        for indexed in content.display_iter {
            let r = indexed.point.line.0 + display_offset;
            if r != row as i32 {
                continue;
            }
            let flags = indexed.cell.flags;
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let ch = indexed.cell.c;
            if ch != '\0' {
                text.push(ch);
            }
        }
        text.trim_end().to_owned()
    }

    /// Text of one cell (`None` when out of the viewport).
    pub fn cell_text(&self, row: usize, col: usize) -> Option<String> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        let point = viewport_to_point(self.display_offset(), Point::new(row, Column(col)));
        let cell = &self.term.grid()[point];
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            return Some(" ".to_owned());
        }
        if cell.flags.contains(Flags::HIDDEN) {
            return Some(" ".to_owned());
        }
        Some(cell.c.to_string())
    }

    /// All visible rows joined with `\n` (trailing spaces per row trimmed).
    pub fn screen_text(&self) -> String {
        (0..self.rows)
            .map(|row| self.row_text(row))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Full buffer text in reading order: scrollback lines first, then the screen.
    ///
    /// Matches the old renderer's `bufferText()`: the active screen is used while
    /// the alternate screen is up (no scrollback there), otherwise every history
    /// line plus the visible grid, trailing spaces trimmed per line.
    pub fn buffer_text(&self) -> String {
        let alt = self.term.mode().contains(TermMode::ALT_SCREEN);
        let first_line = if alt { 0 } else { -(self.term.history_size() as i32) };
        let last_line = self.rows as i32;
        let mut lines = Vec::with_capacity((last_line - first_line) as usize);
        for raw_line in first_line..last_line {
            let line = Line(raw_line);
            let mut text = String::new();
            for col in 0..self.cols {
                let cell = &self.term.grid()[Point::new(line, Column(col))];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                if cell.c != '\0' {
                    text.push(cell.c);
                }
            }
            lines.push(text.trim_end().to_owned());
        }
        lines.join("\n")
    }


    /// Whether the terminal's cursor style is blinking (DECSCUSR / mode 12).
    pub fn cursor_blinking(&self) -> bool {
        self.term.cursor_style().blinking
    }

    /// Mouse / focus / alternate-scroll reporting modes.
    pub fn mouse_mode(&self) -> crate::input::MouseMode {
        crate::input::MouseMode::from_term_mode(self.mode())
    }

    pub fn reports_mouse(&self) -> bool {
        self.mouse_mode().reports_mouse()
    }

    pub fn focus_reporting(&self) -> bool {
        self.mode().contains(TermMode::FOCUS_IN_OUT)
    }

    /// Scroll the viewport to an absolute `display_offset` (0 = bottom). Used by
    /// scrollbar clicks/drags.
    pub fn scroll_to_offset(&mut self, offset: usize) {
        let current = self.display_offset() as i32;
        let target = offset.min(self.history_size()) as i32;
        let delta = target - current;
        if delta != 0 {
            self.term.scroll_display(Scroll::Delta(delta));
        }
    }
    /// Start a simple character selection at a viewport cell.
    pub fn start_selection(&mut self, row: usize, col: usize) {
        let (row, col) = self.clamp_viewport(row, col);
        let point = viewport_to_point(self.display_offset(), Point::new(row, Column(col)));
        self.term.selection = Some(Selection::new(SelectionType::Simple, point, Side::Left));
        self.selection_anchor = Some(point);
    }

    /// Extend the active selection to a viewport cell (drag).
    pub fn update_selection(&mut self, row: usize, col: usize) {
        let (row, col) = self.clamp_viewport(row, col);
        let point = viewport_to_point(self.display_offset(), Point::new(row, Column(col)));
        match self.term.selection.as_mut() {
            Some(selection) => selection.update(point, Side::Right),
            None => {
                self.term.selection =
                    Some(Selection::new(SelectionType::Simple, point, Side::Left));
                self.selection_anchor = Some(point);
            }
        }
    }

    /// Shift+click: replace the selection from the original anchor to the
    /// clicked cell (keeping the anchor for further shift-clicks).
    pub fn extend_selection(&mut self, row: usize, col: usize) {
        let (row, col) = self.clamp_viewport(row, col);
        let point = viewport_to_point(self.display_offset(), Point::new(row, Column(col)));
        match self.selection_anchor {
            Some(anchor) => {
                let mut selection = Selection::new(SelectionType::Simple, anchor, Side::Left);
                selection.update(point, Side::Right);
                self.term.selection = Some(selection);
            }
            None => self.start_selection(row, col),
        }
    }

    /// Double-click word selection, respecting xterm's word punctuation rules.
    pub fn select_word(&mut self, row: usize, col: usize) {
        let (row, col) = self.clamp_viewport(row, col);
        let cells = self.viewport_row_cells(row);
        let mut col = col;
        if cells.get(col).is_some_and(|c| c.spacer) && col > 0 {
            col -= 1;
        }
        let ch = cells.get(col).map(|c| c.ch).unwrap_or(' ');
        let (start, end) = if is_word_separator(ch) {
            (col, col)
        } else {
            let mut start = col;
            while start > 0 {
                let mut prev = start - 1;
                if cells.get(prev).is_some_and(|c| c.spacer) && prev > 0 {
                    prev -= 1;
                }
                let previous = cells.get(prev).map(|c| c.ch).unwrap_or(' ');
                if is_word_separator(previous) {
                    break;
                }
                start = prev;
            }
            let mut end = col;
            if cells.get(col + 1).is_some_and(|c| c.spacer) {
                end = col + 1;
            }
            loop {
                let next = end + 1;
                let Some(cell) = cells.get(next) else {
                    break;
                };
                if cell.spacer {
                    end = next;
                    continue;
                }
                if is_word_separator(cell.ch) {
                    break;
                }
                end = next;
                if cells.get(next + 1).is_some_and(|c| c.spacer) {
                    end = next + 1;
                }
            }
            (start, end)
        };
        let start_point = viewport_to_point(self.display_offset(), Point::new(row, Column(start)));
        let end_point = viewport_to_point(self.display_offset(), Point::new(row, Column(end)));
        let mut selection = Selection::new(SelectionType::Simple, start_point, Side::Left);
        selection.update(end_point, Side::Right);
        self.term.selection = Some(selection);
        self.selection_anchor = Some(start_point);
    }

    /// Triple-click: select the whole viewport row (wrapped continuation lines
    /// are included by alacritty's `Lines` selection).
    pub fn select_line(&mut self, row: usize) {
        let (row, _) = self.clamp_viewport(row, 0);
        let point = viewport_to_point(self.display_offset(), Point::new(row, Column(0)));
        self.term.selection = Some(Selection::new(SelectionType::Lines, point, Side::Left));
        self.selection_anchor = Some(point);
    }

    pub fn clear_selection(&mut self) {
        self.term.selection = None;
        self.selection_anchor = None;
    }

    pub fn has_selection(&self) -> bool {
        self.term.selection.is_some()
    }

    /// Currently selected text, if any.
    pub fn selection_text(&self) -> Option<String> {
        self.term.selection_to_string()
    }

    /// Copy-on-select helpers: select every visible buffer line.
    pub fn select_all(&mut self) {
        let point = viewport_to_point(self.display_offset(), Point::new(0, Column(0)));
        self.term.selection = Some(Selection::new(SelectionType::Lines, point, Side::Left));
        self.selection_anchor = Some(point);
        self.update_selection(self.rows.saturating_sub(1), self.cols.saturating_sub(1));
    }

    fn viewport_row_cells(&self, row: usize) -> Vec<RowCell> {
        let base = viewport_to_point(self.display_offset(), Point::new(row, Column(0)));
        let mut cells = Vec::with_capacity(self.cols);
        for col in 0..self.cols {
            let point = Point::new(
                base.line,
                Column(base.column.0.saturating_add(col)),
            );
            let cell = &self.term.grid()[point];
            cells.push(RowCell {
                ch: if cell.c == '\0' { ' ' } else { cell.c },
                spacer: cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER),
            });
        }
        cells
    }
    fn clamp_viewport(&self, row: usize, col: usize) -> (usize, usize) {
        (row.min(self.rows.saturating_sub(1)), col.min(self.cols.saturating_sub(1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::colors::TermColors;
    use crate::agent_state::ProgramStatus;
    use alacritty_terminal::vte::ansi::NamedColor;
    use mt_gpui_theme::Color;

    fn term(cols: usize, rows: usize) -> Terminal {
        Terminal::new(cols, rows)
    }

    fn hex(c: Color) -> u32 {
        c.to_u32_rgb()
    }

    #[test]
    fn utf8_char_split_across_chunks_is_parsed() {
        let mut t = term(10, 2);
        let bytes = "你".as_bytes();
        assert_eq!(bytes.len(), 3);
        t.feed(&bytes[..1]);
        t.feed(&bytes[1..2]);
        t.feed(&bytes[2..]);
        let snap = t.snapshot(&TermColors::dark());
        let c0 = snap.cell(0, 0).unwrap();
        assert_eq!(c0.ch, '你');
        assert!(c0.wide);
        assert!(snap.cell(0, 1).unwrap().spacer);
    }

    #[test]
    fn escape_sequence_split_across_chunks_is_parsed() {
        let mut t = term(10, 2);
        t.feed(b"\x1b[38;2;255;0;");
        t.feed(b"0mX");
        let snap = t.snapshot(&TermColors::dark());
        let cell = snap.cell(0, 0).unwrap();
        assert_eq!(cell.ch, 'X');
        assert_eq!(hex(cell.fg), 0xff0000);
    }

    #[test]
    fn cjk_wide_char_produces_spacer() {
        let mut t = term(10, 2);
        t.feed("你好\r\n".as_bytes());
        let snap = t.snapshot(&TermColors::dark());
        let c0 = snap.cell(0, 0).unwrap();
        assert_eq!(c0.ch, '你');
        assert!(c0.wide);
        assert!(snap.cell(0, 1).unwrap().spacer);
        let c2 = snap.cell(0, 2).unwrap();
        assert_eq!(c2.ch, '好');
        assert!(c2.wide);
        assert!(snap.cell(0, 3).unwrap().spacer);
    }

    #[test]
    fn ansi_16_256_and_truecolor_are_resolved() {
        let mut t = term(30, 2);
        t.feed(b"\x1b[31mA\x1b[38;5;196mB\x1b[38;2;1;2;3mC\x1b[0m");
        let snap = t.snapshot(&TermColors::dark());
        let colors = TermColors::dark();
        assert_eq!(hex(snap.cell(0, 0).unwrap().fg), hex(colors.named(alacritty_terminal::vte::ansi::NamedColor::Red)));
        assert_eq!(hex(snap.cell(0, 1).unwrap().fg), 0xff0000);
        assert_eq!(hex(snap.cell(0, 2).unwrap().fg), 0x010203);
    }

    #[test]
    fn background_defaults_and_explicit_background_are_resolved() {
        let mut t = term(10, 2);
        t.feed(b"\x1b[48;5;236;38;5;214mX\x1b[0m");
        let colors = TermColors::dark();
        let snap = t.snapshot(&colors);
        let default_cell = snap.cell(0, 1).unwrap();
        assert_eq!(hex(default_cell.bg), hex(colors.background()));
        assert_eq!(hex(default_cell.fg), hex(colors.foreground()));
        let cell = snap.cell(0, 0).unwrap();
        assert_eq!(hex(cell.bg), hex(colors.indexed(236)));
        assert_eq!(hex(cell.fg), hex(colors.indexed(214)));
    }

    #[test]
    fn cell_flags_cover_bold_italic_underline_reverse_dim_strike() {
        let mut t = term(10, 2);
        t.feed(b"\x1b[1;3;4;7;2;9mX\x1b[0m");
        let snap = t.snapshot(&TermColors::dark());
        let cell = snap.cell(0, 0).unwrap();
        assert_eq!(cell.ch, 'X');
        assert!(cell.bold);
        assert!(cell.italic);
        assert!(cell.underline);
        assert!(cell.reverse);
        assert!(cell.dim);
        assert!(cell.strikethrough);
        // Reverse swaps fg/bg after resolution (and DIM dims the fg before that).
        let colors = TermColors::dark();
        let expected = colors.resolve_cell(
            alacritty_terminal::vte::ansi::Color::Named(
                alacritty_terminal::vte::ansi::NamedColor::Foreground,
            ),
            alacritty_terminal::vte::ansi::Color::Named(
                alacritty_terminal::vte::ansi::NamedColor::Background,
            ),
            Flags::BOLD | Flags::ITALIC | Flags::UNDERLINE | Flags::INVERSE | Flags::DIM | Flags::STRIKEOUT,
        );
        assert_eq!(hex(cell.bg), hex(expected.bg));
        // Without DIM, reverse swaps the default foreground into the background.
        let mut plain = term(4, 1);
        plain.feed(b"\x1b[7mY");
        let snap = plain.snapshot(&colors);
        assert_eq!(hex(snap.cell(0, 0).unwrap().bg), hex(colors.foreground()));
        assert_eq!(hex(snap.cell(0, 0).unwrap().fg), hex(colors.background()));
    }

    #[test]
    fn cursor_position_and_shape_are_reported() {
        let mut t = term(10, 3);
        t.feed(b"ab\x1b[2;3H\x1b[4 q");
        let snap = t.snapshot(&TermColors::dark());
        let cursor = snap.cursor.unwrap();
        assert_eq!((cursor.row, cursor.col), (1, 2));
        assert_eq!(cursor.shape, CursorShape::Underline);
        assert!(cursor.is_visible());

        t.feed(b"\x1b[?25l");
        let snap = t.snapshot(&TermColors::dark());
        assert_eq!(snap.cursor.unwrap().shape, CursorShape::Hidden);
    }

    #[test]
    fn resize_updates_dimensions_and_keeps_content() {
        let mut t = term(10, 4);
        t.feed(b"hello");
        assert_eq!((t.cols(), t.rows()), (10, 4));
        t.resize(20, 6);
        assert_eq!((t.cols(), t.rows()), (20, 6));
        assert_eq!(t.row_text(0), "hello");
        let snap = t.snapshot(&TermColors::dark());
        assert_eq!(snap.cols, 20);
        assert_eq!(snap.rows, 6);
        assert_eq!(snap.cells.len(), 120);
        t.resize(0, 0);
        assert_eq!((t.cols(), t.rows()), (1, 1));
    }

    #[test]
    fn scrollback_keeps_history_and_scrolls_viewport() {
        let mut t = Terminal::with_scrollback(20, 3, 100);
        for i in 1..=10 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        assert!(t.history_size() >= 8, "history={}", t.history_size());
        assert_eq!(t.display_offset(), 0);
        let bottom = t.snapshot(&TermColors::dark());
        assert_eq!(bottom.rows, 3);

        t.scroll(5);
        assert!(t.display_offset() > 0);
        let scrolled = t.snapshot(&TermColors::dark());
        assert_eq!(scrolled.display_offset, t.display_offset());
        // Scrolled viewport must not equal the bottom viewport.
        assert_ne!(scrolled.cells, bottom.cells);

        t.scroll_to_top();
        let top = t.snapshot(&TermColors::dark());
        assert_eq!(top.display_offset, t.history_size());
        assert!(t.row_text(0).starts_with("line1"), "top row = {:?}", t.row_text(0));

        t.scroll_to_bottom();
        assert_eq!(t.display_offset(), 0);
    }

    #[test]
    fn scrollback_is_capped_by_history_limit() {
        let mut t = Terminal::with_scrollback(20, 2, 5);
        for i in 0..100 {
            t.feed(format!("x{i}\r\n").as_bytes());
        }
        assert!(t.history_size() <= 5, "history={}", t.history_size());
    }

    #[test]
    fn alternate_screen_preserves_main_scrollback() {
        let mut t = Terminal::with_scrollback(20, 3, 100);
        for i in 1..=8 {
            t.feed(format!("main{i}\r\n").as_bytes());
        }
        let main_history = t.history_size();
        let main_screen = t.screen_text();
        assert!(main_history > 0);

        t.feed(b"\x1b[?1049h");
        assert!(t.is_alt_screen());
        t.feed(b"ALT-SCREEN");
        assert!(t.screen_text().contains("ALT-SCREEN"));
        assert!(!t.screen_text().contains("main8"));

        t.feed(b"\x1b[?1049l");
        assert!(!t.is_alt_screen());
        assert_eq!(t.history_size(), main_history);
        assert_eq!(t.screen_text(), main_screen);
    }

    #[test]
    fn osc_0_and_2_emit_title_events_including_split_chunks() {
        let mut t = term(10, 2);
        t.feed(b"\x1b]0;hello\x07");
        let events = t.drain_events();
        assert!(events.contains(&TerminalEvent::Title("hello".to_owned())), "{events:?}");

        t.feed(b"\x1b]2;wor");
        assert!(t.drain_events().is_empty());
        t.feed(b"ld\x1b\\");
        let events = t.drain_events();
        assert!(events.contains(&TerminalEvent::Title("world".to_owned())), "{events:?}");
    }

    #[test]
    fn osc_7_emits_cwd_with_percent_decoding_and_split_chunks() {
        let mut t = term(10, 2);
        t.feed(b"\x1b]7;file://localhost/tmp/my%20proj\x07");
        let events = t.drain_events();
        assert_eq!(events, vec![TerminalEvent::Cwd("/tmp/my proj".to_owned())]);

        t.feed(b"\x1b]7;file://host");
        assert!(t.drain_events().is_empty());
        t.feed(b"/C:/Users/test\x07");
        let events = t.drain_events();
        assert_eq!(events, vec![TerminalEvent::Cwd("C:/Users/test".to_owned())]);
    }

    #[test]
    fn bell_emits_event() {
        let mut t = term(10, 2);
        t.feed(b"\x07");
        assert_eq!(t.drain_events(), vec![TerminalEvent::Bell]);
    }

    #[test]
    fn device_status_query_emits_pty_reply() {
        let mut t = term(10, 3);
        t.feed(b"\x1b[2;4H\x1b[6n");
        let events = t.drain_events();
        assert_eq!(events, vec![TerminalEvent::PtyWrite(b"\x1b[2;4R".to_vec())]);
    }

    #[test]
    fn replay_feed_does_not_answer_device_queries() {
        let mut t = term(10, 3);
        t.feed_replay(b"\x1b[2;4Hhello\x1b[6n\x1b[c");
        assert_eq!(t.drain_events(), Vec::new());
        assert!(t.screen_text().contains("hello"));
        // Live output still gets its reply.
        t.feed(b"\x1b[6n");
        assert_eq!(t.drain_events(), vec![TerminalEvent::PtyWrite(b"\x1b[2;9R".to_vec())]);
    }

    #[test]
    fn clear_screen_and_reset_clear_content() {
        let mut t = term(10, 2);
        t.feed(b"hello\r\nworld");
        t.clear_screen();
        let snap = t.snapshot(&TermColors::dark());
        assert!(snap.cells.iter().all(|c| c.ch == ' '));
        assert_eq!(t.cursor_cell(), Some((0, 0)));

        t.feed(b"abc");
        t.reset();
        let snap = t.snapshot(&TermColors::dark());
        assert!(snap.cells.iter().all(|c| c.ch == ' '));
        assert_eq!(t.cursor_cell(), Some((0, 0)));
    }

    #[test]
    fn row_and_cell_text_extraction() {
        let mut t = term(10, 3);
        t.feed(b"hello\r\nworld");
        assert_eq!(t.row_text(0), "hello");
        assert_eq!(t.row_text(1), "world");
        assert_eq!(t.row_text(2), "");
        assert_eq!(t.cell_text(0, 1).as_deref(), Some("e"));
        assert_eq!(t.cell_text(1, 0).as_deref(), Some("w"));
        assert_eq!(t.cell_text(9, 9), None);
        assert_eq!(t.screen_text(), "hello\nworld\n");
    }

    #[test]
    fn selection_text_is_extracted() {
        let mut t = term(20, 2);
        t.feed(b"hello world");
        assert!(!t.has_selection());
        t.start_selection(0, 0);
        t.update_selection(0, 4);
        assert!(t.has_selection());
        assert_eq!(t.selection_text().as_deref(), Some("hello"));

        // Selection is marked in the snapshot for rendering.
        let snap = t.snapshot(&TermColors::dark());
        assert!(snap.cell(0, 0).unwrap().selected);
        assert!(snap.cell(0, 4).unwrap().selected);
        assert!(!snap.cell(0, 5).unwrap().selected);

        t.update_selection(0, 10);
        assert_eq!(t.selection_text().as_deref(), Some("hello world"));
        t.clear_selection();
        assert!(!t.has_selection());
        assert_eq!(t.selection_text(), None);
    }

    #[test]
    fn selection_spanning_rows() {
        let mut t = term(10, 3);
        t.feed(b"abc\r\ndef");
        t.start_selection(0, 1);
        t.update_selection(1, 1);
        assert_eq!(t.selection_text().as_deref(), Some("bc\nde"));
    }

    #[test]
    fn bracketed_paste_and_cursor_mode_track_term_mode() {
        let mut t = term(10, 2);
        assert!(!t.bracketed_paste());
        assert!(!t.application_cursor());
        t.feed(b"\x1b[?2004h\x1b[?1h");
        assert!(t.bracketed_paste());
        assert!(t.application_cursor());
        t.feed(b"\x1b[?2004l\x1b[?1l");
        assert!(!t.bracketed_paste());
        assert!(!t.application_cursor());
    }

    #[test]
    fn wide_char_selection_includes_spacer() {
        let mut t = term(10, 2);
        t.feed("你好".as_bytes());
        t.start_selection(0, 0);
        t.update_selection(0, 2);
        assert_eq!(t.selection_text().as_deref(), Some("你好"));
        let snap = t.snapshot(&TermColors::dark());
        assert!(snap.cell(0, 0).unwrap().selected);
        assert!(snap.cell(0, 1).unwrap().selected);
        assert!(snap.cell(0, 2).unwrap().selected);
        assert!(snap.cell(0, 3).unwrap().selected);
    }

    fn assert_wide_pairs(snap: &GridSnapshot) {
        for row in 0..snap.rows {
            for col in 0..snap.cols {
                let cell = snap.cell(row, col).unwrap();
                if cell.wide {
                    assert!(
                        col + 1 < snap.cols,
                        "wide char clipped at right edge row {row} col {col}"
                    );
                    assert!(
                        snap.cell(row, col + 1).unwrap().spacer,
                        "wide char lacks spacer at row {row} col {col}"
                    );
                }
            }
        }
    }

    #[test]
    fn title_cwd_reset_events_leave_grid_untouched() {
        let mut t = term(12, 2);
        t.feed(b"root\x1b]0;build\x07");
        assert_eq!(
            t.drain_events(),
            vec![TerminalEvent::Title("build".to_owned())]
        );
        assert_eq!(t.row_text(0), "root");

        t.feed(b"\x1b]7;file://localhost/C:/proj%20one\x07");
        assert_eq!(
            t.drain_events(),
            vec![TerminalEvent::Cwd("C:/proj one".to_owned())]
        );
        t.feed(b"\x1b]7;file://localhost/C:/proj%20two\x1b\\");
        assert_eq!(
            t.drain_events(),
            vec![TerminalEvent::Cwd("C:/proj two".to_owned())]
        );

        t.feed(b"\x1b]2;run\x1b\\");
        assert_eq!(
            t.drain_events(),
            vec![TerminalEvent::Title("run".to_owned())]
        );
        assert_eq!(t.row_text(0), "root");

        // Pushing the initial (None) title, setting a title, then popping restores
        // the default and reports ResetTitle.
        let mut r = term(10, 2);
        r.feed(b"\x1b[22;0t");
        assert!(r.drain_events().is_empty());
        r.feed(b"\x1b]2;temp\x07");
        assert_eq!(
            r.drain_events(),
            vec![TerminalEvent::Title("temp".to_owned())]
        );
        r.feed(b"\x1b[23;0t");
        assert_eq!(r.drain_events(), vec![TerminalEvent::ResetTitle]);
        r.feed(b"ok");
        assert_eq!(r.row_text(0), "ok");
        assert!(r.drain_events().is_empty());
    }

    #[test]
    fn osc52_clipboard_store_emits_decoded_text() {
        let mut t = term(10, 2);
        t.feed(b"\x1b]52;c;SGVs");
        assert!(t.drain_events().is_empty());
        t.feed(b"bG8=\x1b\\");
        assert_eq!(
            t.drain_events(),
            vec![TerminalEvent::ClipboardStore("Hello".to_owned())]
        );
        assert_eq!(t.row_text(0), "");
    }

    #[test]
    fn bell_is_reported_without_touching_grid() {
        let mut t = term(10, 2);
        t.feed(b"ab\x07cd\x07\x07");
        assert_eq!(
            t.drain_events(),
            vec![TerminalEvent::Bell, TerminalEvent::Bell, TerminalEvent::Bell]
        );
        assert_eq!(t.row_text(0), "abcd");
        assert_eq!(t.cursor_cell(), Some((0, 4)));
    }

    #[test]
    fn resize_reflow_preserves_wrapped_text_and_cursor_bounds() {
        // Start with a soft-wrapped line (width 8); only wrapped lines carry the
        // WRAPLINE marker alacritty uses to reflow them on resize.
        let mut t = term(8, 4);
        t.feed(b"abcdefghijklmnop");
        let joined: String = (0..t.rows()).map(|r| t.row_text(r)).collect();
        assert_eq!(joined, "abcdefghijklmnop");
        assert_eq!(t.row_text(0), "abcdefgh");
        assert_eq!(t.row_text(1), "ijklmnop");
        if let Some((row, col)) = t.cursor_cell() {
            assert!(row < t.rows() && col < t.cols());
        }

        // Widening unwraps the soft-wrapped line back into one row.
        t.resize(20, 4);
        assert_eq!((t.cols(), t.rows()), (20, 4));
        assert_eq!(t.row_text(0), "abcdefghijklmnop");
        assert_eq!(t.row_text(1), "");
        let joined: String = (0..t.rows()).map(|r| t.row_text(r)).collect();
        assert_eq!(joined, "abcdefghijklmnop");
        let (row, col) = t.cursor_cell().expect("cursor visible after widening");
        assert_eq!(row, 0);
        assert!(col >= 16, "cursor should stay at the end of the line, got col {col}");

        // Narrowing again re-wraps the same logical line without losing text.
        t.resize(8, 4);
        assert_eq!((t.cols(), t.rows()), (8, 4));
        // The reflow can keep the cursor on the same viewport row by moving the
        // first wrapped line into scrollback; collecting from the top proves the
        // reflowed text round-trips without truncation.
        t.scroll_to_top();
        let joined: String = (0..t.rows()).map(|r| t.row_text(r)).collect();
        assert_eq!(joined, "abcdefghijklmnop", "narrowing must reflow, not truncate");
        t.scroll_to_bottom();
        if let Some((row, col)) = t.cursor_cell() {
            assert!(row < t.rows() && col < t.cols());
        }
        let snap = t.snapshot(&TermColors::dark());
        assert_eq!(snap.cells.len(), 8 * 4);
    }

    #[test]
    fn wide_cjk_cells_wrap_scrollback_and_resize_invariants() {
        let colors = TermColors::dark();
        // Width 4 forces "好b" onto a second line while keeping the wide pairs
        // intact, which gives resize reflow something real to unwrap/rewrap.
        let mut t = Terminal::with_scrollback(4, 3, 100);
        t.feed("你a好b".as_bytes());
        assert_eq!(t.row_text(0), "你a");
        assert_eq!(t.row_text(1), "好b");
        let joined: String = (0..t.rows()).map(|r| t.row_text(r)).collect();
        assert_eq!(joined, "你a好b");
        let snap = t.snapshot(&colors);
        assert!(snap.cell(0, 0).unwrap().wide);
        assert!(snap.cell(0, 1).unwrap().spacer);
        assert!(!snap.cell(0, 1).unwrap().wide);
        assert_eq!(snap.cell(0, 2).unwrap().ch, 'a');
        assert!(snap.cell(1, 0).unwrap().wide);
        assert!(snap.cell(1, 1).unwrap().spacer);
        assert_wide_pairs(&snap);
        assert_eq!(t.cursor_cell(), Some((1, 3)));

        // Widening unwraps the CJK line and keeps every wide char + spacer paired.
        t.resize(8, 3);
        let restored = t.screen_text();
        assert_eq!(t.row_text(0), "你a好b");
        assert!(restored.contains('你'), "screen:\n{restored}");
        assert!(restored.contains('好'), "screen:\n{restored}");
        let snap = t.snapshot(&colors);
        assert_eq!(snap.cells.len(), 8 * 3);
        assert_wide_pairs(&snap);
        assert_eq!(t.cursor_cell(), Some((0, 6)));

        // Narrowing back re-wraps without losing the wide characters.
        t.resize(4, 3);
        // Narrowing may spill the first wrapped line into scrollback (the cursor
        // stays on the same viewport row); collecting from the top proves the
        // reflowed text round-trips without truncation.
        t.scroll_to_top();
        let top_snap = t.snapshot(&colors);
        assert_eq!(top_snap.cells.len(), 4 * 3);
        assert_wide_pairs(&top_snap);
        let joined: String = (0..t.rows()).map(|r| t.row_text(r)).collect();
        assert_eq!(joined, "你a好b");
        t.scroll_to_bottom();
        let snap = t.snapshot(&colors);
        assert_eq!(snap.cells.len(), 4 * 3);
        assert_wide_pairs(&snap);
        // Scrollback containing wide characters keeps valid wide/spacer pairs.
        t.resize(8, 3);
        for i in 0..12 {
            t.feed(format!("行{i}\r\n").as_bytes());
        }
        assert!(t.history_size() > 0);
        t.scroll_to_top();
        let top = t.snapshot(&colors);
        assert_eq!(top.display_offset, t.history_size());
        assert_eq!(top.cells.len(), 8 * 3);
        assert_wide_pairs(&top);

        t.scroll_to_bottom();
        assert_eq!(t.display_offset(), 0);
        let bottom = t.snapshot(&colors);
        assert_eq!(bottom.cells.len(), 8 * 3);
        assert_wide_pairs(&bottom);
        assert!(t.cursor_cell().is_some());
    }

    #[test]
    fn selection_works_in_scrollback_and_marks_scrolled_snapshot() {
        let mut t = Terminal::with_scrollback(10, 2, 100);
        for i in 1..=6 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        assert!(t.history_size() >= 3, "history={}", t.history_size());
        t.scroll_to_top();
        assert!(t.display_offset() > 0);
        let top_row = t.row_text(0);
        t.start_selection(0, 0);
        t.update_selection(0, 9);
        let selected = t.selection_text().expect("selection over scrollback");
        assert_eq!(selected.trim_end(), top_row);

        let snap = t.snapshot(&TermColors::dark());
        assert_eq!(snap.display_offset, t.display_offset());
        assert!(snap.cell(0, 0).unwrap().selected);
        assert!(snap.cell(0, 9).unwrap().selected);
        assert!(!snap.cell(1, 0).unwrap().selected);

        t.scroll_to_bottom();
        assert_eq!(t.selection_text().as_deref(), Some(selected.as_str()));
        t.clear_selection();
        assert_eq!(t.selection_text(), None);
    }

    #[test]
    fn bracketed_paste_mode_pairs_with_encode_paste() {
        let mut t = term(10, 2);
        assert!(!t.bracketed_paste());
        assert_eq!(
            crate::input::encode_paste("echo 你好\n", t.bracketed_paste()),
            "echo 你好\r".as_bytes().to_vec()
        );
        t.feed(b"\x1b[?2004h");
        assert!(t.bracketed_paste());
        let mut expected = Vec::new();
        expected.extend_from_slice(b"\x1b[200~");
        expected.extend_from_slice("echo 你好\r".as_bytes());
        expected.extend_from_slice(b"\x1b[201~");
        assert_eq!(
            crate::input::encode_paste("echo 你好\n", t.bracketed_paste()),
            expected
        );
        t.feed(b"\x1b[?2004l");
        assert!(!t.bracketed_paste());
    }

    #[test]
    fn full_snapshot_repaint_is_complete_deterministic_and_restores_on_scroll() {
        let colors = TermColors::dark();
        let mut t = Terminal::with_scrollback(10, 2, 50);
        for i in 0..5 {
            t.feed(format!("row{i}\r\n").as_bytes());
        }
        let bottom = t.snapshot(&colors);
        assert_eq!(bottom.cells.len(), 20);
        assert_eq!(bottom.cells.len(), bottom.cols * bottom.rows);
        assert!(bottom.history_size >= 3, "history={}", bottom.history_size);
        // Repeated snapshots are deterministic: every paint covers the full grid.
        assert_eq!(t.snapshot(&colors), bottom);

        t.scroll(2);
        let scrolled = t.snapshot(&colors);
        assert!(scrolled.display_offset > 0);
        assert_eq!(scrolled.cells.len(), 20);
        assert_ne!(scrolled.cells, bottom.cells);

        t.scroll_to_bottom();
        assert_eq!(t.snapshot(&colors), bottom);

        // Alternate-screen full repaint hides the main grid and restores it exactly.
        t.feed(b"\x1b[?1049hALT");
        let alt = t.snapshot(&colors);
        assert!(alt.alt_screen);
        assert_eq!(alt.cells.len(), 20);
        assert!(t.screen_text().contains("ALT"));
        t.feed(b"\x1b[?1049l");
        let restored = t.snapshot(&colors);
        assert!(!restored.alt_screen);
        assert_eq!(restored.cells, bottom.cells);

        // Feeding escape sequences in split chunks ends at the same full snapshot.
        let mut split = term(12, 2);
        split.feed(b"\x1b[3");
        split.feed(b"1m");
        split.feed(b"AB");
        let mut whole = term(12, 2);
        whole.feed(b"\x1b[31mAB");
        assert_eq!(split.snapshot(&colors), whole.snapshot(&colors));
    }

    #[test]
    fn osc_7501_program_status_events_split_across_chunks() {
        let mut t = term(10, 2);
        t.feed(b"\x1b]7501;state=work");
        assert!(t.drain_events().is_empty());
        t.feed(b"ing:app=pi:kind=tool\x1b\\");
        let events = t.drain_events();
        assert_eq!(
            events,
            vec![TerminalEvent::ProgramStatus(ProgramStatus {
                state: "working".to_owned(),
                app: Some("pi".to_owned()),
                kind: Some("tool".to_owned()),
            })]
        );
        // The capability query is not a report.
        t.feed(b"\x1b]7501;?\x07");
        assert!(t.drain_events().is_empty());
        // Malformed reports without state are ignored.
        t.feed(b"\x1b]7501;app=pi\x07");
        assert!(t.drain_events().is_empty());
        assert_eq!(t.row_text(0), "");
    }

    #[test]
    fn mode_2031_toggles_emit_color_scheme_events() {
        let mut t = term(10, 2);
        t.feed(b"\x1b[?2004;2031h");
        assert_eq!(t.drain_events(), vec![TerminalEvent::ColorSchemeToggle(true)]);
        t.feed(b"\x1b[?2031");
        assert!(t.drain_events().is_empty());
        t.feed(b"l");
        assert_eq!(t.drain_events(), vec![TerminalEvent::ColorSchemeToggle(false)]);
        // Other private modes do not trigger a toggle.
        t.feed(b"\x1b[?25l\x1b[?2004h");
        assert!(t.drain_events().is_empty());
        // Bracketed paste still reaches the VTE parser.
        assert!(t.bracketed_paste());
    }

    #[test]
    fn mode_2031_scanner_rejects_near_misses_and_handles_subparams_and_8bit_csi() {
        let mut t = term(10, 2);
        // 20310 is not 2031.
        t.feed(b"\x1b[?20310h");
        assert!(t.drain_events().is_empty());
        // Sub-parameter syntax (`:2031`) is not mode 2031.
        t.feed(b"\x1b[?1:2031h\x1b[?:2031h");
        assert!(t.drain_events().is_empty());
        // 2031 as the third parameter still counts.
        t.feed(b"\x1b[?1004;2004;2031h");
        assert_eq!(t.drain_events(), vec![TerminalEvent::ColorSchemeToggle(true)]);
        // 8-bit CSI (0x9b) is accepted too.
        t.feed(b"\x9b?2031l");
        assert_eq!(t.drain_events(), vec![TerminalEvent::ColorSchemeToggle(false)]);
        // Subscribe and withdraw in one chunk emits both in order so flush_chunk sees the last toggle.
        t.feed(b"\x1b[?2031h\x1b[?2031l");
        assert_eq!(
            t.drain_events(),
            vec![
                TerminalEvent::ColorSchemeToggle(true),
                TerminalEvent::ColorSchemeToggle(false),
            ]
        );
    }

    #[test]
    fn osc_color_queries_reply_from_the_current_palette() {
        let colors = TermColors::dark();
        let mut t = term(10, 2);
        t.set_colors(colors);
        t.feed(b"\x1b]10;?\x07");
        let events = t.drain_events();
        let TerminalEvent::PtyWrite(bytes) = &events[0] else {
            panic!("expected PtyWrite, got {events:?}");
        };
        let reply = String::from_utf8_lossy(bytes);
        assert!(reply.starts_with("\x1b]10;rgb:d4d4/d4d4/d8d8"), "{reply:?}");

        t.feed(b"\x1b]11;?\x1b\\");
        let events = t.drain_events();
        let TerminalEvent::PtyWrite(bytes) = &events[0] else {
            panic!("expected PtyWrite, got {events:?}");
        };
        let reply = String::from_utf8_lossy(bytes);
        assert!(reply.starts_with("\x1b]11;rgb:1010/1111/1414"), "{reply:?}");

        t.feed(b"\x1b]4;1;?\x1b\\");
        let events = t.drain_events();
        let TerminalEvent::PtyWrite(bytes) = &events[0] else {
            panic!("expected PtyWrite, got {events:?}");
        };
        let reply = String::from_utf8_lossy(bytes);
        assert!(reply.starts_with("\x1b]4;1;rgb:e0e0/6c6c/6c6c"), "{reply:?}");

        // Replay never answers colour queries (would leak into live input).
        let mut replay = term(10, 2);
        replay.set_colors(colors);
        replay.feed_replay(b"\x1b]10;?\x07");
        assert!(replay.drain_events().is_empty());
    }

    #[test]
    fn mouse_mode_tracks_dec_private_modes() {
        let mut t = term(10, 2);
        assert!(!t.reports_mouse());
        assert!(!t.focus_reporting());
        t.feed(b"\x1b[?1000h\x1b[?1006h\x1b[?1004h");
        let mode = t.mouse_mode();
        assert!(mode.clicks && mode.sgr && mode.focus && mode.reports_mouse());
        assert!(!mode.drag && !mode.motion);
        assert!(t.focus_reporting());
        // 1002 replaces 1000 as the mouse mode (mutually exclusive).
        t.feed(b"\x1b[?1002h\x1b[?1004l");
        let mode = t.mouse_mode();
        assert!(mode.drag && !mode.clicks && !mode.focus);
        assert!(!t.focus_reporting());
        t.feed(b"\x1b[?1006l\x1b[?1002l");
        assert!(!t.reports_mouse());
    }

    #[test]
    fn double_click_word_selection_respects_punctuation_and_wide_chars() {
        let mut t = term(40, 2);
        t.feed(b"hello,world foo.bar");
        t.select_word(0, 0);
        assert_eq!(t.selection_text().as_deref(), Some("hello"));
        t.select_word(0, 7);
        assert_eq!(t.selection_text().as_deref(), Some("world"));
        t.select_word(0, 12);
        assert_eq!(t.selection_text().as_deref(), Some("foo.bar"));
        // A separator selects just that cell.
        t.select_word(0, 5);
        assert_eq!(t.selection_text().as_deref(), Some(","));

        let mut cjk = term(20, 2);
        cjk.feed("你好 world".as_bytes());
        cjk.select_word(0, 1);
        assert_eq!(cjk.selection_text().as_deref(), Some("你好"));
        cjk.select_word(0, 5);
        assert_eq!(cjk.selection_text().as_deref(), Some("world"));
    }

    #[test]
    fn triple_click_line_and_shift_click_extension_keep_anchor() {
        let mut t = term(20, 3);
        t.feed(b"first\r\nsecond\r\nthird");
        t.select_line(1);
        let line = t.selection_text().expect("line selection");
        assert!(line.starts_with("second"), "{line:?}");
        assert!(line.ends_with('\n'), "{line:?}");

        t.start_selection(0, 0);
        t.extend_selection(1, 2);
        assert_eq!(t.selection_text().as_deref(), Some("first\nsec"));
        // The anchor stays at (0,0), so a further shift-click shrinks the range.
        t.extend_selection(0, 4);
        assert_eq!(t.selection_text().as_deref(), Some("first"));
    }

    #[test]
    fn snapshot_carries_hidden_combining_and_bold_bright() {
        let colors = TermColors::dark();
        let mut t = term(20, 2);
        t.feed("e\u{301}\x1b[2;8mX\x1b[0m\x1b[1;31mR\x1b[0m".as_bytes());
        let snap = t.snapshot(&colors);
        let combining = snap.cell(0, 0).unwrap();
        assert_eq!(combining.ch, 'e');
        assert_eq!(combining.combining_len, 1);
        assert_eq!(combining.combining[0], '\u{301}');
        let hidden = snap.cell(0, 1).unwrap();
        assert_eq!(hidden.ch, 'X');
        assert!(hidden.hidden);
        assert!(hidden.dim);
        let bold = snap.cell(0, 2).unwrap();
        assert_eq!(bold.ch, 'R');
        assert!(bold.bold);
        assert_eq!(hex(bold.fg), hex(colors.named(NamedColor::BrightRed)));
        // Without bold, ANSI red stays red.
        let mut plain = term(4, 1);
        plain.feed(b"\x1b[31mR");
        let plain_snap = plain.snapshot(&colors);
        assert_eq!(hex(plain_snap.cell(0, 0).unwrap().fg), hex(colors.named(NamedColor::Red)));
    }

    #[test]
    fn scroll_to_offset_moves_viewport_absolutely() {
        let mut t = Terminal::with_scrollback(20, 3, 100);
        for i in 0..20 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        let history = t.history_size();
        assert!(history >= 10);
        t.scroll_to_offset(history);
        assert_eq!(t.display_offset(), history);
        t.scroll_to_offset(history / 2);
        assert_eq!(t.display_offset(), history / 2);
        t.scroll_to_offset(0);
        assert_eq!(t.display_offset(), 0);
        // Out-of-range offsets clamp to the history size.
        t.scroll_to_offset(usize::MAX);
        assert_eq!(t.display_offset(), t.history_size());
    }

    #[test]
    fn cursor_blinking_tracks_deccusr_and_mode_12() {
        let mut t = term(10, 2);
        // Default matches 0.9.9 term.ts: blinking bar cursor.
        assert!(t.cursor_blinking());
        assert_eq!(
            t.snapshot(&TermColors::dark()).cursor.unwrap().shape,
            CursorShape::Beam
        );
        t.feed(b"\x1b[?12l");
        assert!(!t.cursor_blinking());
        t.feed(b"\x1b[?12h");
        assert!(t.cursor_blinking());
        t.feed(b"\x1b[?12l");
        assert!(!t.cursor_blinking());
        t.feed(b"\x1b[5 q");
        assert!(t.cursor_blinking());
        t.feed(b"\x1b[2 q");
        assert!(!t.cursor_blinking());
    }

    #[test]
    fn live_scrollback_setter_clamps_and_shrinks_history() {
        let mut t = Terminal::with_scrollback(20, 2, 100);
        for i in 0..30 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        assert!(t.history_size() > 10);
        t.set_scrollback(5);
        assert!(t.history_size() <= 5);
        t.set_scrollback(usize::MAX);
        assert_eq!(t.display_offset(), 0);
    }

    #[test]
    fn buffer_text_includes_scrollback_and_uses_alt_screen_when_active() {
        let mut t = Terminal::with_scrollback(20, 3, 100);
        for i in 0..8 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        let text = t.buffer_text();
        assert!(text.starts_with("line0\n"), "buffer: {text:?}");
        assert!(text.contains("line7"), "buffer: {text:?}");
        assert!(text.lines().all(|line| !line.ends_with(' ')), "trimmed: {text:?}");

        t.feed(b"\x1b[?1049h\x1b[2J\x1b[Halternate screen");
        let alt = t.buffer_text();
        assert!(alt.contains("alternate screen"), "alt: {alt:?}");
        assert!(!alt.contains("line0"), "alt must not expose history: {alt:?}");
        assert!(!alt.contains("line7"), "alt must not expose scrollback: {alt:?}");
    }

    #[test]
    fn set_alternate_screen_syncs_mode_without_emitting_replies() {
        // P0-5 regression: daemon attach altScreen syncs mode cleanly.
        let mut t = Terminal::new(20, 4);
        assert!(!t.is_alt_screen());
        t.set_alternate_screen(true);
        assert!(t.is_alt_screen());
        assert!(t.drain_events().into_iter().all(|e| !matches!(e, TerminalEvent::PtyWrite(_))));
        t.set_alternate_screen(false);
        assert!(!t.is_alt_screen());
    }
}
