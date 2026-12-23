//! `mtvisual` custom protocol handler with a wry IPC shim.
//!
//! Serving, validation, size limits, CSP, and the iframe bridge all come from
//! `mt-core::chat_visuals::handle_protocol_request_in`; this module only adds a
//! `<script>` ahead of the injected bridge that routes the bridge's
//! `window.parent.postMessage` payloads to `window.ipc.postMessage` in the
//! top-level preview WebView (where `window.parent === window`) and exposes
//! `window.__mtSetTheme(theme, vars)` for host `evaluate_script` theme pushes.
//!
//! CSP is deliberately left untouched (`connect-src 'none'`, `frame-src
//! 'none'`, CDN allowlist only).

use std::borrow::Cow;
use std::path::Path;

use http::{header, Request, Response, StatusCode};
use mt_core::chat_visuals::{handle_protocol_request_in as serve_visual, visuals_root};

use crate::model::sanitize_token;

/// Marker of the host IPC shim script injected into visual HTML.
pub const IPC_SHIM_MARKER: &str = "<script data-mt-visual-ipc-bridge>";
const CORE_BRIDGE_MARKER: &str = "<script data-mt-visual-bridge>";

const IPC_SHIM_TEMPLATE: &str = r#"<script data-mt-visual-ipc-bridge>
(function () {
  'use strict';
  var TOKEN = "__MT_VISUAL_TOKEN__";
  function hostPost(payload) {
    try {
      if (window.ipc && typeof window.ipc.postMessage === 'function') {
        window.ipc.postMessage(JSON.stringify(payload));
        return true;
      }
    } catch (_) {}
    return false;
  }
  // mt-core's bridge posts via window.parent.postMessage. In the top-level
  // preview window window.parent === window, so route object payloads to wry
  // IPC instead of looping back into this same window.
  var nativePostMessage = typeof window.postMessage === 'function'
    ? window.postMessage.bind(window)
    : null;
  window.postMessage = function (payload, targetOrigin) {
    if (payload && typeof payload === 'object' && hostPost(payload)) return;
    if (nativePostMessage) nativePostMessage(payload, targetOrigin || '*');
  };
  function applyTheme(theme, vars) {
    var next = theme === 'light' ? 'light' : 'dark';
    try {
      window.dispatchEvent(new MessageEvent('message', {
        data: {
          type: 'mt-visual-theme',
          token: TOKEN,
          theme: next,
          vars: vars && typeof vars === 'object' ? vars : {}
        }
      }));
    } catch (_) {}
  }
  window.__mtSetTheme = function (theme, vars) {
    applyTheme(theme, vars);
  };
  window.addEventListener('load', function () {
    try {
      var root = document.documentElement;
      hostPost({
        type: 'mt-visual-ready',
        token: TOKEN,
        height: root ? Math.ceil(root.scrollHeight || 0) : 0
      });
    } catch (_) {}
  });
})();
</script>
"#;

/// Serve a request on the `mtvisual` protocol using the app's visuals root.
pub fn handle_protocol_request(request: Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    handle_protocol_request_in(&visuals_root(), request)
}

/// Serve a request on the `mtvisual` protocol from an explicit visuals root.
///
/// Delegates to `mt-core::chat_visuals` for all security-relevant decisions
/// (method check, path/scope/filename validation, 512 KiB cap, canonicalized
/// path containment, CSP/no-store headers) and only rewrites the HTML body of
/// successful responses to add the wry IPC shim.
pub fn handle_protocol_request_in(
    root: &Path,
    request: Request<Vec<u8>>,
) -> Response<Cow<'static, [u8]>> {
    let token = request
        .uri()
        .query()
        .map(query_token)
        .unwrap_or_default();
    let response = serve_visual(root, request);
    let (parts, body) = response.into_parts();
    let is_html = parts.status == StatusCode::OK
        && parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.to_ascii_lowercase().starts_with("text/html"))
            .unwrap_or(false);
    let body = if is_html {
        let html = String::from_utf8_lossy(&body);
        inject_ipc_bridge(&html, &token).into_bytes()
    } else {
        body
    };
    Response::from_parts(parts, Cow::Owned(body))
}

fn query_token(query: &str) -> String {
    for pair in query.split('&') {
        if let Some((key, value)) = pair.split_once('=') {
            if key == "token" {
                return sanitize_token(value);
            }
        }
    }
    String::new()
}

/// Render the standalone host IPC shim with a sanitized token embedded.
pub fn ipc_shim_html(token: &str) -> String {
    let token = sanitize_token(token);
    IPC_SHIM_TEMPLATE.replace("__MT_VISUAL_TOKEN__", &token)
}

/// Insert the IPC shim immediately before mt-core's injected bridge script so
/// it runs first and hooks `window.postMessage` before the bridge attaches its
/// height/error listeners.
pub fn inject_ipc_bridge(injected_html: &str, token: &str) -> String {
    let shim = ipc_shim_html(token);
    match injected_html.find(CORE_BRIDGE_MARKER) {
        Some(index) => {
            let mut out = String::with_capacity(injected_html.len() + shim.len());
            out.push_str(&injected_html[..index]);
            out.push_str(&shim);
            out.push_str(&injected_html[index..]);
            out
        }
        None => {
            // Defensive: a future mt-core bridge without the marker still gets
            // the shim (prepended so it executes before page scripts).
            let mut out = String::with_capacity(injected_html.len() + shim.len());
            out.push_str(&shim);
            out.push_str(injected_html);
            out
        }
    }
}

/// True only for URLs on the app's isolated `mtvisual` origin.
///
/// Used as wry's navigation guard so a visual cannot navigate the preview
/// window to an arbitrary origin or local file.
pub fn is_allowed_visual_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://mtvisual.localhost/v/")
        || lower.starts_with("mtvisual://localhost/v/")
}
