//! `TerminalView`: the GPUI entity wrapping a [`Terminal`].
//!
//! Input, resize, title/cwd and bell are exposed through
//! [`TerminalViewEvent`] (`EventEmitter`); the shell subscribes with
//! `cx.subscribe(&view, |shell, view, event, cx| ...)` and writes `Input` /
//! `PtyReply` bytes to the PTY and feeds PTY output back with
//! [`TerminalView::feed`].
//! Additional surfaces the shell can opt into (leaving the original event enum
//! untouched so existing consumers keep compiling):
//!
//! - [`TerminalPanelEvent`]: link-panel row actions (`LinkPanelAction`) and
//!   Ctrl+right-click "Add to chat" selection quotes. Subscribe with
//!   `cx.subscribe(&view, |shell, _view, event: &TerminalPanelEvent, cx| ...)`.
//! - [`TerminalAgentEvent`]: agent status snapshots (`AgentStatusSnapshot` with
//!   `busy`, `attention`, `done`, `label`, `command`, `title_state`,
//!   `program_status`) rebuilt from OSC 0/2 titles, OSC 7501 and output
//!   recency. Subscribe like `TerminalPanelEvent`.
//! - Wiring hooks for the shell (all additive, no app edit required in this
//!   crate):
//!   - [`TerminalView::set_command`] — launch command (`"pi"`, `"claude"`, …)
//!     so the tracker knows agent tabs and pi title rules.
//!   - [`TerminalView::set_session_naming`] — durable tab title + cwd for
//!     `useful_label`/session-name filtering.
//!   - [`TerminalView::set_looking_at`] — whether this tab is visible and the
//!     window focused; a busy -> idle edge while `false` raises `done`.
//!   - [`TerminalView::acknowledge_agent`] — clear the finished bell when the
//!     user looks at the tab.
//!   - [`TerminalView::paste_file_paths`] — drag/drop or external file lists
//!     pasted as prompt-ready bare paths.
//!   - [`TerminalView::set_palette_override`] — optional terminal palette
//!     override (Graphite stays default); OSC 4/10/11 query replies follow it.
//!   - [`TerminalView::handle_focus_change`] — DECSET 1004 focus reporting
//!     (also hooked automatically from window focus listeners in the element).
//!   - The terminal itself renders the link hover panel and emits
//!     [`TerminalViewEvent::OpenLink`] for plain/panel opens; `Reveal`,
//!     `OpenWithDefault` and editor-choice rows surface as
//!     [`TerminalPanelEvent::Action`] for the shell to execute.

use std::ops::Range;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    div, font, point, px, size, App, Bounds, ClipboardEntry, ClipboardItem, Context, CursorStyle,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render,
    ScrollDelta, ScrollEvent, SharedString, Task, TextRun, UTF16Selection, Window,
};
use mt_gpui_theme::{
    flush_chunk, observe_theme, record_toggle, ColorSchemeState, GraphiteTheme,
    TerminalPalette, INITIAL_COLOR_SCHEME_STATE, MODE_2031, MONO_FONT_FAMILY,
    DEFAULT_TERMINAL_FONT_SIZE,
};

use crate::agent_state::{
    AgentStatusSnapshot, AgentStatusTracker, ProgramStatus, SessionNaming,
};
use crate::colors::TermColors;
use crate::element::TerminalElement;
use crate::ime::{pi_ime_anchor, CompositionState};
use crate::input::{
    encode_focus_report, encode_key, encode_mouse_event, encode_paste, keystroke_to_key,
    InputModes, KeyModifiers, MouseButton as ReportButton, MouseEventKind,
};
use crate::link_panel::{
    self, LinkOpenEditor, LinkPanelAction, LinkPanelContent, LinkPanelState, PanelPoint, Rect,
};
use crate::links::{self, LinkTarget, TerminalLink};
use crate::paste;
use crate::scrollbar::{self, ScrollbarGeometry, ScrollbarHit};
use crate::terminal::{GridSnapshot, Terminal, TerminalEvent};

/// Fallback line height factor (em) when font metrics are unavailable.
pub const DEFAULT_LINE_HEIGHT_FACTOR: f32 = 1.35;

/// Cursor blink interval (matches xterm.js' 530 ms default).
pub const CURSOR_BLINK_MS: u64 = 530;

/// Events emitted by [`TerminalView`] for the shell to react to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalViewEvent {
    /// User key / IME / paste bytes to write to the PTY.
    Input(Vec<u8>),
    /// Terminal replies to queries (DSR, DA, colour queries) to write to the PTY.
    PtyReply(Vec<u8>),
    /// OSC 0/2 window title.
    Title(String),
    /// OSC 0/2 reset.
    ResetTitle,
    /// OSC 7 cwd.
    Cwd(String),
    /// BEL.
    Bell,
    /// OSC 52 clipboard store request.
    ClipboardStore(String),
    /// Grid size changed; the shell should send `pty_resize`.
    Resize { cols: usize, rows: usize },
    /// Ctrl/Cmd+click on a validated link in the grid. `target` is already
    /// checked: file paths are absolute/normalized (and exist), URLs are
    /// `http` / `https` / `mailto`.
    ///
    /// `shift` carries the old `openFilePathDirect` split: `false` opens a
    /// file with the first installed editor (at `line`/`column`) when one
    /// exists and falls back to the OS default, a URL in the browser, and a
    /// folder with the OS default; `true` (Shift+Ctrl/Cmd+click) always asks
    /// for the OS default program. The view itself launches nothing.
    OpenLink { target: LinkTarget, shift: bool },
}

/// Panel-originated events (link panel actions, Ctrl+right-click quote).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalPanelEvent {
    /// A row in the hover panel was picked. `CopyPath` / `CopyUrl` are already
    /// written to the clipboard by the view; the shell may still record them.
    Action { target: LinkTarget, action: LinkPanelAction },
    /// Ctrl+right-click on a non-empty selection: quote it into the chat
    /// composer (same `mt:add-to-chat` gesture as the 0.9.9 renderer).
    AddToChat { text: String },
}

/// Agent status snapshot emitted whenever busy/attention/done/label changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalAgentEvent {
    pub status: AgentStatusSnapshot,
}

#[derive(Clone, Debug)]
pub(crate) struct PanelSubmenuPaint {
    pub parent_row: usize,
    pub rect: link_panel::Rect,
    pub hovered_row: Option<usize>,
}

/// A rectangle in host-relative f64 pixels for the hover panel.
#[derive(Clone, Debug)]
pub(crate) struct PanelPaint {
    pub content: LinkPanelContent,
    pub rect: link_panel::Rect,
    pub hovered_row: Option<usize>,
    pub submenu: Option<PanelSubmenuPaint>,
}

