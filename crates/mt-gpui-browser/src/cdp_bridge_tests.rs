//! Headless unit tests for the in-process WebView2 CDP agent bridge:
//! URL/host/method/path security policies, Bot gating, Bearer 401 auth,
//! incremental `effects` calculation, concurrency 429 backpressure,
//! response size bounds, and closed-window graceful degradation.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use image::{ImageFormat, Rgba, RgbaImage};
use mt_host::host_spi::HttpExtension;
use mt_host::lock::LockOrRecover;
use mt_host::loopback_http::Request;
use serde_json::{json, Value};

use crate::cdp_policy::BrowserCdpPolicy;
use crate::cdp_protocol::{
    ActionEffects, BrowserLogsSnapshot, BrowserStatusSnapshot, CdpTransport, ConsoleLogRecord,
    EffectsCursor, HttpErrorRecord, MAX_QUEUED_COMMANDS,
};
use crate::cdp_service::BrowserCdpService;
use crate::http_bridge::BrowserHttpExtension;
use crate::model::{BrowserState, BrowserTheme, ConsoleLevel};

fn temp_test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "mt-browser-cdp-{tag}-{}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn tiny_png_base64() -> String {
    let img = RgbaImage::from_pixel(4, 3, Rgba([10, 20, 30, 255]));
    let mut buf = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, ImageFormat::Png)
        .unwrap();
    base64::engine::general_purpose::STANDARD.encode(buf.into_inner())
}

struct MockInner {
    open: bool,
    webview_ready: bool,
    state: BrowserState,
    cdp_calls: Vec<(String, String)>,
    next_eval_result: Option<Result<String, String>>,
    next_screenshot_result: Option<Result<String, String>>,
    emit_on_next_action: Option<(Option<String>, Option<(u16, String)>)>,
    slow_barrier: Option<Arc<Barrier>>,
}

struct MockCdpTransport {
    inner: Mutex<MockInner>,
}

impl MockCdpTransport {
    fn new(open: bool, url: Option<&str>) -> Arc<Self> {
        let mut state = BrowserState::new(BrowserTheme::Dark);
        if let Some(u) = url {
            let _ = state.navigate_input(u);
            state.record_observed_url(u);
            state.set_loading(false);
            state.mark_navigation_dispatched();
            state.set_title("Local Dev App");
        }
        Arc::new(Self {
            inner: Mutex::new(MockInner {
                open,
                webview_ready: open && url.is_some(),
                state,
                cdp_calls: Vec::new(),
                next_eval_result: None,
                next_screenshot_result: None,
                emit_on_next_action: None,
                slow_barrier: None,
            }),
        })
    }

    fn set_next_eval(&self, res: Result<String, String>) {
        self.inner.lock_or_recover().next_eval_result = Some(res);
    }

    fn set_next_screenshot(&self, res: Result<String, String>) {
        self.inner.lock_or_recover().next_screenshot_result = Some(res);
    }

    fn queue_action_errors(&self, console_err: Option<&str>, http_err: Option<(u16, &str)>) {
        self.inner.lock_or_recover().emit_on_next_action = Some((
            console_err.map(ToString::to_string),
            http_err.map(|(s, u)| (s, u.to_string())),
        ));
    }

    fn set_url_directly(&self, raw: &str) {
        let mut guard = self.inner.lock_or_recover();
        guard.open = true;
        guard.webview_ready = true;
        guard.state.record_observed_url(raw);
        guard.state.set_loading(false);
        guard.state.mark_navigation_dispatched();
    }

    fn push_existing_errors(&self) {
        let mut guard = self.inner.lock_or_recover();
        guard.state.push_console(ConsoleLevel::Log, "boot ok".into(), None, None);
        guard.state.push_console(ConsoleLevel::Error, "old console error".into(), None, None);
        guard.state.push_http_error(
            "http://localhost:3000/old-404".into(),
            404,
            "Not Found".into(),
            Some("XHR".into()),
            None,
        );
    }
}

impl CdpTransport for MockCdpTransport {
    fn status(&self) -> BrowserStatusSnapshot {
        let guard = self.inner.lock_or_recover();
        if !guard.open {
            return BrowserStatusSnapshot::default();
        }
        BrowserStatusSnapshot {
            open: true,
            webview_ready: guard.webview_ready,
            url: guard.state.committed_url().map(ToString::to_string),
            committed_url: guard.state.committed_url().map(ToString::to_string),
            navigation_dispatched: guard.state.navigation_dispatched(),
            title: guard.state.title().to_string(),
            loading: guard.state.is_loading(),
            fallback: None,
            unread_errors: guard.state.unread_errors(),
            console_error_count: guard.state.total_errors(),
            http_error_count: guard.state.http_errors().len(),
        }
    }

