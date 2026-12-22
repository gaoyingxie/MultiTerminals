//! GPU-free unit tests for the Plan B preview model and protocol shim.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use mt_core::chat_visuals::{MAX_VISUAL_BYTES, VISUAL_CSP};
use mt_gpui_chat_model::visual::parse_visual_directive_line;
use mt_gpui_visual::model::sanitize_token;
use mt_gpui_visual::protocol::{
    handle_protocol_request_in, inject_ipc_bridge, ipc_shim_html, is_allowed_visual_url,
    IPC_SHIM_MARKER,
};
use mt_gpui_visual::{
    build_preview_url, generate_token, parse_ipc_message, prepare_visual, theme_message,
    theme_message_json, theme_script, theme_vars, IpcEvent, PreviewContent, PreviewUpdateKind,
    VisualError, VisualPreviewRequest, VisualPreviewState, VisualTheme,
};
use mt_gpui_theme::{ColorScheme, GraphiteTheme};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(name: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-gpui-visual-test-{}-{}-{}",
            std::process::id(),
            name,
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp root");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, scope: &str, file: &str, html: &str) {
        let dir = self.0.join(scope);
        fs::create_dir_all(&dir).expect("create scope dir");
        fs::write(dir.join(file), html).expect("write visual html");
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const SAMPLE_HTML: &str =
    "<!doctype html><html><head><title>t</title></head><body><div id=\"c\"></div></body></html>";

#[test]
fn theme_strings_and_scheme_conversions() {
    assert_eq!(VisualTheme::Dark.as_str(), "dark");
    assert_eq!(VisualTheme::Light.as_str(), "light");
    assert!(VisualTheme::Dark.is_dark());
    assert!(!VisualTheme::Light.is_dark());
    assert_eq!(VisualTheme::Dark.toggled(), VisualTheme::Light);
    assert_eq!(VisualTheme::Light.toggled(), VisualTheme::Dark);
    assert_eq!(VisualTheme::from_css("LIGHT"), VisualTheme::Light);
    assert_eq!(VisualTheme::from_css("bogus"), VisualTheme::Dark);
    assert_eq!(VisualTheme::from(ColorScheme::Light), VisualTheme::Light);
    assert_eq!(ColorScheme::from(VisualTheme::Dark), ColorScheme::Dark);
}

#[test]
fn file_visual_prepares_modal_url_with_token() {
    let root = TempRoot::new("file-url");
    root.write("tab-1", "chart.html", SAMPLE_HTML);
    let request = VisualPreviewRequest::new("tab-1", "chart.html", "Latency");
    let prepared = prepare_visual(root.path(), &request, VisualTheme::Dark, "tok_abc-1")
        .expect("prepare file visual");
    assert_eq!(prepared.scope, "tab-1");
    assert_eq!(prepared.file, "chart.html");
    assert_eq!(prepared.title, "Latency");
    assert_eq!(
        prepared.base_url,
        "http://mtvisual.localhost/v/tab-1/chart.html"
    );
    assert_eq!(prepared.token, "tok_abc-1");
    assert_eq!(
        prepared.url,
        "http://mtvisual.localhost/v/tab-1/chart.html?theme=dark&token=tok_abc-1&mode=modal"
    );
    assert!(!prepared.inline);
}

#[test]
fn resolve_falls_back_to_another_scope_directory() {
    let root = TempRoot::new("fallback");
    root.write("conv-1", "x.html", SAMPLE_HTML);
    let request = VisualPreviewRequest::new("tab-9", "x.html", "");
    let prepared =
        prepare_visual(root.path(), &request, VisualTheme::Dark, "t1").expect("fallback resolve");
    assert_eq!(prepared.scope, "conv-1");
    assert_eq!(prepared.file, "x.html");
    assert_eq!(prepared.title, "x.html");
    assert_eq!(
        prepared.base_url,
        "http://mtvisual.localhost/v/conv-1/x.html"
    );
    assert_eq!(
        prepared.url,
        "http://mtvisual.localhost/v/conv-1/x.html?theme=dark&token=t1&mode=modal"
    );
}

#[test]
fn title_falls_back_to_filename_and_strips_control_chars() {
    let root = TempRoot::new("title");
    root.write("tab-1", "chart.html", SAMPLE_HTML);
    let request = VisualPreviewRequest::new("tab-1", "chart.html", " \n\t ");
    let prepared = prepare_visual(root.path(), &request, VisualTheme::Dark, "t1").unwrap();
    assert_eq!(prepared.title, "chart.html");

    let request = VisualPreviewRequest::new("tab-1", "chart.html", " A\nB\t ");
    let prepared = prepare_visual(root.path(), &request, VisualTheme::Dark, "t1").unwrap();
    assert_eq!(prepared.title, "AB");

    let inline = VisualPreviewRequest::inline(SAMPLE_HTML, "");
    let prepared = prepare_visual(root.path(), &inline, VisualTheme::Dark, "t1").unwrap();
    assert_eq!(prepared.title, "Visual preview");
}

#[test]
fn missing_file_is_a_structured_error() {
    let root = TempRoot::new("missing");
    let request = VisualPreviewRequest::new("tab-1", "nope.html", "Nope");
    let error = prepare_visual(root.path(), &request, VisualTheme::Dark, "t1").unwrap_err();
    assert_eq!(error, VisualError::MissingFile("nope.html".to_string()));
    assert_eq!(error.to_string(), "Visual file not found: nope.html");
}

#[test]
fn invalid_scope_or_filename_is_rejected() {
    let root = TempRoot::new("invalid");
    for (scope, file) in [
        ("../evil", "x.html"),
        ("tab 1", "x.html"),
        ("_inline", "../x.html"),
        ("tab-1", "x.svg"),
        ("tab-1", "X.HTML"),
        ("tab-1", ".hidden.html"),
    ] {
        let request = VisualPreviewRequest::new(scope, file, "bad");
        let error = prepare_visual(root.path(), &request, VisualTheme::Dark, "t1").unwrap_err();
        assert!(
            matches!(error, VisualError::InvalidReference(_)),
            "expected InvalidReference for {scope}/{file}, got {error:?}"
        );
    }
}

#[test]
fn inline_html_is_staged_content_addressed() {
    let root = TempRoot::new("inline");
    let html = "<html><body><p>inline chart</p></body></html>";
    let request = VisualPreviewRequest::inline(html, "Inline chart");
    let first = prepare_visual(root.path(), &request, VisualTheme::Dark, "t1").unwrap();
    let second = prepare_visual(root.path(), &request, VisualTheme::Light, "t2").unwrap();
    assert!(first.inline);
    assert!(second.inline);
    assert_eq!(first.scope, "_inline");
    assert_eq!(first.file, second.file);
    assert_eq!(first.file.len(), 16 + ".html".len());
    assert!(first
        .file
        .strip_suffix(".html")
        .unwrap()
        .chars()
        .all(|c| c.is_ascii_hexdigit()));
    assert_eq!(
        first.base_url,
        format!("http://mtvisual.localhost/v/_inline/{}", first.file)
    );
    assert_eq!(
        first.url,
        format!(
            "http://mtvisual.localhost/v/_inline/{}?theme=dark&token=t1&mode=modal",
            first.file
        )
    );
    assert_eq!(
        second.url,
        format!(
            "http://mtvisual.localhost/v/_inline/{}?theme=light&token=t2&mode=modal",
            first.file
        )
    );
    let staged = root.path().join("_inline").join(&first.file);
    assert_eq!(fs::read_to_string(staged).unwrap(), html);
}

#[test]
fn inline_html_empty_or_oversize_is_rejected() {
    let root = TempRoot::new("inline-errors");
    let empty = VisualPreviewRequest::inline("   \n", "empty");
    assert_eq!(
        prepare_visual(root.path(), &empty, VisualTheme::Dark, "t1").unwrap_err(),
        VisualError::EmptyInlineHtml
    );

    let huge = "x".repeat(MAX_VISUAL_BYTES as usize + 1);
    let request = VisualPreviewRequest::inline(huge, "huge");
    let error = prepare_visual(root.path(), &request, VisualTheme::Dark, "t1").unwrap_err();
    assert!(matches!(error, VisualError::InlineHtmlTooLarge { .. }));
    assert!(error.to_string().contains("512"));
}

#[test]
fn preview_url_appends_query_and_preserves_hash() {
    assert_eq!(
        build_preview_url(
            "http://mtvisual.localhost/v/s/f.html",
            VisualTheme::Light,
            "abc"
        ),
        "http://mtvisual.localhost/v/s/f.html?theme=light&token=abc&mode=modal"
    );
    assert_eq!(
        build_preview_url(
            "http://mtvisual.localhost/v/s/f.html?x=1#frag",
            VisualTheme::Dark,
            "abc"
        ),
        "http://mtvisual.localhost/v/s/f.html?x=1&theme=dark&token=abc&mode=modal#frag"
    );
    assert_eq!(
        build_preview_url(
            "http://mtvisual.localhost/v/s/f.html",
            VisualTheme::Dark,
            "bad token!\""
        ),
        "http://mtvisual.localhost/v/s/f.html?theme=dark&token=&mode=modal"
    );
    assert_eq!(sanitize_token("ok_1-2"), "ok_1-2");
    assert_eq!(sanitize_token("bad\"><script>"), "");
}

#[test]
fn token_generation_is_valid_and_unique() {
    let a = generate_token();
    let b = generate_token();
    assert_ne!(a, b);
    assert!(a.len() <= 64);
    assert_eq!(a.len(), 33);
    assert!(a.starts_with('v'));
    assert!(a
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'));
}

#[test]
fn theme_vars_match_graphite_tokens_and_count() {
    let dark = theme_vars(VisualTheme::Dark);
    let light = theme_vars(VisualTheme::Light);
    assert_eq!(dark.len(), 27);
    assert_eq!(light.len(), 27);
    let dark_map: std::collections::BTreeMap<_, _> = dark.iter().cloned().collect();
    let light_map: std::collections::BTreeMap<_, _> = light.iter().cloned().collect();
    assert_eq!(dark_map.get("--background").unwrap(), "#101114");
    assert_eq!(dark_map.get("--foreground").unwrap(), "#d6d6da");
    assert_eq!(dark_map.get("--primary").unwrap(), "#86a9ed");
    assert_eq!(dark_map.get("--chart-1").unwrap(), "#86a9ed");
    assert_eq!(dark_map.get("--chart-5").unwrap(), "#b993f2");
    assert_eq!(light_map.get("--background").unwrap(), "#f2f2f4");
    assert_eq!(light_map.get("--foreground").unwrap(), "#2e2e33");
    assert_eq!(light_map.get("--chart-3").unwrap(), "#8c5e0d");
    assert_eq!(light_map.get("--border").unwrap(), "#d8d8de");

    let graphite_dark = GraphiteTheme::dark();
    assert_eq!(
        dark_map.get("--background").unwrap(),
        &format!(
            "#{:02x}{:02x}{:02x}",
            graphite_dark.canvas.r, graphite_dark.canvas.g, graphite_dark.canvas.b
        )
    );
    assert_eq!(
        dark_map.get("--destructive").unwrap(),
        &format!(
            "#{:02x}{:02x}{:02x}",
            graphite_dark.danger.r, graphite_dark.danger.g, graphite_dark.danger.b
        )
    );
}

#[test]
fn theme_message_matches_bridge_contract_and_serializes() {
    let message = theme_message(VisualTheme::Light, "tok-1");
    assert_eq!(message["type"], "mt-visual-theme");
    assert_eq!(message["token"], "tok-1");
    assert_eq!(message["theme"], "light");
    assert_eq!(message["vars"]["--background"], "#f2f2f4");
    assert_eq!(message["vars"]["--foreground"], "#2e2e33");

    let json = theme_message_json(VisualTheme::Dark, "tok-1");
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["theme"], "dark");
    assert_eq!(parsed["vars"]["--background"], "#101114");

    let sanitized = theme_message(VisualTheme::Dark, "bad\"token");
    assert_eq!(sanitized["token"], "");
}

#[test]
fn theme_script_calls_set_theme_with_vars() {
    let light = theme_script(VisualTheme::Light);
    assert!(light.contains("window.__mtSetTheme('light'"));
    assert!(light.contains("#f2f2f4"));
    assert!(light.contains("\"--background\""));
    let dark = theme_script(VisualTheme::Dark);
    assert!(dark.contains("window.__mtSetTheme('dark'"));
    assert!(dark.contains("#101114"));
}

#[test]
fn request_from_directive_uses_directive_file_and_title() {
    let directive =
        parse_visual_directive_line("::visual{file=\"chart.html\" title=\"Latency\"}").unwrap();
    let request = VisualPreviewRequest::from_directive("tab-1", &directive, VisualTheme::Light);
    assert_eq!(request.scope, "tab-1");
    assert_eq!(request.file, "chart.html");
    assert_eq!(request.title, "Latency");
    assert_eq!(request.html, None);
    assert_eq!(request.theme, VisualTheme::Light);
}

#[test]
fn state_open_reuse_theme_and_replace_transitions() {
    let root = TempRoot::new("state-transitions");
    root.write("tab-1", "a.html", SAMPLE_HTML);
    root.write("tab-1", "b.html", SAMPLE_HTML);
    let mut state = VisualPreviewState::new();
    let a = VisualPreviewRequest::new("tab-1", "a.html", "A");
    let b = VisualPreviewRequest::new("tab-1", "b.html", "B");

    let first = state.open_or_update(&a, VisualTheme::Dark, "t1", root.path());
    assert_eq!(first.kind, PreviewUpdateKind::Opened);
    let doc = state.document().unwrap();
    assert_eq!(doc.generation, 1);
    assert_eq!(doc.token, "t1");
    assert!(state.title() == Some("A"));

    let reused = state.open_or_update(&a, VisualTheme::Dark, "t2", root.path());
    assert_eq!(reused.kind, PreviewUpdateKind::Reused);
    let doc = state.document().unwrap();
    assert_eq!(doc.token, "t1");
    assert_eq!(doc.generation, 1);
    assert_eq!(doc.url, first.content_url());

    let themed = state.open_or_update(&a, VisualTheme::Light, "t3", root.path());
    assert_eq!(themed.kind, PreviewUpdateKind::ThemeUpdated);
    let doc = state.document().unwrap();
    assert_eq!(doc.theme, VisualTheme::Light);
    assert_eq!(doc.token, "t1");
    assert_eq!(doc.generation, 1);

    let replaced = state.open_or_update(&b, VisualTheme::Light, "t4", root.path());
    assert_eq!(replaced.kind, PreviewUpdateKind::Replaced);
    let doc = state.document().unwrap();
    assert_eq!(doc.file, "b.html");
    assert_eq!(doc.token, "t4");
    assert_eq!(doc.generation, 2);
    assert!(doc.url.contains("/v/tab-1/b.html?theme=light&token=t4&mode=modal"));
}

trait ContentUrl {
    fn content_url(&self) -> String;
}

impl ContentUrl for mt_gpui_visual::PreviewUpdate {
    fn content_url(&self) -> String {
        match &self.content {
            PreviewContent::Document(doc) => doc.url.clone(),
            PreviewContent::Error(_) => panic!("expected document"),
        }
    }
}

#[test]
fn state_reload_rotates_token_and_generation() {
    let root = TempRoot::new("reload");
    root.write("tab-1", "a.html", SAMPLE_HTML);
    let mut state = VisualPreviewState::new();
    let a = VisualPreviewRequest::new("tab-1", "a.html", "A");
    state.open_or_update(&a, VisualTheme::Dark, "t1", root.path());
    let reloaded = state.reload("t2", root.path()).expect("reload update");
    assert_eq!(reloaded.kind, PreviewUpdateKind::Reloaded);
    let doc = state.document().unwrap();
    assert_eq!(doc.token, "t2");
    assert_eq!(doc.generation, 2);
    assert!(doc.url.contains("token=t2"));
    assert_eq!(state.error(), None);
}

#[test]
fn state_close_clears_and_reopen_starts_fresh() {
    let root = TempRoot::new("close");
    root.write("tab-1", "a.html", SAMPLE_HTML);
    let mut state = VisualPreviewState::new();
    let a = VisualPreviewRequest::new("tab-1", "a.html", "A");
    state.open_or_update(&a, VisualTheme::Dark, "t1", root.path());
    assert!(state.is_open());
    assert!(state.close());
    assert!(!state.close());
    assert!(!state.is_open());
    assert!(state.document().is_none());
    assert!(state.content().is_none());
    assert!(state.reload("t9", root.path()).is_none());

    let reopened = state.open_or_update(&a, VisualTheme::Dark, "t3", root.path());
    assert_eq!(reopened.kind, PreviewUpdateKind::Opened);
    assert_eq!(state.document().unwrap().generation, 2);
}

#[test]
fn state_error_replaces_document_and_recovers() {
    let root = TempRoot::new("error");
    root.write("tab-1", "a.html", SAMPLE_HTML);
    let mut state = VisualPreviewState::new();
    let good = VisualPreviewRequest::new("tab-1", "a.html", "A");
    let missing = VisualPreviewRequest::new("tab-1", "missing.html", "Missing");
    state.open_or_update(&good, VisualTheme::Dark, "t1", root.path());
    let failed = state.open_or_update(&missing, VisualTheme::Dark, "t2", root.path());
    assert_eq!(failed.kind, PreviewUpdateKind::Failed);
    assert!(state.document().is_none());
    let error = state.error().expect("error view");
    assert!(error.message.contains("Visual file not found: missing.html"));
    assert_eq!(error.title, "Missing");
    assert!(state.is_open());

    // Reload of an error state re-prepares the last request (file now exists).
    root.write("tab-1", "missing.html", SAMPLE_HTML);
    let reloaded = state.reload("t3", root.path()).expect("reload after error");
    assert_eq!(reloaded.kind, PreviewUpdateKind::Reloaded);
    assert!(state.document().is_some());
    assert!(state.error().is_none());
}

#[test]
fn state_set_theme_updates_content_and_reports_change_once() {
    let root = TempRoot::new("set-theme");
    root.write("tab-1", "a.html", SAMPLE_HTML);
    let mut state = VisualPreviewState::new();
    let a = VisualPreviewRequest::new("tab-1", "a.html", "A");
    state.open_or_update(&a, VisualTheme::Dark, "t1", root.path());
    assert!(state.set_theme(VisualTheme::Light));
    assert_eq!(state.document().unwrap().theme, VisualTheme::Light);
    assert_eq!(state.theme(), VisualTheme::Light);
    assert!(!state.set_theme(VisualTheme::Light));
    assert!(!state.set_theme(VisualTheme::Light));
}

#[test]
fn ipc_parser_accepts_valid_messages_and_ignores_bad_ones() {
    assert_eq!(
        parse_ipc_message(
            "{\"type\":\"mt-visual-ready\",\"token\":\"t1\",\"height\":390.5}",
            "t1"
        ),
        IpcEvent::Ready {
            height: Some(390.5)
        }
    );
    assert_eq!(
        parse_ipc_message("{\"type\":\"mt-visual-height\",\"token\":\"t1\",\"height\":420}", "t1"),
        IpcEvent::Height(420.0)
    );
    assert_eq!(
        parse_ipc_message(
            "{\"type\":\"mt-visual-error\",\"token\":\"t1\",\"message\":\"boom\"}",
            "t1"
        ),
        IpcEvent::RuntimeError("boom".to_string())
    );
    assert_eq!(
        parse_ipc_message("{\"type\":\"mt-visual-error\",\"token\":\"t1\"}", "t1"),
        IpcEvent::RuntimeError("Visual script error".to_string())
    );
    assert_eq!(
        parse_ipc_message("{\"type\":\"mt-visual-height\",\"token\":\"wrong\",\"height\":1}", "t1"),
        IpcEvent::Ignored
    );
    assert_eq!(
        parse_ipc_message("{\"type\":\"mt-visual-height\",\"token\":\"t1\",\"height\":-3}", "t1"),
        IpcEvent::Ignored
    );
    assert_eq!(parse_ipc_message("not json", "t1"), IpcEvent::Ignored);
    assert_eq!(
        parse_ipc_message("{\"type\":\"mt-visual-ready\",\"token\":\"t1\"}", ""),
        IpcEvent::Ignored
    );
    assert_eq!(
        parse_ipc_message("{\"type\":\"unknown\",\"token\":\"t1\"}", "t1"),
        IpcEvent::Ignored
    );
}

#[test]
fn protocol_serves_html_with_csp_core_bridge_and_ipc_shim() {
    let root = TempRoot::new("protocol");
    root.write("tab-1", "chart.html", SAMPLE_HTML);
    let request = http::Request::builder()
        .method("GET")
        .uri("http://mtvisual.localhost/v/tab-1/chart.html?theme=dark&token=tok_123&mode=modal")
        .body(Vec::new())
        .unwrap();
    let response = handle_protocol_request_in(root.path(), request);
    assert_eq!(response.status(), http::StatusCode::OK);
    let headers = response.headers();
    assert_eq!(
        headers
            .get("content-security-policy")
            .and_then(|value| value.to_str().ok()),
        Some(VISUAL_CSP)
    );
    assert_eq!(
        headers
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        headers
            .get("x-content-type-options")
            .and_then(|value| value.to_str().ok()),
        Some("nosniff")
    );
    let body = String::from_utf8(response.body().to_vec()).unwrap();
    assert!(body.contains("<script data-mt-visual-bridge>"));
    assert!(body.contains(IPC_SHIM_MARKER));
    assert!(body.contains("window.ipc.postMessage"));
    assert!(body.contains("window.__mtSetTheme"));
    assert!(body.contains("var TOKEN = \"tok_123\""));
    assert!(body.contains("mt-visual-theme"));
    let shim_at = body.find(IPC_SHIM_MARKER).unwrap();
    let core_at = body.find("<script data-mt-visual-bridge>").unwrap();
    assert!(shim_at < core_at, "IPC shim must run before mt-core bridge");
    let csp = headers
        .get("content-security-policy")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(csp.contains("connect-src 'none'"));
    assert!(csp.contains("frame-src 'none'"));
}

#[test]
fn protocol_rejects_bad_method_path_and_missing_file() {
    let root = TempRoot::new("protocol-errors");
    root.write("tab-1", "chart.html", SAMPLE_HTML);
    let cases = [
        ("POST", "http://mtvisual.localhost/v/tab-1/chart.html", http::StatusCode::METHOD_NOT_ALLOWED),
        ("GET", "http://mtvisual.localhost/other/tab-1/chart.html", http::StatusCode::BAD_REQUEST),
        ("GET", "http://mtvisual.localhost/v/tab-1/chart.js", http::StatusCode::BAD_REQUEST),
        ("GET", "http://mtvisual.localhost/v/tab-1/%2e%2e.html", http::StatusCode::BAD_REQUEST),
        ("GET", "http://mtvisual.localhost/v/bad.scope/chart.html", http::StatusCode::BAD_REQUEST),
        ("GET", "http://mtvisual.localhost/v/tab-1/missing.html", http::StatusCode::NOT_FOUND),
    ];
    for (method, uri, expected) in cases {
        let request = http::Request::builder()
            .method(method)
            .uri(uri)
            .body(Vec::new())
            .unwrap();
        let response = handle_protocol_request_in(root.path(), request);
        assert_eq!(response.status(), expected, "{method} {uri}");
        let body = String::from_utf8_lossy(&response.body()[..]).to_string();
        assert!(!body.contains("data-mt-visual-ipc-bridge"), "error response must not carry shim");
    }
}

#[test]
fn protocol_sanitizes_malicious_token_query() {
    let root = TempRoot::new("protocol-token");
    root.write("tab-1", "chart.html", SAMPLE_HTML);
    let request = http::Request::builder()
        .method("GET")
        .uri("http://mtvisual.localhost/v/tab-1/chart.html?theme=dark&token=bad%22%3E%3Cscript%3E&mode=modal")
        .body(Vec::new())
        .unwrap();
    let response = handle_protocol_request_in(root.path(), request);
    assert_eq!(response.status(), http::StatusCode::OK);
    let body = String::from_utf8(response.body().to_vec()).unwrap();
    assert!(body.contains("var TOKEN = \"\";"));
    assert!(!body.contains("bad%22"));
    assert!(!body.contains("bad\"><script>"));
}

#[test]
fn protocol_injection_without_core_marker_prepends_shim() {
    let html = "<html><head></head><body><p>hi</p></body></html>";
    let out = inject_ipc_bridge(html, "tok-1");
    assert!(out.starts_with(IPC_SHIM_MARKER));
    assert!(out.ends_with(html));
    assert!(out.contains("var TOKEN = \"tok-1\""));
    assert!(out == ipc_shim_html("tok-1") + html);
    let sanitized = ipc_shim_html("bad\"token");
    assert!(sanitized.contains("var TOKEN = \"\";"));
}

#[test]
fn allowed_navigation_is_limited_to_mtvisual_origin() {
    assert!(is_allowed_visual_url(
        "http://mtvisual.localhost/v/tab-1/chart.html?theme=dark"
    ));
    assert!(is_allowed_visual_url("mtvisual://localhost/v/tab-1/chart.html"));
    assert!(!is_allowed_visual_url("https://evil.example/"));
    assert!(!is_allowed_visual_url(
        "http://mtvisual.localhost.evil.example/v/tab-1/chart.html"
    ));
    assert!(!is_allowed_visual_url("http://mtvisual.localhost/path"));
    assert!(!is_allowed_visual_url("file:///C:/secret.html"));
    assert!(!is_allowed_visual_url("javascript:alert(1)"));
    assert!(!is_allowed_visual_url(""));
}