/// Main panel plus optional second-level flyout geometry for one paint/click.
struct PanelGeometry {
    content: LinkPanelContent,
    rect: Rect,
    /// `(parent row index, submenu rect)` when a submenu is open.
    submenu: Option<(usize, Rect)>,
}

/// Metrics and palette captured for one paint pass.
#[derive(Clone)]
pub(crate) struct PaintMetrics {
    pub cell_width: Pixels,
    pub line_height: Pixels,
    pub font_size: Pixels,
    pub font_family: SharedString,
    pub colors: TermColors,
}

fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

pub struct TerminalView {
    focus_handle: FocusHandle,
    terminal: Terminal,
    colors: TermColors,
    palette_override: Option<TerminalPalette>,
    color_scheme: ColorSchemeState,
    font_family: SharedString,
    font_size: Pixels,
    cell_width: Pixels,
    line_height: Pixels,
    metrics_measured: bool,
    last_bounds: Option<Bounds<Pixels>>,
    selecting: bool,
    title: Option<String>,
    cwd: Option<String>,
    session_cwd: Option<String>,
    /// Home directory used to resolve `~/...` links.
    home_dir: Option<String>,
    /// Link currently under the pointer (drives hover underline and cursor).
    hovered_link: Option<TerminalLink>,
    composition: CompositionState,
    link_panel: LinkPanelState,
    /// Installed file-opening editors reported by the host.
    link_openers: Vec<LinkOpenEditor>,
    reviewer_menu: link_panel::ReviewerMenu,
    panel_hover_row: Option<usize>,
    /// Main-panel row whose submenu flyout is open, if any.
    panel_submenu_row: Option<usize>,
    /// Hovered row inside the open submenu flyout.
    panel_submenu_hover: Option<usize>,
    panel_row_text: Option<String>,
    panel_task: Option<Task<()>>,
    agent: AgentStatusTracker,
    looking_at: bool,
    focused: bool,
    output_task: Option<Task<()>>,
    blink_on: bool,
    _blink_task: Option<Task<()>>,
    mouse_reporting_down: Option<gpui::MouseButton>,
    scrollbar_dragging: bool,
    focus_hooks_installed: bool,
}

impl EventEmitter<TerminalViewEvent> for TerminalView {}
impl EventEmitter<TerminalPanelEvent> for TerminalView {}
impl EventEmitter<TerminalAgentEvent> for TerminalView {}

