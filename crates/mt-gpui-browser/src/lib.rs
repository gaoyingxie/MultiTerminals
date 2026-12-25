//! Standalone single-instance local WebView2 browser window for MultiTerminals.
//!
//! ## Architecture
//!
//! - [`policy`] enforces a strict `http://` / `https://` URL scheme whitelist.
//! - [`model`] is a pure, GPU-free state machine covering URL normalization,
//!   back/forward history, bounded console log capture (200 entries + unread
//!   error counter), theme mirroring, and fallback/recovery state.
//! - [`open_or_focus`] / [`close`] / [`is_open`] / [`sync_theme`] manage one
//!   on-demand top-level GPUI window backed by an isolated WebView2 profile
//!   under `mt_host::paths::browser_profile_dir()`.

pub mod capture;
pub mod cdp;
pub mod cdp_policy;
pub mod cdp_protocol;
pub mod cdp_scripts;
pub mod cdp_service;
pub mod design_mode;
pub mod gpui_transport;
pub mod bridge_server;
pub mod host_proxy;
pub mod http_bridge;
pub mod model;
pub mod policy;

mod design_mode_script;
mod host;
mod panels;
mod toolbar;
mod view;
mod view_design;
#[cfg(target_os = "windows")]
mod webview_win;

#[cfg(test)]
mod cdp_bridge_tests;
#[cfg(test)]
mod browser_security_tests;

pub use capture::{
    build_cdp_capture_params, compute_cdp_clip, compute_proportional_pixel_crop,
    crop_fullpage_png_proportional, decode_cdp_screenshot_png, validate_and_cap_png, CdpClip,
};
pub use cdp::{
    parse_cdp_console_event, parse_cdp_exception_event, parse_cdp_network_loading_failed,
    parse_cdp_network_response_error, ParsedHttpError,
};
pub use cdp_policy::{
    resolve_screenshot_path, validate_cdp_method, validate_cdp_url, BrowserCdpPolicy,
    CdpPolicyError,
};
pub use cdp_protocol::{
    ActionEffects, BrowserLogsSnapshot, BrowserStatusSnapshot, CdpTransport, ConsoleLogRecord,
    EffectsCursor, HttpErrorRecord,
};
pub use cdp_service::{BridgeError, BrowserCdpService};
pub use design_mode::{
    build_attachment_name, build_disable_script, build_enable_script,
    build_set_overlay_visible_script, constant_time_eq, format_element_markdown,
    generate_design_nonce, parse_design_ipc_message, BrowserElementPick, DesignFeedback,
    DesignIpcError, DesignIpcMessage, ElementRect, PickCallback, PickedElement, ReactDebugSource,
    DESIGN_NONCE_BYTES, DESIGN_NONCE_HEX_LEN, MAX_IPC_PAYLOAD_BYTES,
};
pub use gpui_transport::{execute_sta_task, GpuiBrowserTask, GpuiCdpTransport, StaSubmitFn};
pub use bridge_server::{
    start_browser_bridge_server, BrowserBridgeDiscovery, BrowserBridgeServerHandle,
    BRIDGE_DISCOVERY_FILE,
};
pub use host::{
    close, is_open, notify_pick_feedback, open_or_focus, set_element_pick_handler, sync_theme,
};
pub use host_proxy::{install_browser_host_proxy, BrowserHostProxyExtension};
pub use http_bridge::BrowserHttpExtension;
pub use model::{
    normalize_user_url, BrowserFallback, BrowserState, BrowserTheme, ConsoleEntry, ConsoleLevel,
    HttpErrorEntry, DEFAULT_TITLE, MAX_CONSOLE_ENTRIES, MAX_CONSOLE_TEXT_CHARS, MAX_HTTP_ERRORS,
};
pub use policy::{is_allowed_navigation_url, validate_url, UrlPolicyError};
pub use view::BrowserView;
