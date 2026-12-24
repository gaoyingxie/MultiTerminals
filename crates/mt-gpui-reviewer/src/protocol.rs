//! `mtpptx` custom protocol handler serving the gzipped offline editor bundle
//! and the active presentation's bytes from memory.

use std::borrow::Cow;
use std::io::Read;
use std::sync::{Arc, Mutex, OnceLock};

use flate2::read::GzDecoder;
use http::{header, Method, Request, Response, StatusCode};
use mt_host::lock::LockOrRecover;
use serde_json::json;

use crate::model::{escape_js_json, verify_token, ReviewerTheme};

/// Custom URI scheme registered with `wry` (`http://mtpptx.localhost/...` on Windows).
pub const REVIEWER_PROTOCOL_SCHEME: &str = "mtpptx";

/// Strict Content-Security-Policy for the offline Presentation Reviewer frame.
///
/// Zero external origins, no frames, no workers, no `eval`/`new Function`.
/// `connect-src` allows only the reviewer origin so `mt-bridge.js` can `fetch('/doc?…')`.
pub const REVIEWER_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'self' http://mtpptx.localhost; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none'";

const HEAD_MARKER: &str = "<!--MT_REVIEWER_HEAD-->";
const EMBEDDED_EDITOR_GZ: &[u8] = include_bytes!("../editor/index.html.gz");

static EDITOR_HTML_CACHE: OnceLock<Result<String, String>> = OnceLock::new();

/// Decompress the embedded gzipped editor HTML once and cache it for the life of the process.
pub fn editor_html_template() -> Result<&'static str, String> {
    let cached = EDITOR_HTML_CACHE.get_or_init(|| {
        let mut decoder = GzDecoder::new(EMBEDDED_EDITOR_GZ);
        let mut html = String::new();
        decoder
            .read_to_string(&mut html)
            .map_err(|err| format!("failed to decompress embedded reviewer HTML: {err}"))?;
        Ok(html)
    });
    match cached {
        Ok(html) => Ok(html.as_str()),
        Err(err) => Err(err.clone()),
    }
}

/// Shared live state read by the `mtpptx` custom protocol callback off the UI thread.
#[derive(Debug, Clone)]
pub struct ProtocolLiveState {
    pub token: String,
    pub theme: ReviewerTheme,
    pub version: u64,
    pub bytes: Arc<[u8]>,
}

/// Handle shared between [`crate::view::ReviewerView`] and the `wry` protocol handler.
#[derive(Debug, Clone)]
pub struct SharedProtocolState {
    inner: Arc<Mutex<ProtocolLiveState>>,
}

impl SharedProtocolState {
    pub fn new(token: String, theme: ReviewerTheme, version: u64, bytes: Arc<[u8]>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ProtocolLiveState {
                token,
                theme,
                version,
                bytes,
            })),
        }
    }

    pub fn update_document(&self, token: String, theme: ReviewerTheme, version: u64, bytes: Arc<[u8]>) {
        let mut guard = self.inner.lock_or_recover();
        guard.token = token;
        guard.theme = theme;
        guard.version = version;
        guard.bytes = bytes;
    }

    pub fn update_bytes(&self, version: u64, bytes: Arc<[u8]>) {
        let mut guard = self.inner.lock_or_recover();
        guard.version = version;
        guard.bytes = bytes;
    }

    pub fn update_theme(&self, theme: ReviewerTheme) {
        self.inner.lock_or_recover().theme = theme;
    }

    pub fn snapshot(&self) -> ProtocolLiveState {
        self.inner.lock_or_recover().clone()
    }
}

/// Serve one `mtpptx` protocol request (`/editor` or `/doc`).
pub fn handle_protocol_request(
    state: &SharedProtocolState,
    request: Request<Vec<u8>>,
) -> Response<Cow<'static, [u8]>> {
    if request.method() != Method::GET {
        return text_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }

    let uri = request.uri();
    let path = uri.path();
    let query = uri.query().unwrap_or("");
    let req_token = query_param(query, "token").unwrap_or_default();
    let live = state.snapshot();

    match path {
        "/editor" => {
            if !verify_token(&req_token, &live.token) {
                return text_response(StatusCode::FORBIDDEN, "invalid reviewer token");
            }
            let template = match editor_html_template() {
                Ok(html) => html,
                Err(err) => return text_response(StatusCode::INTERNAL_SERVER_ERROR, &err),
            };
            let theme = match query_param(query, "theme").as_deref() {
                Some("light") => ReviewerTheme::Light,
                Some("dark") => ReviewerTheme::Dark,
                _ => live.theme,
            };
            let html = inject_head(template, &live.token, live.version, theme);
            build_response(
                StatusCode::OK,
                "text/html; charset=utf-8",
                Some(REVIEWER_CSP),
                html.into_bytes(),
            )
        }
        "/doc" => {
            if !verify_token(&req_token, &live.token) {
                return text_response(StatusCode::FORBIDDEN, "invalid reviewer token");
            }
            build_response(
                StatusCode::OK,
                "application/octet-stream",
                None,
                live.bytes.to_vec(),
            )
        }
        _ => text_response(StatusCode::NOT_FOUND, "not found"),
    }
}

