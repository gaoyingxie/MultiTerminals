//! Plan B HTML visual preview window for the GPUI shell.
//!
//! v1 uses **Plan B**: the chat
//! expands the visual in a dedicated, single-instance modal preview window.
//! There is deliberately no inline WebView in scrolling lists.
//!
//! ## Design
//!
//! - [`VisualPreviewState`] is a pure, GPU-free state machine covering request
//!   validation, `mtvisual` URL construction, single-instance reuse/navigation,
//!   theme handshakes, error states and IPC parsing. All of it is unit-testable
//!   without a GPU.
//! - [`open_or_update`] / [`set_theme`] / [`reload`] / [`close`] manage one
//!   reusable GPUI window stored in the app's global state. Re-requesting a
//!   different visual navigates the existing `gpui-webview` in place (the
//!   WebView2 child process is reused); re-requesting the same visual just
//!   raises the window and updates its title/theme.
//! - HTML is served by the `mtvisual` custom protocol reusing
//!   `mt-core::chat_visuals` (path validation, 512 KiB cap, CSP with
//!   `connect-src 'none'` / `frame-src 'none'`). A small host IPC shim is
//!   injected before the mt-core bridge so `window.parent.postMessage` style
//!   payloads travel through `window.ipc.postMessage` on wry.
//!
//! ## Windows Z-order
//!
//! A WebView2 native child HWND always paints above GPUI content in the same
//! window. The preview window therefore reserves its entire toolbar above the
//! WebView's layout bounds and exposes no GPUI popovers/menus/dialogs that
//! would overlap the native child. Missing WebView2 runtime / build failures
//! fall back to a native GPUI error card (with Retry and Close) instead of
//! panicking. On window close the WebView entity is dropped before the parent
//! window is destroyed; a forced `process::exit` can still emit WebView2's
//! `Failed to unregister class Chrome_WidgetWin_0. Error = 1412` teardown
//! notice on stderr, which is harmless.

pub mod model;
pub mod protocol;
mod view;

pub use model::{
    build_preview_url, generate_token, parse_ipc_message, prepare_visual, theme_message,
    theme_message_json, theme_script, theme_vars, IpcEvent, PreparedVisual, PreviewContent,
    PreviewDocument, PreviewErrorView, PreviewUpdate, PreviewUpdateKind, VisualError,
    VisualPreviewRequest, VisualPreviewState, VisualTheme,
};
pub use view::{close, is_open, open_or_update, reload, set_theme, VisualPreviewView};