    fn open_or_navigate(
        &self,
        url: Option<&str>,
        _wait_ms: u64,
        _timeout: Duration,
    ) -> Result<BrowserStatusSnapshot, String> {
        let mut guard = self.inner.lock_or_recover();
        guard.open = true;
        if let Some(u) = url {
            guard.state.record_observed_url(u);
            guard.state.set_title("Loaded Page");
            guard.state.set_loading(false);
            guard.state.mark_navigation_dispatched();
            guard.webview_ready = true;
        }
        if let Some((console_err, http_err)) = guard.emit_on_next_action.take() {
            if let Some(msg) = console_err {
                guard.state.push_console(ConsoleLevel::Error, msg, Some("app.js".into()), Some(14));
            }
            if let Some((status, err_url)) = http_err {
                guard.state.push_http_error(
                    err_url,
                    status,
                    "Internal Server Error".into(),
                    Some("Fetch".into()),
                    None,
                );
            }
        }
        Ok(BrowserStatusSnapshot {
            open: true,
            webview_ready: guard.webview_ready,
            url: guard.state.committed_url().map(ToString::to_string),
            committed_url: guard.state.committed_url().map(ToString::to_string),
            navigation_dispatched: guard.state.navigation_dispatched(),
            title: guard.state.title().to_string(),
            loading: false,
            fallback: None,
            unread_errors: guard.state.unread_errors(),
            console_error_count: guard.state.total_errors(),
            http_error_count: guard.state.http_errors().len(),
        })
    }

    fn call_cdp(&self, method: &str, params_json: &str, _timeout: Duration) -> Result<String, String> {
        let barrier = self.inner.lock_or_recover().slow_barrier.clone();
        if let Some(b) = barrier {
            b.wait();
        }
        let mut guard = self.inner.lock_or_recover();
        guard.cdp_calls.push((method.to_string(), params_json.to_string()));
        if let Some((console_err, http_err)) = guard.emit_on_next_action.take() {
            if let Some(msg) = console_err {
                guard.state.push_console(ConsoleLevel::Error, msg, Some("click.js".into()), Some(9));
            }
            if let Some((status, err_url)) = http_err {
                guard.state.push_http_error(
                    err_url,
                    status,
                    "Server Error".into(),
                    Some("XHR".into()),
                    None,
                );
            }
        }
        if method == "Page.captureScreenshot" {
            return guard
                .next_screenshot_result
                .take()
                .unwrap_or_else(|| Ok(json!({ "data": tiny_png_base64() }).to_string()));
        }
        guard.next_eval_result.take().unwrap_or_else(|| {
            Ok(json!({
                "result": {
                    "type": "object",
                    "value": { "ok": true, "selector": "#btn", "tag": "button", "text": "Save" }
                }
            })
            .to_string())
        })
    }

    fn recent_logs(&self, limit: usize, errors_only: bool) -> BrowserLogsSnapshot {
        let guard = self.inner.lock_or_recover();
        if !guard.open {
            return BrowserLogsSnapshot::default();
        }
        let console = guard
            .state
            .console_entries()
            .iter()
            .rev()
            .filter(|e| !errors_only || e.level.is_error())
            .take(limit)
            .map(ConsoleLogRecord::from_entry)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let http_errors = guard
            .state
            .http_errors()
            .iter()
            .rev()
            .take(limit)
            .map(HttpErrorRecord::from_entry)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        BrowserLogsSnapshot {
            open: true,
            url: guard.state.current_url().map(ToString::to_string),
            console,
            http_errors,
        }
    }

    fn effects_cursor(&self) -> EffectsCursor {
        let guard = self.inner.lock_or_recover();
        EffectsCursor {
            last_console_id: guard.state.last_console_id(),
            last_http_error_id: guard.state.last_http_error_id(),
        }
    }

    fn collect_effects(
        &self,
        cursor: EffectsCursor,
        _settle_ms: u64,
        _timeout: Duration,
    ) -> ActionEffects {
        let guard = self.inner.lock_or_recover();
        let console_delta = guard.state.console_errors_since(cursor.last_console_id);
        let http_delta = guard.state.http_errors_since(cursor.last_http_error_id);
        ActionEffects::from_delta(
            guard.state.current_url().map(ToString::to_string),
            guard.state.title().to_string(),
            guard.state.is_loading(),
            &console_delta,
            &http_delta,
        )
    }
}


fn registered_user_headers(label: &str) -> HashMap<String, String> {
    let sid = format!("{label}-{}", mt_host::mint_uuid_v4());
    mt_host::host_spi::record_non_bot_session_identity(&sid);
    let mut h = HashMap::new();
    h.insert("x-mt-session-id".to_string(), sid);
    h
}