/// Navigation guard: allow only the reviewer's own `/editor` URL on `mtpptx.localhost`.
pub fn is_allowed_reviewer_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://mtpptx.localhost/editor?")
        || lower.starts_with("mtpptx://localhost/editor?")
        || lower == "http://mtpptx.localhost/editor"
        || lower == "mtpptx://localhost/editor"
}

fn inject_head(template: &str, token: &str, version: u64, theme: ReviewerTheme) -> String {
    let style = theme.initial_style_block();
    let boot = escape_js_json(&json!({
        "token": token,
        "version": version
    }));
    let head_snippet = format!(
        "{style}\n<script data-mt-reviewer-init>window.__MT_REVIEWER_BOOT__={boot};</script>"
    );
    if let Some(pos) = template.find(HEAD_MARKER) {
        let mut out = String::with_capacity(template.len() + head_snippet.len());
        out.push_str(&template[..pos]);
        out.push_str(&head_snippet);
        out.push_str(&template[pos + HEAD_MARKER.len()..]);
        out
    } else {
        format!("{head_snippet}\n{template}")
    }
}

fn query_param(query: &str, wanted: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == wanted {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn build_response(
    status: StatusCode,
    content_type: &str,
    csp: Option<&str>,
    body: Vec<u8>,
) -> Response<Cow<'static, [u8]>> {
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Content-Type-Options", "nosniff");
    if let Some(policy) = csp {
        builder = builder.header("Content-Security-Policy", policy);
    }
    builder
        .body(Cow::Owned(body))
        .unwrap_or_else(|_| text_response(StatusCode::INTERNAL_SERVER_ERROR, "response build error"))
}

fn text_response(status: StatusCode, message: &str) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .body(Cow::Owned(message.as_bytes().to_vec()))
        .unwrap_or_else(|_| Response::new(Cow::Borrowed(b"error".as_slice())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state() -> SharedProtocolState {
        SharedProtocolState::new(
            "0123456789abcdef0123456789abcdef".into(),
            ReviewerTheme::Dark,
            3,
            Arc::from(b"PK\x03\x04pptx-bytes".as_slice()),
        )
    }

    #[test]
    fn decompresses_embedded_editor_html_and_serves_with_csp_and_theme() {
        let html = editor_html_template().expect("embedded html decompresses");
        assert!(html.contains("Presentation Reviewer"));
        assert!(html.contains(HEAD_MARKER));

        let state = test_state();
        let req = Request::builder()
            .method(Method::GET)
            .uri("http://mtpptx.localhost/editor?token=0123456789abcdef0123456789abcdef&theme=dark&v=3")
            .body(Vec::new())
            .expect("req");
        let res = handle_protocol_request(&state, req);
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers()
                .get("Content-Security-Policy")
                .and_then(|v| v.to_str().ok()),
            Some(REVIEWER_CSP)
        );
        assert_eq!(
            res.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let body = String::from_utf8_lossy(res.body());
        assert!(body.contains("data-mt-reviewer-theme"));
        assert!(body.contains("--orca-background:#18191c"));
        assert!(body.contains("__MT_REVIEWER_BOOT__"));
        assert!(body.contains("\"version\":3"));
    }

    #[test]
    fn doc_route_serves_bytes_with_valid_token_and_rejects_bad_token_or_path() {
        let state = test_state();

        let ok_req = Request::builder()
            .method(Method::GET)
            .uri("http://mtpptx.localhost/doc?token=0123456789abcdef0123456789abcdef&v=3")
            .body(Vec::new())
            .expect("req");
        let ok_res = handle_protocol_request(&state, ok_req);
        assert_eq!(ok_res.status(), StatusCode::OK);
        assert_eq!(ok_res.body().as_ref(), b"PK\x03\x04pptx-bytes");

        let bad_tok = Request::builder()
            .method(Method::GET)
            .uri("http://mtpptx.localhost/doc?token=wrong")
            .body(Vec::new())
            .expect("req");
        assert_eq!(
            handle_protocol_request(&state, bad_tok).status(),
            StatusCode::FORBIDDEN
        );

        let other = Request::builder()
            .method(Method::GET)
            .uri("http://mtpptx.localhost/etc/passwd?token=0123456789abcdef0123456789abcdef")
            .body(Vec::new())
            .expect("req");
        assert_eq!(
            handle_protocol_request(&state, other).status(),
            StatusCode::NOT_FOUND
        );

        let post = Request::builder()
            .method(Method::POST)
            .uri("http://mtpptx.localhost/editor?token=0123456789abcdef0123456789abcdef")
            .body(Vec::new())
            .expect("req");
        assert_eq!(
            handle_protocol_request(&state, post).status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }

    #[test]
    fn navigation_guard_allows_only_mtpptx_editor() {
        assert!(is_allowed_reviewer_url(
            "http://mtpptx.localhost/editor?token=abc&theme=dark&v=1"
        ));
        assert!(is_allowed_reviewer_url(
            "mtpptx://localhost/editor?token=abc"
        ));
        assert!(!is_allowed_reviewer_url("https://example.com/"));
        assert!(!is_allowed_reviewer_url(
            "http://mtpptx.localhost.evil.com/editor?token=abc"
        ));
        assert!(!is_allowed_reviewer_url("file:///C:/Windows/win.ini"));
    }
}
