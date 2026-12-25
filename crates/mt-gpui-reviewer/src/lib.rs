//! Standalone single-instance Presentation Reviewer window for MultiTerminals.
//!
//! ## Architecture
//!
//! - [`model`] is a pure, GPU-free state machine covering `--orca-*` theme
//!   mapping, 16-byte cryptographic tokens, 8 MiB token-checked IPC parsing,
//!   JS script escaping, and single-instance open/replace decisions.
//! - [`protocol`] decompresses the embedded gzipped editor bundle
//!   (`editor/index.html.gz`) once into a `OnceLock` and serves `/editor`
//!   (strict offline CSP, initial theme `<style>`, boot token) and `/doc`
//!   (in-memory presentation bytes) over the `mtpptx` custom protocol.
//! - [`watcher`] validates presentation files on disk (extension allowlist,
//!   64 MiB cap, ZIP magic) and supports debounced reload polling.
//! - [`host`] / [`view`] manage one reusable GPUI top-level window with a slim
//!   native top toolbar strictly above the WebView2 HWND, event-driven `flume`
//!   IPC dispatch, and a native error card when WebView2 is unavailable.
//!
//! ## Provenance
//!
//! The embedded offline HTML/JS presentation editor under `editor/` is vendored
//! from `orca-pptx-reviewer` (MIT, commit `cf021ea`), built on
//! `@aiden0z/pptx-renderer` (Apache-2.0), JSZip, and ECharts. See
//! `editor/LICENSE` and `editor/THIRD_PARTY_NOTICES.txt`.
//!
//! ## Rebuilding the embedded editor bundle
//!
//! Node.js is build/test-time only; the shipping binary embeds `editor/index.html.gz`:
//!
//! ```sh
//! cd crates/mt-gpui-reviewer/editor
//! npm ci --ignore-scripts
//! npm run build
//! npm run test:unit
//! ```

pub mod host;
pub mod model;
pub mod protocol;
pub mod watcher;
mod view;

pub use host::{
    close, current_document_path, is_open, open_or_focus, set_close_docked_handler,
    set_dock_handler, set_host_handler, set_open_picker_handler, set_pop_out_handler, set_theme,
};
pub use model::{
    build_editor_url, document_changed_script, document_error_script, escape_js_json,
    generate_token, parse_ipc_message, resolve_script, verify_token, CloseDockedCallback,
    DocumentSnapshot, HostRequestHandler, HostRpcRequest, ModeSwitchCallback, OpenDecision,
    OpenPickerCallback, ParsedIpc, ReviewerMode, ReviewerState, ReviewerTheme, ALLOWED_RPC_METHODS,
    MAX_IPC_BYTES,
};
pub use protocol::{
    editor_html_template, handle_protocol_request, is_allowed_reviewer_url, ProtocolLiveState,
    SharedProtocolState, REVIEWER_CSP, REVIEWER_PROTOCOL_SCHEME,
};
pub use view::ReviewerView;