impl TerminalView {
    pub fn new(theme: GraphiteTheme, cx: &mut Context<Self>) -> Self {
        let colors = TermColors::new(theme);
        let mut terminal = Terminal::new(80, 24);
        terminal.set_colors(colors);
        let blink_task = cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(CURSOR_BLINK_MS))
                .await;
            let alive = this
                .update(cx, |view, cx| {
                    if view.terminal.cursor_blinking() {
                        view.blink_on = !view.blink_on;
                        cx.notify();
                    } else if !view.blink_on {
                        view.blink_on = true;
                        cx.notify();
                    }
                })
                .is_ok();
            if !alive {
                break;
            }
        });
        Self {
            focus_handle: cx.focus_handle(),
            terminal,
            colors,
            palette_override: None,
            color_scheme: INITIAL_COLOR_SCHEME_STATE,
            font_family: SharedString::from(MONO_FONT_FAMILY),
            font_size: px(DEFAULT_TERMINAL_FONT_SIZE),
            cell_width: px(8.0),
            line_height: px(DEFAULT_TERMINAL_FONT_SIZE * DEFAULT_LINE_HEIGHT_FACTOR),
            metrics_measured: false,
            last_bounds: None,
            selecting: false,
            title: None,
            cwd: None,
            session_cwd: None,
            home_dir: std::env::var("USERPROFILE")
                .or_else(|_| std::env::var("HOME"))
                .ok(),
            hovered_link: None,
            composition: CompositionState::default(),
            link_panel: LinkPanelState::new(),
            link_openers: Vec::new(),
            reviewer_menu: link_panel::ReviewerMenu::default(),
            panel_hover_row: None,
            panel_submenu_row: None,
            panel_submenu_hover: None,
            panel_row_text: None,
            panel_task: None,
            agent: AgentStatusTracker::new(),
            looking_at: true,
            focused: true,
            output_task: None,
            blink_on: true,
            _blink_task: Some(blink_task),
            mouse_reporting_down: None,
            scrollbar_dragging: false,
            focus_hooks_installed: false,
        }
    }

    pub fn terminal(&self) -> &Terminal {
        &self.terminal
    }

    pub fn terminal_mut(&mut self) -> &mut Terminal {
        &mut self.terminal
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    /// Session (spawn) directory used to resolve relative link paths.
    pub fn set_link_cwd(&mut self, cwd: impl Into<String>) {
        self.session_cwd = Some(cwd.into());
        self.hovered_link = None;
        self.link_panel.dismiss();
    }

    /// Override the home directory used for `~/...` links.
    pub fn set_home_dir(&mut self, home: Option<String>) {
        self.home_dir = home;
        self.hovered_link = None;
        self.link_panel.dismiss();
    }

    /// Installed editors that can open files, in the host's preference order
    /// (`mt-core::openers::list_openers()` filtered by `files`). Drives the
    /// "Open in…" submenu; the first entry is also the Ctrl/Cmd+click target
    /// the shell should use for `OpenLink { shift: false }`. The view only
    /// reports the pick and never launches a program.
    pub fn set_link_openers(&mut self, openers: Vec<LinkOpenEditor>) {
        if self.link_openers == openers {
            return;
        }
        self.link_openers = openers;
        self.link_panel.set_openers(self.link_openers.clone());
        self.link_panel.dismiss();
        self.reset_panel_state();
        self.hovered_link = None;
    }

    /// Configure the Presentation Reviewer row shown in the hover panel.
    pub fn set_reviewer_menu(&mut self, reviewer: link_panel::ReviewerMenu) {
        if self.reviewer_menu == reviewer { return; }
        self.reviewer_menu = reviewer;
        self.link_panel.set_reviewer_menu(reviewer);
        self.link_panel.dismiss();
        self.reset_panel_state();
        self.hovered_link = None;
    }

    /// The editors currently offered in the panel's submenu.
    pub fn link_openers(&self) -> &[LinkOpenEditor] {
        &self.link_openers
    }

    /// Link currently under the pointer, if any.
    pub fn hovered_link(&self) -> Option<&TerminalLink> {
        self.hovered_link.as_ref()
    }

    pub fn link_panel(&self) -> &LinkPanelState {
        &self.link_panel
    }

    pub fn composition(&self) -> &CompositionState {
        &self.composition
    }

    /// The command this tab was started as (e.g. `"pi"`), for agent status.
    pub fn set_command(&mut self, command: Option<String>, cx: &mut Context<Self>) {
        self.agent.set_command(command);
        self.emit_agent(cx);
    }

    /// Tell the tracker whether this tab is the visible/focused one. A busy ->
    /// idle edge while `looking_at == false` raises the finished bell.
    pub fn set_looking_at(&mut self, looking_at: bool) {
        self.looking_at = looking_at;
    }

    pub fn set_session_naming(&mut self, title: Option<String>, cwd: Option<String>) {
        self.agent.set_session(SessionNaming { title, cwd });
    }

    pub fn agent_status(&self) -> AgentStatusSnapshot {
        self.agent.snapshot()
    }

    /// The user looked at this tab: clears the finished bell.
    pub fn acknowledge_agent(&mut self, cx: &mut Context<Self>) -> bool {
        let changed = self.agent.acknowledge();
        if changed {
            self.emit_agent(cx);
            cx.notify();
        }
        changed
    }

    fn emit_agent(&mut self, cx: &mut Context<Self>) {
        let status = self.agent.snapshot();
        cx.emit(TerminalAgentEvent { status });
    }

    pub(crate) fn hovered_link_range(&self) -> Option<mt_workspace_model::logical_lines::BufferRange> {
        self.hovered_link.as_ref().map(|link| link.range)
    }

    fn link_cwd(&self) -> &str {
        self.session_cwd
            .as_deref()
            .or(self.cwd.as_deref())
            .unwrap_or("")
    }

    fn link_at_position(&self, position: Point<Pixels>) -> Option<TerminalLink> {
        let bounds = self.last_bounds?;
        let snapshot = self.terminal.snapshot(&self.colors);
        let links = links::links_from_snapshot_existing(
            &snapshot,
            self.link_cwd(),
            self.home_dir.as_deref(),
        );
        if links.is_empty() {
            return None;
        }
        let screen_box = links::ScreenBox {
            left: bounds.left().as_f32() as f64,
            top: bounds.top().as_f32() as f64,
            width: (self.cell_width.as_f32() * snapshot.cols as f32) as f64,
            height: (self.line_height.as_f32() * snapshot.rows as f32) as f64,
        };
        let grid = links::Grid {
            cols: snapshot.cols as f64,
            rows: snapshot.rows as f64,
            viewport_y: links::snapshot_base_row(&snapshot) as f64,
        };
        let pointer = links::Point {
            x: position.x.as_f32() as f64,
            y: position.y.as_f32() as f64,
        };
        links::link_at_point(&links, pointer, screen_box, grid).cloned()
    }

    fn host_point(&self, position: Point<Pixels>) -> Option<PanelPoint> {
        let bounds = self.last_bounds?;
        Some(PanelPoint {
            x: (position.x - bounds.left()).as_f32() as f64,
            y: (position.y - bounds.top()).as_f32() as f64,
        })
    }

    fn schedule_panel_tick(&mut self, delay_ms: u64, cx: &mut Context<Self>) {
        self.panel_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay_ms.max(1)))
                .await;
            let _ = this.update(cx, |view, cx| view.panel_tick(cx));
        }));
    }

    fn reset_panel_state(&mut self) {
        self.panel_hover_row = None;
        self.panel_submenu_row = None;
        self.panel_submenu_hover = None;
        self.panel_row_text = None;
    }

    fn reset_panel_hover(&mut self) {
        self.panel_hover_row = None;
        self.panel_submenu_hover = None;
    }

    fn panel_tick(&mut self, cx: &mut Context<Self>) {
        let became_visible = self.link_panel.tick(now_ms());
        if became_visible {
            self.panel_row_text = self.panel_range_row_text();
            self.panel_hover_row = None;
            self.panel_submenu_row = None;
            self.panel_submenu_hover = None;
            cx.notify();
        } else if !self.link_panel.is_visible() {
            if self.panel_hover_row.is_some()
                || self.panel_submenu_row.is_some()
                || self.panel_submenu_hover.is_some()
            {
                self.reset_panel_state();
                cx.notify();
            }
        } else if self.link_panel.should_hide(now_ms()) {
            self.link_panel.dismiss();
            self.reset_panel_state();
            cx.notify();
        }
    }

    fn panel_range_row_text(&self) -> Option<String> {
        let range = *self.link_panel.range()?;
        let snapshot = self.terminal.snapshot(&self.colors);
        let row = links::viewport_row_for_buffer_row(&snapshot, range.start.y)?;
        Some(self.terminal.row_text(row))
    }

    fn panel_geometry(&self) -> Option<PanelGeometry> {
        let content = self.link_panel.content()?.clone();
        let bounds = self.last_bounds?;
        let host_w = bounds.size.width.as_f32() as f64;
        let host_h = bounds.size.height.as_f32() as f64;
        let (w, h) = link_panel::panel_size(&content);
        let rect = self.link_panel.rect(w, h, host_w, host_h)?;
        let submenu = self.panel_submenu_row.and_then(|parent| {
            let rows = &content.rows.get(parent)?.submenu;
            if rows.is_empty() {
                return None;
            }
            let (sw, sh) = link_panel::submenu_size(rows);
            let row_top = link_panel::panel_rows_top(&content)
                + parent as f64 * link_panel::PANEL_ROW_H;
            let srect = link_panel::place_submenu(rect, row_top, sw, sh, host_w, host_h);
            Some((parent, srect))
        });
        Some(PanelGeometry {
            content,
            rect,
            submenu,
        })
    }

    pub(crate) fn paint_panel(&self) -> Option<PanelPaint> {
        let geo = self.panel_geometry()?;
        let submenu = geo.submenu.map(|(parent_row, rect)| PanelSubmenuPaint {
            parent_row,
            rect,
            hovered_row: self.panel_submenu_hover,
        });
        Some(PanelPaint {
            content: geo.content,
            rect: geo.rect,
            hovered_row: self.panel_hover_row,
            submenu,
        })
    }

    fn activate_panel_row(
        &mut self,
        target: &LinkTarget,
        row: link_panel::LinkPanelRow,
        cx: &mut Context<Self>,
    ) {
        match &row.action {
            LinkPanelAction::CopyPath => {
                if let LinkTarget::File { path, .. } = target {
                    // Without the :line:col suffix and in native separators.
                    let text = link_panel::display_path(path, cfg!(windows));
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            LinkPanelAction::CopyUrl => {
                if let LinkTarget::Url { url } = target {
                    cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                }
            }
            LinkPanelAction::Open | LinkPanelAction::OpenUrl => {
                cx.emit(TerminalViewEvent::OpenLink {
                    target: target.clone(),
                    shift: false,
                });
            }
            LinkPanelAction::Submenu
            | LinkPanelAction::OpenInEditor { .. }
            | LinkPanelAction::OpenWithDefault
            | LinkPanelAction::Reveal
            | LinkPanelAction::OpenInReviewer => {}
        }
        cx.emit(TerminalPanelEvent::Action {
            target: target.clone(),
            action: row.action,
        });
    }

    fn panel_click(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let Some(host_point) = self.host_point(position) else {
            return false;
        };
        let Some(geo) = self.panel_geometry() else {
            return false;
        };
        // Check the flyout first: it is drawn above the panel and overlaps
        // the parent panel's edge by SUBMENU_OVERLAP.
        if let Some((parent, srect)) = geo.submenu {
            if srect.contains(host_point.x, host_point.y) {
                let rows = &geo.content.rows[parent].submenu;
                if let Some(index) = link_panel::panel_row_index(
                    host_point,
                    srect,
                    link_panel::SUBMENU_PAD,
                    link_panel::PANEL_ROW_H,
                    rows.len(),
                ) {
                    let row = rows[index].clone();
                    self.link_panel.dismiss_at(host_point);
                    self.reset_panel_state();
                    self.hovered_link = None;
                    self.activate_panel_row(&geo.content.target, row, cx);
                    cx.notify();
                }
                return true;
            }
        }
        if !geo.rect.contains(host_point.x, host_point.y) {
            return false;
        }
        let rows_top = link_panel::panel_rows_top(&geo.content);
        if let Some(index) = link_panel::panel_row_index(
            host_point,
            geo.rect,
            rows_top,
            link_panel::PANEL_ROW_H,
            geo.content.rows.len(),
        ) {
            let row = geo.content.rows[index].clone();
            if !row.submenu.is_empty() {
                // Pressing a submenu row opens its second level and keeps the
                // panel up (old `mousedown` on a `.has-submenu` row).
                self.panel_submenu_row = Some(index);
                self.panel_submenu_hover = None;
                self.panel_hover_row = Some(index);
                cx.notify();
                return true;
            }
            self.link_panel.dismiss_at(host_point);
            self.reset_panel_state();
            self.hovered_link = None;
            self.activate_panel_row(&geo.content.target, row, cx);
            cx.notify();
        }
        true
    }

    fn point_in_panel(&self, position: Point<Pixels>) -> bool {
        let Some(host_point) = self.host_point(position) else {
            return false;
        };
        let Some(geo) = self.panel_geometry() else {
            return false;
        };
        if let Some((_, srect)) = geo.submenu {
            if srect.contains(host_point.x, host_point.y) {
                return true;
            }
        }
        geo.rect.contains(host_point.x, host_point.y)
    }

    fn update_hover(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let next = self.link_at_position(position);
        let changed = next != self.hovered_link;
        if changed {
            self.hovered_link = next;
            cx.notify();
        }
        let now = now_ms();
        if let Some(link) = self.hovered_link.clone() {
            if let Some(hp) = self.host_point(position) {
                if let Some(deadline) = self
                    .link_panel
                    .hover(link.target.clone(), link.range, hp, now)
                {
                    self.schedule_panel_tick(deadline.saturating_sub(now), cx);
                }
            }
        } else if let Some(deadline) = self.link_panel.leave(now) {
            self.reset_panel_hover();
            self.schedule_panel_tick(deadline.saturating_sub(now), cx);
            cx.notify();
        }
    }

    pub fn set_theme(&mut self, theme: GraphiteTheme, cx: &mut Context<Self>) {
        self.colors = TermColors::new(theme);
        if let Some(palette) = self.palette_override {
            self.colors.palette = palette;
        }
        self.terminal.set_colors(self.colors);
        let (state, report) = observe_theme(self.color_scheme, self.colors.theme.scheme);
        self.color_scheme = state;
        if let Some(report) = report {
            self.send_reply(report.as_bytes().to_vec(), cx);
        }
        cx.notify();
    }

    /// Override the 16-colour ANSI palette (and cursor/selection colours)
    /// without changing the Graphite chrome. `None` restores the theme palette.
    /// OSC 4/10/11 colour-query replies reflect the override.
    pub fn set_palette_override(
        &mut self,
        palette: Option<TerminalPalette>,
        cx: &mut Context<Self>,
    ) {
        self.palette_override = palette;
        self.colors = TermColors::new(self.colors.theme);
        if let Some(palette) = palette {
            self.colors.palette = palette;
        }
        self.terminal.set_colors(self.colors);
        cx.notify();
    }

    pub fn palette_override(&self) -> Option<TerminalPalette> {
        self.palette_override
    }

    pub fn set_font_size(&mut self, font_size: Pixels, cx: &mut Context<Self>) {
        self.font_size = font_size.max(px(4.0));
        self.metrics_measured = false;
        cx.notify();
    }

    pub fn set_scrollback(&mut self, lines: usize, cx: &mut Context<Self>) {
        self.terminal.set_scrollback(lines);
        cx.notify();
    }

    pub fn cell_width(&self) -> Pixels {
        self.cell_width
    }

    pub fn line_height(&self) -> Pixels {
        self.line_height
    }

    pub(crate) fn focus_handle_ref(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Feed raw PTY output bytes into the terminal and notify subscribers.
    pub fn feed(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if bytes.is_empty() {
            return;
        }
        self.terminal.feed(bytes);
        self.flush_terminal_events(true, cx);
        // Grid contents moved under a stationary pointer; re-validate on the
        // next mouse move instead of underlining stale cells.
        self.hovered_link = None;
        // The hover panel only has to go when the row it describes changed
        // (matches `onOutput` in file-links.ts); a spinner elsewhere must not
        // take it away.
        if self.link_panel.is_visible() {
            let current = self.panel_range_row_text();
            if current != self.panel_row_text {
                self.link_panel.dismiss();
                self.reset_panel_state();
            }
        }
        if self.agent.note_output(self.looking_at) {
            self.emit_agent(cx);
        }
        self.schedule_output_expiry(cx);
        cx.notify();
    }

    fn schedule_output_expiry(&mut self, cx: &mut Context<Self>) {
        if !self.agent.is_agent() {
            return;
        }
        self.output_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(
                    crate::agent_state::BUSY_OUTPUT_MS,
                ))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.agent.expire_output(view.looking_at) {
                    view.emit_agent(cx);
                    cx.notify();
                }
            });
        }));
    }

    /// Feed historical replay bytes: paint them, but do not emit `PtyReply`.
    pub fn feed_replay(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if bytes.is_empty() {
            return;
        }
        self.terminal.feed_replay(bytes);
        self.flush_terminal_events(false, cx);
        self.hovered_link = None;
        cx.notify();
    }

    fn flush_terminal_events(&mut self, allow_replies: bool, cx: &mut Context<Self>) {
        for event in self.terminal.drain_events() {
            match event {
                TerminalEvent::Title(title) => {
                    self.title = Some(title.clone());
                    if self.agent.note_title(&title, self.looking_at) {
                        self.emit_agent(cx);
                    }
                    cx.emit(TerminalViewEvent::Title(title));
                }
                TerminalEvent::ResetTitle => {
                    self.title = None;
                    cx.emit(TerminalViewEvent::ResetTitle);
                }
                TerminalEvent::Cwd(cwd) => {
                    self.cwd = Some(cwd.clone());
                    cx.emit(TerminalViewEvent::Cwd(cwd));
                }
                TerminalEvent::Bell => cx.emit(TerminalViewEvent::Bell),
                TerminalEvent::PtyWrite(bytes) => {
                    if allow_replies {
                        cx.emit(TerminalViewEvent::PtyReply(bytes));
                    }
                }
                TerminalEvent::ClipboardStore(text) => {
                    cx.emit(TerminalViewEvent::ClipboardStore(text))
                }
                TerminalEvent::ProgramStatus(status) => {
                    self.note_program_status(status, cx);
                }
                TerminalEvent::ColorSchemeToggle(on) => {
                    let scheme = self.colors.theme.scheme;
                    let state = record_toggle(self.color_scheme, &[MODE_2031], on);
                    let (state, report) = flush_chunk(state, scheme);
                    self.color_scheme = state;
                    if allow_replies {
                        if let Some(report) = report {
                            self.send_reply(report.as_bytes().to_vec(), cx);
                        }
                    }
                }
            }
        }
    }

    /// Sync the alternate-screen flag reported by the PTY daemon on attach/data.
    pub fn set_alternate_screen(&mut self, alt_screen: bool, cx: &mut Context<Self>) {
        if self.terminal.is_alt_screen() != alt_screen {
            self.terminal.set_alternate_screen(alt_screen);
            self.hovered_link = None;
            cx.notify();
        }
    }

    /// Feed a title reported out-of-band by the daemon (e.g. `Replay.last_title`)
    /// into the agent tracker so task labels and spinner state survive reconnect.
    pub fn note_external_title(&mut self, title: &str, cx: &mut Context<Self>) {
        self.title = Some(title.to_owned());
        if self.agent.note_title(title, self.looking_at) {
            self.emit_agent(cx);
        }
        cx.notify();
    }

    /// Feed an OSC 7501 program-status report (inline or out-of-band from the daemon).
    pub fn note_program_status(&mut self, status: ProgramStatus, cx: &mut Context<Self>) {
        if status
            .app
            .as_deref()
            .is_some_and(|app| app.eq_ignore_ascii_case("pi"))
            && self.agent.command().is_none()
        {
            self.agent.set_command(Some("pi".to_owned()));
        }
        if self.agent.note_program_status(status, self.looking_at) {
            self.emit_agent(cx);
        }
    }

    fn send_input(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if !bytes.is_empty() {
            // xterm's scrollOnUserInput: typing snaps the viewport to the prompt.
            if self.terminal.display_offset() > 0 {
                self.terminal.scroll_to_bottom();
                self.hovered_link = None;
            }
            cx.emit(TerminalViewEvent::Input(bytes));
        }
    }

    fn send_reply(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if !bytes.is_empty() {
            cx.emit(TerminalViewEvent::PtyReply(bytes));
        }
    }

    /// Whether the child program currently has DEC mode 2004 bracketed paste enabled.
    pub fn bracketed_paste(&self) -> bool {
        self.terminal.bracketed_paste()
    }

    /// Paste text (bracketed when the child enabled DEC 2004).
    pub fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let bytes = encode_paste(text, self.terminal.bracketed_paste());
        self.send_input(bytes, cx);
    }

    /// Paste dropped file paths as prompt-ready text (space separated, bare
    /// paths — the same format as clipboard file lists).
    pub fn paste_file_paths<S: AsRef<str>>(&mut self, paths: &[S], cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let text = paste::format_paste_paths(paths);
        if !text.is_empty() {
            self.paste_text(&text, cx);
        }
    }

    /// Read the OS clipboard (text, image, file list) and paste it.
    pub fn paste_from_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = paste::read_clipboard_for_paste() {
            self.paste_text(&text, cx);
            return;
        }
        if let Some(item) = cx.read_from_clipboard() {
            self.paste_clipboard_item(item, cx);
            return;
        }
        if let Some(text) = paste::read_clipboard_text() {
            self.paste_text(&text, cx);
        }
    }

    fn paste_clipboard_item(&mut self, item: ClipboardItem, cx: &mut Context<Self>) {
        for entry in item.entries() {
            if let ClipboardEntry::ExternalPaths(paths) = entry {
                if !paths.paths().is_empty() {
                    let list: Vec<String> = paths
                        .paths()
                        .iter()
                        .map(|path| path.to_string_lossy().into_owned())
                        .collect();
                    self.paste_text(&paste::format_paste_paths(&list), cx);
                    return;
                }
            }
        }
        for entry in item.entries() {
            if let ClipboardEntry::Image(image) = entry {
                if let Some(path) = paste::park_image_bytes(&image.bytes) {
                    self.paste_text(&path, cx);
                    return;
                }
            }
        }
        if let Some(text) = item.text() {
            self.paste_text(&text, cx);
        }
    }

    fn ensure_metrics(&mut self, window: &mut Window) {
        if self.metrics_measured {
            return;
        }
        let style = window.text_style();
        let run = TextRun {
            len: 1,
            font: font(self.font_family.clone()),
            color: style.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window.text_system().shape_line(
            SharedString::from("m"),
            self.font_size,
            &[run],
            None,
        );
        let width = line.width().as_f32();
        self.cell_width = px(if width > 0.5 {
            width
        } else {
            self.font_size.as_f32() * 0.6
        });
        let height = (line.ascent + line.descent).as_f32();
        self.line_height = px(if height > 1.0 {
            height
        } else {
            self.font_size.as_f32() * DEFAULT_LINE_HEIGHT_FACTOR
        });
        self.metrics_measured = true;
    }

    /// Called from `TerminalElement::prepaint`.
    pub(crate) fn prepare_frame(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_metrics(window);
        self.last_bounds = Some(bounds);
        let cols = ((bounds.size.width / self.cell_width).floor() as usize).max(1);
        let rows = ((bounds.size.height / self.line_height).floor() as usize).max(1);
        if cols != self.terminal.cols() || rows != self.terminal.rows() {
            self.terminal.resize(cols, rows);
            cx.emit(TerminalViewEvent::Resize { cols, rows });
        }
    }

    pub fn snapshot(&self) -> GridSnapshot {
        self.terminal.snapshot(&self.colors)
    }

    pub(crate) fn paint_metrics(&self) -> PaintMetrics {
        PaintMetrics {
            cell_width: self.cell_width,
            line_height: self.line_height,
            font_size: self.font_size,
            font_family: self.font_family.clone(),
            colors: self.colors,
        }
    }

    pub(crate) fn cursor_blink_visible(&self) -> bool {
        self.blink_on
    }

    pub(crate) fn scrollbar_geometry(&self) -> Option<ScrollbarGeometry> {
        let bounds = self.last_bounds?;
        scrollbar::scrollbar_geometry(
            bounds.size.width.as_f32() as f64,
            bounds.size.height.as_f32() as f64,
            self.terminal.rows(),
            self.terminal.history_size(),
            self.terminal.display_offset(),
        )
    }

    pub(crate) fn install_focus_hooks(&mut self) -> bool {
        if self.focus_hooks_installed {
            false
        } else {
            self.focus_hooks_installed = true;
            true
        }
    }

    /// Focus in/out (called by the window focus hooks or the shell). Reports
    /// DECSET 1004 focus events when the child asked for them.
    pub fn handle_focus_change(&mut self, focused: bool, cx: &mut Context<Self>) {
        self.focused = focused;
        if let Some(bytes) = encode_focus_report(focused, self.terminal.mouse_mode()) {
            self.send_input(bytes, cx);
        }
        cx.notify();
    }

    fn input_modes(&self) -> InputModes {
        let mut modes = InputModes::from_term_mode(self.terminal.mode());
        // Old term.ts: only agent tabs rewrite Shift+Enter to ESC+CR; plain
        // PowerShell/cmd bind Escape to RevertLine, which would wipe the prompt.
        modes.shift_enter_newline = self.agent.is_agent();
        modes
    }

    fn cell_at(&self, position: Point<Pixels>) -> Option<(usize, usize)> {
        let bounds = self.last_bounds?;
        let x = position.x - bounds.left();
        let y = position.y - bounds.top();
        if x.as_f32() < 0.0
            || y.as_f32() < 0.0
            || x >= bounds.size.width
            || y >= bounds.size.height
        {
            return None;
        }
        let col = ((x / self.cell_width).floor() as usize).min(self.terminal.cols() - 1);
        let row = ((y / self.line_height).floor() as usize).min(self.terminal.rows() - 1);
        Some((row, col))
    }

    fn cell_at_clamped(&self, position: Point<Pixels>) -> Option<(usize, usize)> {
        let bounds = self.last_bounds?;
        let x = position.x - bounds.left();
        let y = position.y - bounds.top();
        let col = ((x / self.cell_width).floor() as i64)
            .clamp(0, self.terminal.cols().saturating_sub(1) as i64) as usize;
        let row = ((y / self.line_height).floor() as i64)
            .clamp(0, self.terminal.rows().saturating_sub(1) as i64) as usize;
        Some((row, col))
    }

    /// Drag auto-scroll: pointer above the viewport scrolls up one line,
    /// below scrolls down one line (xterm drag selection behaviour).
    fn auto_scroll_for_drag(&mut self, position: Point<Pixels>) -> i32 {
        let Some(bounds) = self.last_bounds else {
            return 0;
        };
        let y = (position.y - bounds.top()).as_f32();
        let height = bounds.size.height.as_f32();
        if y < 0.0 {
            self.terminal.scroll(1);
            1
        } else if y > height {
            self.terminal.scroll(-1);
            -1
        } else {
            0
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        let key_lower = keystroke.key.to_ascii_lowercase();

        // Escape closes the hover panel (the key still reaches the program).
        if key_lower == "escape" && (self.link_panel.is_visible() || self.link_panel.is_waiting()) {
            self.link_panel.dismiss();
            self.reset_panel_state();
            cx.notify();
        }

        // Shift+PageUp/PageDown/Home/End scroll the scrollback (xterm default
        // keybindings); Ctrl+Home/End stay with the shell for line navigation.
        if modifiers.shift && !modifiers.control && !modifiers.alt {
            let scrolled = match key_lower.as_str() {
                "pageup" | "page_up" => {
                    self.terminal.scroll_page_up();
                    true
                }
                "pagedown" | "page_down" => {
                    self.terminal.scroll_page_down();
                    true
                }
                "home" => {
                    self.terminal.scroll_to_top();
                    true
                }
                "end" => {
                    self.terminal.scroll_to_bottom();
                    true
                }
                _ => false,
            };
            if scrolled {
                self.hovered_link = None;
                self.link_panel.dismiss();
                cx.notify();
                cx.stop_propagation();
                return;
            }
        }

        // Ctrl+C copies when something is selected; without a selection it
        // falls through to SIGINT. Ctrl+Shift+C always copies.
        if modifiers.control && !modifiers.alt && key_lower == "c" {
            let selection = self.terminal.selection_text().filter(|text| !text.is_empty());
            if modifiers.shift || selection.is_some() {
                if let Some(text) = selection {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                cx.stop_propagation();
                return;
            }
        }

        // Ctrl+V / Ctrl+Shift+V / Shift+Insert paste.
        if (modifiers.control && !modifiers.alt && key_lower == "v")
            || (modifiers.shift && !modifiers.control && !modifiers.alt && key_lower == "insert")
        {
            self.paste_from_clipboard(cx);
            cx.stop_propagation();
            return;
        }

        let modes = self.input_modes();
        if let Some((key, mods)) = keystroke_to_key(keystroke, event.prefer_character_input) {
            if let Some(bytes) = encode_key(key, mods, modes) {
                self.send_input(bytes, cx);
                cx.stop_propagation();
            }
        }
    }

    fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);

        // Right button: plain right-click pastes; Ctrl+right-click quotes the
        // selection into chat (old paste.ts contract).
        if event.button == MouseButton::Right {
            if self.link_panel.is_visible() && self.point_in_panel(event.position) {
                cx.stop_propagation();
                return;
            }
            if event.modifiers.control {
                if let Some(text) = self
                    .terminal
                    .selection_text()
                    .map(|t| t.trim().to_owned())
                    .filter(|t| !t.is_empty())
                {
                    cx.emit(TerminalPanelEvent::AddToChat { text });
                    cx.stop_propagation();
                    return;
                }
            }
            self.paste_from_clipboard(cx);
            cx.stop_propagation();
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }

        // Panel rows are clickable and sit above the grid.
        if self.link_panel.is_visible() && self.panel_click(event.position, cx) {
            cx.stop_propagation();
            return;
        }

        // Scrollbar gutter: jump button, page up/down, thumb drag/jump.
        if let (Some(host_point), Some(bounds)) = (self.host_point(event.position), self.last_bounds) {
            let _ = bounds;
            if host_point.x >= self
                .scrollbar_geometry()
                .map(|g| g.track_x - 2.0)
                .unwrap_or(f64::MAX)
            {
                if let Some(geometry) = self.scrollbar_geometry() {
                    if let Some(hit) = scrollbar::hit_test(
                        &geometry,
                        host_point.x,
                        host_point.y,
                        self.last_bounds
                            .map(|b| b.size.width.as_f32() as f64)
                            .unwrap_or(0.0),
                    ) {
                        match hit {
                            ScrollbarHit::JumpToBottom => self.terminal.scroll_to_bottom(),
                            ScrollbarHit::PageUp => self.terminal.scroll_page_up(),
                            ScrollbarHit::PageDown => self.terminal.scroll_page_down(),
                            ScrollbarHit::Thumb => {
                                self.scrollbar_dragging = true;
                                let offset = scrollbar::offset_for_track_y(
                                    &geometry,
                                    host_point.y,
                                    self.terminal.history_size(),
                                );
                                self.terminal.scroll_to_offset(offset);
                            }
                        }
                        self.hovered_link = None;
                        self.link_panel.dismiss();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                }
            }
        }

        let is_mac = cx.platform_info().is_mac();

        // Ctrl/Cmd+click opens directly (old `openFilePathDirect`): plain
        // modifier → first installed editor or OS default; Shift+Ctrl/Cmd+
        // click → OS default. Must run before mouse reporting so Ctrl+Click
        // works inside SGR-1006 apps (Claude Code / Pi / vim).
        if let Some(shift) = links::link_activation_shift(
            event.modifiers.control,
            event.modifiers.platform,
            event.modifiers.shift,
            is_mac,
        ) {
            if let Some(link) = self.link_at_position(event.position) {
                self.selecting = false;
                if let Some(hp) = self.host_point(event.position) {
                    self.link_panel.dismiss_at(hp);
                }
                self.reset_panel_state();
                self.hovered_link = None;
                cx.emit(TerminalViewEvent::OpenLink {
                    target: link.target,
                    shift,
                });
                cx.stop_propagation();
                return;
            }
        }

        // Mouse reporting: when the program asked for mouse events (and Shift
        // is not forcing a selection), forward the press instead of selecting.
        if self.terminal.reports_mouse() && !event.modifiers.shift {
            if let Some((row, col)) = self.cell_at_clamped(event.position) {
                let mods = KeyModifiers {
                    shift: event.modifiers.shift,
                    control: event.modifiers.control,
                    alt: event.modifiers.alt,
                    meta: event.modifiers.platform,
                };
                if let Some(bytes) = encode_mouse_event(
                    MouseEventKind::Press,
                    Some(ReportButton::Left),
                    col,
                    row,
                    mods,
                    self.terminal.mouse_mode(),
                ) {
                    self.mouse_reporting_down = Some(event.button);
                    self.send_input(bytes, cx);
                    cx.stop_propagation();
                    return;
                }
            }
        }

        self.link_panel.dismiss();
        self.reset_panel_state();

        if let Some((row, col)) = self.cell_at(event.position) {
            if event.click_count >= 3 {
                self.terminal.select_line(row);
            } else if event.click_count == 2 {
                self.terminal.select_word(row, col);
            } else if event.modifiers.shift && self.terminal.has_selection() {
                self.terminal.extend_selection(row, col);
            } else {
                self.terminal.start_selection(row, col);
            }
            self.selecting = true;
            cx.notify();
        }
    }

    fn handle_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scrollbar_dragging && event.pressed_button == Some(MouseButton::Left) {
            if let (Some(host_point), Some(geometry)) =
                (self.host_point(event.position), self.scrollbar_geometry())
            {
                let offset = scrollbar::offset_for_track_y(
                    &geometry,
                    host_point.y,
                    self.terminal.history_size(),
                );
                self.terminal.scroll_to_offset(offset);
                cx.notify();
            }
            return;
        }

        if self.selecting && event.pressed_button == Some(MouseButton::Left) {
            let scrolled = self.auto_scroll_for_drag(event.position);
            if scrolled != 0 {
                if let Some((row, col)) = self.cell_at_clamped(event.position) {
                    self.terminal.update_selection(row, col);
                    cx.notify();
                }
                return;
            }
            if let Some((row, col)) = self.cell_at(event.position) {
                self.terminal.update_selection(row, col);
                cx.notify();
            }
            return;
        }

        // Mouse reporting: drag/motion events go to the program.
        if self.terminal.reports_mouse() && !event.modifiers.shift {
            if let Some((row, col)) = self.cell_at_clamped(event.position) {
                let mods = KeyModifiers {
                    shift: event.modifiers.shift,
                    control: event.modifiers.control,
                    alt: event.modifiers.alt,
                    meta: event.modifiers.platform,
                };
                let mode = self.terminal.mouse_mode();
                let kind = match event.pressed_button {
                    Some(MouseButton::Left) => Some(MouseEventKind::Drag),
                    Some(_) => None,
                    None if mode.motion => Some(MouseEventKind::Move),
                    None => None,
                };
                if let Some(kind) = kind {
                    let button = match event.pressed_button {
                        Some(MouseButton::Left) => Some(ReportButton::Left),
                        Some(MouseButton::Right) => Some(ReportButton::Right),
                        Some(MouseButton::Middle) => Some(ReportButton::Middle),
                        _ => None,
                    };
                    if let Some(bytes) =
                        encode_mouse_event(kind, button, col, row, mods, mode)
                    {
                        self.send_input(bytes, cx);
                        return;
                    }
                }
            }
        }

        if event.pressed_button.is_none() {
            // Panel hover: entering the panel (or its flyout) cancels its
            // grace timer; hovering a submenu row opens the second level and
            // moving onto another main row closes it (old `onRowEnter`).
            if self.link_panel.is_visible() {
                if let (Some(hp), Some(geo)) =
                    (self.host_point(event.position), self.panel_geometry())
                {
                    let over_submenu = geo
                        .submenu
                        .is_some_and(|(_, srect)| srect.contains(hp.x, hp.y));
                    if over_submenu || geo.rect.contains(hp.x, hp.y) {
                        self.link_panel.panel_enter();
                        if over_submenu {
                            if let Some((parent, srect)) = geo.submenu {
                                let rows = &geo.content.rows[parent].submenu;
                                let next = link_panel::panel_row_index(
                                    hp,
                                    srect,
                                    link_panel::SUBMENU_PAD,
                                    link_panel::PANEL_ROW_H,
                                    rows.len(),
                                );
                                if next != self.panel_submenu_hover {
                                    self.panel_submenu_hover = next;
                                    cx.notify();
                                }
                            }
                        } else {
                            let row = link_panel::panel_row_index(
                                hp,
                                geo.rect,
                                link_panel::panel_rows_top(&geo.content),
                                link_panel::PANEL_ROW_H,
                                geo.content.rows.len(),
                            );
                            let mut changed = false;
                            if row != self.panel_hover_row {
                                self.panel_hover_row = row;
                                let opens_submenu = row.is_some_and(|index| {
                                    geo.content
                                        .rows
                                        .get(index)
                                        .is_some_and(|r| !r.submenu.is_empty())
                                });
                                self.panel_submenu_row = if opens_submenu { row } else { None };
                                changed = true;
                            }
                            if row.is_none() && self.panel_submenu_row.is_some() {
                                self.panel_submenu_row = None;
                                changed = true;
                            }
                            if self.panel_submenu_hover.take().is_some() {
                                changed = true;
                            }
                            if changed {
                                cx.notify();
                            }
                        }
                        return;
                    } else if self.link_panel.over_panel() {
                        self.reset_panel_hover();
                        let now = now_ms();
                        if let Some(deadline) = self.link_panel.panel_leave(now) {
                            self.schedule_panel_tick(deadline.saturating_sub(now), cx);
                        }
                        cx.notify();
                    }
                }
            }
            self.update_hover(event.position, cx);
        }
    }

    fn release_mouse_report(&mut self, event_position: Point<Pixels>, mods: gpui::Modifiers, cx: &mut Context<Self>) {
        let Some(button) = self.mouse_reporting_down.take() else {
            return;
        };
        if let Some((row, col)) = self.cell_at_clamped(event_position) {
            let report_button = match button {
                MouseButton::Left => Some(ReportButton::Left),
                MouseButton::Right => Some(ReportButton::Right),
                MouseButton::Middle => Some(ReportButton::Middle),
                _ => None,
            };
            let mods = KeyModifiers {
                shift: mods.shift,
                control: mods.control,
                alt: mods.alt,
                meta: mods.platform,
            };
            if let Some(bytes) = encode_mouse_event(
                MouseEventKind::Release,
                report_button,
                col,
                row,
                mods,
                self.terminal.mouse_mode(),
            ) {
                self.send_input(bytes, cx);
            }
        }
    }

    fn handle_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.scrollbar_dragging = false;
        if self.mouse_reporting_down.is_some() {
            self.release_mouse_report(event.position, event.modifiers, cx);
            cx.stop_propagation();
            return;
        }
        if self.selecting {
            self.selecting = false;
            cx.notify();
        }
    }

    fn handle_mouse_exit(
        &mut self,
        _event: &MouseExitEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selecting {
            return;
        }
        if self.hovered_link.take().is_some() {
            cx.notify();
        }
        let now = now_ms();
        if let Some(deadline) = self.link_panel.leave(now) {
            self.reset_panel_hover();
            self.schedule_panel_tick(deadline.saturating_sub(now), cx);
            cx.notify();
        }
    }

    fn handle_scroll(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delta_lines = match event.delta {
            ScrollDelta::Lines(delta) => delta.y,
            ScrollDelta::Pixels(delta) => delta.y / self.line_height,
        };
        if delta_lines == 0.0 {
            return;
        }
        let lines = if delta_lines > 0.0 {
            delta_lines.ceil() as i32
        } else {
            delta_lines.floor() as i32
        };

        // Anything that scrolls dismisses the hover panel.
        if self.link_panel.is_visible() || self.link_panel.is_waiting() {
            self.link_panel.dismiss();
            self.reset_panel_state();
            cx.notify();
        }

        // A program that enabled mouse reporting receives the wheel. Shift
        // overrides reporting and scrolls the scrollback (xterm behaviour).
        if self.terminal.reports_mouse() && !event.modifiers.shift {
            let mode = self.terminal.mouse_mode();
            if let Some((row, col)) = self.cell_at_clamped(event.position) {
                let mods = KeyModifiers {
                    shift: event.modifiers.shift,
                    control: event.modifiers.control,
                    alt: event.modifiers.alt,
                    meta: event.modifiers.platform,
                };
                let button = if lines > 0 {
                    ReportButton::WheelUp
                } else {
                    ReportButton::WheelDown
                };
                let count = lines.unsigned_abs().clamp(1, 10);
                for _ in 0..count {
                    if let Some(bytes) = encode_mouse_event(
                        MouseEventKind::Press,
                        Some(button),
                        col,
                        row,
                        mods,
                        mode,
                    ) {
                        self.send_input(bytes, cx);
                    }
                }
                return;
            }
        }

        if self.terminal.is_alt_screen() {
            // Alternate-screen apps own their scrolling: forward the wheel as
            // arrow keys (DECCKM-aware).
            let modes = self.input_modes();
            let count = lines.unsigned_abs().min(10) as usize;
            let bytes = crate::input::encode_alternate_scroll(lines > 0, count, modes);
            if !bytes.is_empty() {
                self.send_input(bytes, cx);
            }
        } else {
            self.terminal.scroll(lines);
            self.hovered_link = None;
            cx.notify();
        }
    }
}


impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity().clone();
        // Inset the terminal grid by `theme.metrics.terminal_pad` (12px, matching
        // 0.9.9 `.terminal-wrap { padding: var(--terminal-pad); }`) while keeping
        // focus/pointer listeners on the outer canvas so clicks in the margin
        // still focus the terminal and `TerminalElement::prepaint` measures cols
        // and rows against the exact padded inner bounds.
        let pad = px(self.colors.theme.metrics.terminal_pad);
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(self.colors.background().to_hsla())
            .p(pad)
            .track_focus(&self.focus_handle)
            .cursor(if self.hovered_link.is_some() {
                CursorStyle::PointingHand
            } else {
                CursorStyle::IBeam
            })
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::handle_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::handle_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::handle_mouse_up))
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_mouse_exit(cx.listener(Self::handle_mouse_exit))
            .on_scroll(cx.listener(Self::handle_scroll))
            .child(
                div()
                    .flex_1()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .child(TerminalElement::new(entity)),
            )
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _range: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.composition
            .is_active()
            .then(|| 0..self.composition.utf16_len())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.composition.clear();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let committed = self.composition.take_commit(text);
        if !committed.is_empty() {
            self.send_input(committed.into_bytes(), cx);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composition.update(
            new_text,
            new_selected_range.map(|range| (range.start, range.end)),
        );
        cx.notify();
    }

    /// Anchor the Windows IME candidate window to pi's visible inverse-video
    /// cursor when pi full-screen modes are active, else to the real cursor.
    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (row, col) = self.ime_anchor_cell();
        let width = self.cell_width.max(px(1.0));
        let height = self.line_height.max(px(1.0));
        let origin = point(
            element_bounds.left() + width * col,
            element_bounds.top() + height * row,
        );
        Some(Bounds::new(origin, size(width, height)))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }

    fn paste(&mut self, item: ClipboardItem, _window: &mut Window, cx: &mut Context<Self>) {
        self.paste_clipboard_item(item, cx);
    }
}

impl TerminalView {
    /// Cell the IME anchor points at: pi's drawn block cursor when pi is in
    /// the alternate screen (old `piImeAnchor`), otherwise the real cursor.
    pub(crate) fn ime_anchor_cell(&self) -> (usize, usize) {
        if self.agent.command() == Some("pi") && self.terminal.is_alt_screen() {
            let snapshot = self.snapshot();
            if let Some(cell) = pi_ime_anchor(&snapshot) {
                return cell;
            }
        }
        self.terminal.cursor_cell().unwrap_or((0, 0))
    }
}