#[test]
fn closed_window_degrades_gracefully_without_opening_window() {
    let dir = temp_test_dir("closed");
    let transport = MockCdpTransport::new(false, None);
    let svc = Arc::new(BrowserCdpService::new(
        transport.clone(),
        BrowserCdpPolicy::default(),
        dir.clone(),
    ));
    let ext = BrowserHttpExtension::new(svc);
    let headers = registered_user_headers("closed-user");

    let (status, body) = ext
        .dispatch_http("GET", "/v1/browser/status", "", &headers, &[])
        .unwrap();
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["open"], false);
    assert_eq!(v["policy"]["localhostOnly"], true);

    let (status, body) = ext
        .dispatch_http("GET", "/v1/browser/snapshot", "", &headers, &[])
        .unwrap();
    assert_eq!(status, 409);
    assert!(body.contains("not open"));

    let (status, body) = ext
        .dispatch_http("GET", "/v1/browser/console", "", &headers, &[])
        .unwrap();
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["open"], false);
    assert_eq!(v["console"].as_array().unwrap().len(), 0);
    assert!(!transport.status().open);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn write_actions_return_incremental_effects_and_external_pages_are_blocked() {
    let dir = temp_test_dir("effects");
    let transport = MockCdpTransport::new(true, Some("http://localhost:3000"));
    transport.push_existing_errors();
    let svc = Arc::new(BrowserCdpService::new(
        transport.clone(),
        BrowserCdpPolicy::default(),
        dir.clone(),
    ));
    let ext = BrowserHttpExtension::new(svc);
    let headers = registered_user_headers("effects-user");

    // Queue one new console error + one HTTP 500 during click.
    transport.queue_action_errors(
        Some("TypeError: cannot read foo"),
        Some((500, "http://localhost:3000/api/submit")),
    );
    let (status, body) = ext
        .dispatch_http("POST", "/v1/browser/click", "", &headers, br#"{"selector":"@e1"}"#)
        .unwrap();
    assert_eq!(status, 200, "click body: {body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["effects"]["consoleErrorCount"], 1);
    assert_eq!(v["effects"]["httpErrorCount"], 1);
    assert_eq!(
        v["effects"]["consoleErrors"][0]["text"],
        "TypeError: cannot read foo"
    );
    assert_eq!(v["effects"]["httpErrors"][0]["status"], 500);

    // Subsequent action with no new errors reports empty incremental effects.
    let (status, body) = ext
        .dispatch_http("POST", "/v1/browser/type", "", &headers, br#"{"selector":"input[name=q]","text":"hello"}"#)
        .unwrap();
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["effects"]["consoleErrorCount"], 0);
    assert_eq!(v["effects"]["httpErrorCount"], 0);

    // Console endpoint with errorsOnly=1 filters out non-error log entries.
    let (status, body) = ext
        .dispatch_http("GET", "/v1/browser/console", "errorsOnly=1&limit=10", &headers, &[])
        .unwrap();
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    let entries = v["console"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|e| e["level"] == "err"));

    // Screenshot saves a real PNG inside the controlled directory.
    let (status, body) = ext
        .dispatch_http("POST", "/v1/browser/screenshot", "", &headers, b"{}")
        .unwrap();
    assert_eq!(status, 200, "screenshot body: {body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let saved_path = PathBuf::from(v["path"].as_str().unwrap());
    assert!(saved_path.is_file());
    assert_eq!(v["width"], 4);
    assert_eq!(v["height"], 3);

    // Corrupt screenshot payload returns 502 cleanly.
    transport.set_next_screenshot(Ok(r#"{"data":"bm90LWEtcG5n"}"#.to_string()));
    let (status, _) = ext
        .dispatch_http("POST", "/v1/browser/screenshot", "", &headers, b"{}")
        .unwrap();
    assert_eq!(status, 502);

    // If user manually navigates browser to an external site, CDP actions must fail-closed with 403!
    transport.set_url_directly("https://example.com/private");
    let (status, body) = ext
        .dispatch_http("GET", "/v1/browser/snapshot", "", &headers, &[])
        .unwrap();
    assert_eq!(status, 403, "expected 403 on external page: {body}");
    assert!(body.contains("example.com"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn http_bridge_enforces_bearer_401_bot_403_size_caps_and_429_backpressure() {
    let dir = temp_test_dir("guards");
    let transport = MockCdpTransport::new(true, Some("http://localhost:5173"));
    let svc = Arc::new(
        BrowserCdpService::new(transport.clone(), BrowserCdpPolicy::default(), dir.clone())
            .with_max_response_bytes(600),
    );
    let ext = BrowserHttpExtension::new(svc);

    // 1. Bearer token verification (same path OrchestrationService::dispatch_request runs first).
    let no_auth = Request::new("GET", "/v1/browser/status", HashMap::new(), Vec::new());
    assert_eq!(no_auth.verify_bearer_token("secret-tok").unwrap_err().status, 401);
    let mut bad_headers = HashMap::new();
    bad_headers.insert("authorization".into(), "Bearer wrong-tok".into());
    let bad_auth = Request::new("GET", "/v1/browser/status", bad_headers, Vec::new());
    assert_eq!(bad_auth.verify_bearer_token("secret-tok").unwrap_err().status, 401);

    // 2. Non-browser routes return None so other HttpExtensions handle them.
    assert!(ext
        .dispatch_http("GET", "/v1/bots/list", "", &HashMap::new(), &[])
        .is_none());

    // 3. Bot sessions are denied with 403 by default.
    let mut bot_headers = HashMap::new();
    bot_headers.insert("x-mt-bot-id".into(), "bot_1".into());
    let (status, body) = ext
        .dispatch_http("GET", "/v1/browser/status", "", &bot_headers, &[])
        .unwrap();
    assert_eq!(status, 403);
    assert!(body.contains("Bot"));

    // 4. Oversized responses (both ok and error branches) trigger 413 cap cleanly, while bounded errors keep 400.
    let ok_user = registered_user_headers("size-user");
    let big_str = "x".repeat(2000);
    transport.set_next_eval(Ok(json!({ "result": { "type": "string", "value": big_str } }).to_string()));
    let (status, body) = ext.dispatch_http("POST", "/v1/browser/eval", "", &ok_user, br#"{"expression":"'x'.repeat(2000)"}"#).unwrap();
    assert_eq!(status, 413);
    assert!(body.contains("exceeded maximum size limit"));

    transport.set_next_eval(Ok(json!({ "result": { "type": "object", "value": { "ok": false, "error": "missing" } } }).to_string()));
    let (status, _) = ext.dispatch_http("POST", "/v1/browser/click", "", &ok_user, br##"{"selector":"#gone"}"##).unwrap();
    assert_eq!(status, 400);
    transport.set_next_eval(Ok(json!({ "result": { "type": "object", "value": { "ok": false, "error": big_str } } }).to_string()));
    let (status, _) = ext.dispatch_http("POST", "/v1/browser/click", "", &ok_user, br##"{"selector":"#gone"}"##).unwrap();
    assert_eq!(status, 413);
    transport.set_next_eval(Ok(json!({ "result": { "type": "object", "value": { "ok": false, "error": big_str } } }).to_string()));
    let (status, _) = ext.dispatch_http("POST", "/v1/browser/type", "", &ok_user, br##"{"selector":"#gone","text":"a"}"##).unwrap();
    assert_eq!(status, 413);
    transport.set_next_eval(Ok(json!({ "exceptionDetails": { "text": big_str } }).to_string()));
    let (status, _) = ext.dispatch_http("POST", "/v1/browser/eval", "", &ok_user, br#"{"expression":"boom()"}"#).unwrap();
    assert_eq!(status, 413);
    // 5. Wrong HTTP method -> 405, unknown route -> 404.
    let (status, _) = ext
        .dispatch_http("DELETE", "/v1/browser/status", "", &HashMap::new(), &[])
        .unwrap();
    assert_eq!(status, 405);
    let (status, _) = ext
        .dispatch_http("GET", "/v1/browser/nope", "", &HashMap::new(), &[])
        .unwrap();
    assert_eq!(status, 404);

    // 6. Backpressure returns 429 once MAX_QUEUED_COMMANDS are in flight.
    let barrier = Arc::new(Barrier::new(2));
    transport.inner.lock_or_recover().slow_barrier = Some(barrier.clone());
    let svc2 = Arc::new(BrowserCdpService::new(
        transport.clone(),
        BrowserCdpPolicy::default(),
        dir.clone(),
    ));
    let mut handles = Vec::new();
    for _ in 0..MAX_QUEUED_COMMANDS {
        let s = svc2.clone();
        handles.push(std::thread::spawn(move || {
            s.handle_snapshot(crate::cdp_protocol::SnapshotRequest::default())
        }));
    }
    // Wait until all MAX_QUEUED_COMMANDS threads have acquired queue permits.
    std::thread::sleep(Duration::from_millis(60));
    let (overflow_status, overflow_body) =
        svc2.handle_snapshot(crate::cdp_protocol::SnapshotRequest::default());
    assert_eq!(overflow_status, 429, "expected 429 overflow: {overflow_body}");

    // Release blocked threads cleanly.
    transport.inner.lock_or_recover().slow_barrier = None;
    barrier.wait();
    for h in handles {
        let _ = h.join();
    }

    let _ = std::fs::remove_dir_all(&dir);
}

