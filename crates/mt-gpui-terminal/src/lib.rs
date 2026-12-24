//! MultiTerminals' GPUI terminal: VT emulation, colour mapping, key encoding and a
//! custom-painted terminal grid element.
//!
//! This crate has **zero Tauri dependencies**. The shell owns the PTY and feeds raw
//! bytes into [`Terminal`] / [`TerminalView`]; anything the terminal wants to send
//! back (key presses, IME commits, paste, DSR replies) is exposed as bytes or as a
//! [`TerminalViewEvent`].

pub mod agent_state;
pub mod colors;
pub mod element;
pub mod ime;
pub mod input;
pub mod link_panel;
pub mod links;
pub mod paste;
pub mod scrollbar;
pub mod terminal;
pub mod view;
pub use agent_state::{
    inferred_agent_command, is_pi_title, parse_program_status, program_status_busy,
    read_agent_title, useful_label, AgentStatusSnapshot, AgentStatusTracker, AgentTitleState,
    ProgramStatus, SessionNaming,
};
pub use colors::{CellColors, TermColors};
pub use element::TerminalElement;
pub use ime::{pi_ime_anchor, CompositionState};
pub use input::{
    encode_alternate_scroll, encode_focus_report, encode_key, encode_mouse_event, encode_paste,
    InputModes, Key, KeyModifiers, MouseButton, MouseEventKind, MouseMode,
};
pub use link_panel::{
    content_for_target, content_for_target_with, file_link_rows, file_link_rows_for,
    file_link_label, missing_file_link_rows, panel_row_index, panel_rows_top, panel_size,
    place_panel, place_submenu, preview_url, read_file_preview, submenu_size, url_link_rows,
    FilePreview, LinkOpenEditor, LinkPanelAction, LinkPanelContent, LinkPanelRow, LinkPanelState,
    ReviewerMenu,
    PanelPoint, PreviewError, PreviewLimits, PreviewLine, LINK_PANEL_DWELL_MS,
    LINK_PANEL_GRACE_MS, MISSING_FILE_HINT, PANEL_EDGE, PANEL_OFFSET, PANEL_ROW_H, SUBMENU_OVERLAP,
    SUBMENU_PAD,
};
pub use scrollbar::{scrollbar_geometry, ScrollbarGeometry, ScrollbarHit};
pub use terminal::{
    CellSnapshot, CursorShape, CursorSnapshot, GridSnapshot, Terminal, TerminalEvent,
    TerminalSize, DEFAULT_SCROLLBACK, MAX_SCROLLBACK,
};
pub use links::{
    is_link_activation, is_link_modifier, link_activation_shift, LineLink, LinkTarget, ParsedUrl,
    TerminalLink, ViewportRange,
};
pub use view::{
    TerminalAgentEvent, TerminalPanelEvent, TerminalView, TerminalViewEvent,
    CURSOR_BLINK_MS, DEFAULT_LINE_HEIGHT_FACTOR,
};
