//! Regression tests for D1–D5 and D8–D9 (bridge proxy, bot session trust,
//! committed-URL policy, address bar sync, keyboard shortcuts, console caps).
//! File name ends with `_tests.rs` so it runs only under `cargo test`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mt_host::fs_atomic::atomic_write;
use mt_host::host_spi::{self, HttpExtension};
use mt_host::lock::LockOrRecover;
use mt_host::loopback_http::Request;
use serde_json::{json, Value};

use crate::bridge_server::{
    bridge_discovery_path, read_bridge_discovery, start_browser_bridge_server, BrowserBridgeDiscovery,
    BRIDGE_DISCOVERY_FILE,
};
use crate::cdp::{parse_cdp_console_event, parse_cdp_exception_event};
use crate::cdp_policy::BrowserCdpPolicy;
use crate::cdp_protocol::{
    ActionEffects, BrowserLogsSnapshot, BrowserStatusSnapshot, CdpTransport, ConsoleLogRecord,
    EffectsCursor, NavigateRequest,
};
use crate::cdp_service::BrowserCdpService;
use crate::host_proxy::{process_exists, BrowserHostProxyExtension};
use crate::http_bridge::BrowserHttpExtension;
use crate::model::{
    classify_accelerator_key, modifier_bit_for_virtual_key, should_sync_address_bar_state,
    BrowserShortcut, BrowserState, BrowserTheme, ConsoleLevel, MAX_CONSOLE_TEXT_CHARS,
    TRUNCATED_SUFFIX,
};

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("mt-browser-d-sec-{tag}-{}-{nanos}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn new_user_session(label: &str) -> String {
    let sid = format!("{label}-{}", mt_host::mint_uuid_v4());
    host_spi::record_non_bot_session_identity(&sid);
    sid
}

fn session_headers(sid: &str) -> HashMap<String, String> {
    let mut h = HashMap::new();
    h.insert("x-mt-session-id".to_string(), sid.to_string());
    h
}

struct ScriptState {
    status: BrowserStatusSnapshot,
    open_nav_result: Option<Result<BrowserStatusSnapshot, String>>,
    on_cursor: Option<Arc<dyn Fn() + Send + Sync>>,
    cdp_calls: Vec<String>,
    recent_log_calls: Vec<(usize, bool)>,
    logs: Vec<ConsoleLogRecord>,
}

struct ScriptTransport {
    inner: Mutex<ScriptState>,
}

impl ScriptTransport {
    fn new(open: bool, committed_url: Option<&str>) -> Arc<Self> {
        let mut st = BrowserStatusSnapshot::default();
        st.open = open;
        st.webview_ready = open && committed_url.is_some();
        st.url = committed_url.map(ToString::to_string);
        st.committed_url = committed_url.map(ToString::to_string);
        st.navigation_dispatched = committed_url.is_some();
        Arc::new(Self {
            inner: Mutex::new(ScriptState {
                status: st,
                open_nav_result: None,
                on_cursor: None,
                cdp_calls: Vec::new(),
                recent_log_calls: Vec::new(),
                logs: Vec::new(),
            }),
        })
    }

    fn set_status(&self, f: impl FnOnce(&mut BrowserStatusSnapshot)) {
        f(&mut self.inner.lock_or_recover().status);
    }
}

impl CdpTransport for ScriptTransport {
    fn status(&self) -> BrowserStatusSnapshot {
        self.inner.lock_or_recover().status.clone()
    }

    fn open_or_navigate(
        &self,
        url: Option<&str>,
        _wait_ms: u64,
        _timeout: Duration,
    ) -> Result<BrowserStatusSnapshot, String> {
        let mut guard = self.inner.lock_or_recover();
        if let Some(res) = guard.open_nav_result.clone() {
            return res;
        }
        guard.status.open = true;
        if let Some(u) = url {
            guard.status.url = Some(u.to_string());
            guard.status.committed_url = Some(u.to_string());
            guard.status.loading = false;
            guard.status.webview_ready = true;
            guard.status.navigation_dispatched = true;
        }
        Ok(guard.status.clone())
    }

    fn call_cdp(&self, method: &str, params_json: &str, _timeout: Duration) -> Result<String, String> {
        let mut guard = self.inner.lock_or_recover();
        guard.cdp_calls.push(format!("{method}:{params_json}"));
        Ok(json!({
            "result": { "type": "object", "value": { "ok": true } }
        })
        .to_string())
    }

    fn recent_logs(&self, limit: usize, errors_only: bool) -> BrowserLogsSnapshot {
        let mut guard = self.inner.lock_or_recover();
        guard.recent_log_calls.push((limit, errors_only));
        BrowserLogsSnapshot {
            open: guard.status.open,
            url: guard.status.committed_url.clone(),
            console: guard.logs.iter().take(limit).cloned().collect(),
            http_errors: Vec::new(),
        }
    }

    fn effects_cursor(&self) -> EffectsCursor {
        let hook = self.inner.lock_or_recover().on_cursor.clone();
        if let Some(hook) = hook {
            hook();
        }
        EffectsCursor { last_console_id: 0, last_http_error_id: 0 }
    }

    fn collect_effects(
        &self,
        _cursor: EffectsCursor,
        _settle_ms: u64,
        _timeout: Duration,
    ) -> ActionEffects {
        ActionEffects {
            url: self.inner.lock_or_recover().status.committed_url.clone(),
            title: String::new(),
            loading: false,
            console_errors: Vec::new(),
            http_errors: Vec::new(),
            console_error_count: 0,
            http_error_count: 0,
            truncated: false,
        }
    }
}

fn make_service(transport: Arc<ScriptTransport>) -> Arc<BrowserCdpService> {
    Arc::new(BrowserCdpService::new(
        transport,
        BrowserCdpPolicy::default(),
        std::env::temp_dir(),
    ))
}

// ---------------------------------------------------------------------------
// D2: Bot-session gating via server-side session identity (not just headers).
// ---------------------------------------------------------------------------

#[test]
fn bot_session_and_bot_worker_denied_by_session_id_without_bot_headers() {
    let bot_sid = format!("bot-main-{}", mt_host::mint_uuid_v4());
    let bot_worker_sid = format!("bot-worker-{}", mt_host::mint_uuid_v4());
    let user_sid = new_user_session("human");
    let human_worker_sid = new_user_session("human-worker");

    host_spi::record_bot_session_identity(&bot_sid, Some("bot_secure_test"));
    host_spi::record_bot_worker_identity(&bot_worker_sid, Some("bot_secure_test"));

    let transport = ScriptTransport::new(true, Some("http://localhost:3000"));
    let ext = BrowserHttpExtension::new(make_service(transport.clone()));

    let bot_bodies = [
        ("POST", "/v1/browser/navigate", br##"{"url":"http://localhost:3000/x"}"##.as_slice()),
        ("POST", "/v1/browser/eval", br##"{"expression":"1+1"}"##.as_slice()),
        ("POST", "/v1/browser/click", br##"{"selector":"#b"}"##.as_slice()),
        ("POST", "/v1/browser/type", br##"{"selector":"#i","text":"hi"}"##.as_slice()),
        ("POST", "/v1/browser/screenshot", br##"{}"##.as_slice()),
        ("GET", "/v1/browser/snapshot", b"".as_slice()),
        ("GET", "/v1/browser/console", b"".as_slice()),
    ];

    for sid in [&bot_sid, &bot_worker_sid] {
        let headers = session_headers(sid); // NO x-mt-bot-id, NO x-mt-bot-session-id!
        assert!(host_spi::is_bot_or_inherited_session(sid));
        for (method, path, body) in &bot_bodies {
            let (status, resp) = ext.dispatch_http(method, path, "", &headers, body).unwrap();
            assert_eq!(status, 403, "expected 403 for bot session {sid} on {path}: {resp}");
            assert!(resp.contains("Bot"), "expected BotSessionDenied text, got: {resp}");
        }
        // Even status is denied when a bot session id is supplied.
        let (s, _) = ext.dispatch_http("GET", "/v1/browser/status", "", &headers, b"").unwrap();
        assert_eq!(s, 403);
    }

    // Stripping all identity headers must not silently allow high-risk operations.
    let empty = HashMap::new();
    for (method, path, body) in &bot_bodies {
        let (status, resp) = ext.dispatch_http(method, path, "", &empty, body).unwrap();
        assert_eq!(status, 403, "headerless request must be refused on {path}: {resp}");
    }

    // Forged, never-registered session id must not be accepted either.
    let forged = session_headers("made-up-session-0000");
    let (status, _) = ext
        .dispatch_http("POST", "/v1/browser/eval", "", &forged, br##"{"expression":"1"}"##)
        .unwrap();
    assert_eq!(status, 403);

    // Normal non-bot chat and worker sessions with x-mt-session-id are allowed.
    for sid in [&user_sid, &human_worker_sid] {
        let headers = session_headers(sid);
        let (status, resp) = ext
            .dispatch_http("POST", "/v1/browser/eval", "", &headers, br##"{"expression":"21*2"}"##)
            .unwrap();
        assert_eq!(status, 200, "expected 200 for non-bot session {sid}: {resp}");
    }

    // Status probing still works without identity headers.
    let (status, _) = ext.dispatch_http("GET", "/v1/browser/status", "", &empty, b"").unwrap();
    assert_eq!(status, 200);

    assert!(transport.inner.lock_or_recover().cdp_calls.len() >= 2);
}

#[test]
fn bot_policy_opt_in_allow_bot_sessions_still_respected() {
    let bot_sid = format!("bot-optin-{}", mt_host::mint_uuid_v4());
    host_spi::record_bot_session_identity(&bot_sid, Some("bot_optin"));
    let policy = BrowserCdpPolicy {
        allow_bot_sessions: true,
        ..BrowserCdpPolicy::default()
    };
    let transport = ScriptTransport::new(true, Some("http://localhost:3000"));
    let svc = Arc::new(BrowserCdpService::new(
        transport,
        policy,
        std::env::temp_dir(),
    ));
    let ext = BrowserHttpExtension::new(svc);
    let headers = session_headers(&bot_sid);
    let (status, _) = ext
        .dispatch_http("POST", "/v1/browser/eval", "", &headers, br##"{"expression":"1"}"##)
        .unwrap();
    assert_eq!(status, 200);
}

// ---------------------------------------------------------------------------
// D3: committed_url policy, loading rejection, console/status external privacy.
// ---------------------------------------------------------------------------

#[test]
fn committed_url_not_optimistic_target_governs_page_policy() {
    let sid = new_user_session("d3-policy");
    let headers = session_headers(&sid);
    let transport = ScriptTransport::new(true, Some("https://example.com/private"));
    transport.inner.lock_or_recover().status.title = "Secret External Title".to_string();
    let ext = BrowserHttpExtension::new(make_service(transport.clone()));

    // Optimistic input: user (or navigate_input) typed a localhost URL while old external
    // document is still committed/loading.
    transport.set_status(|s| {
        s.url = Some("http://localhost:3000".to_string());
        s.loading = true;
    });

    for (method, path, body) in [
        ("POST", "/v1/browser/eval", br##"{"expression":"document.cookie"}"##.as_slice()),
        ("POST", "/v1/browser/click", br##"{"selector":"#x"}"##.as_slice()),
        ("POST", "/v1/browser/type", br##"{"selector":"#x","text":"a"}"##.as_slice()),
        ("GET", "/v1/browser/snapshot", b"".as_slice()),
        ("POST", "/v1/browser/screenshot", b"{}".as_slice()),
    ] {
        let (status, resp) = ext.dispatch_http(method, path, "", &headers, body).unwrap();
        assert_eq!(status, 403, "external committed doc must be 403 on {path}, got: {resp}");
    }

    // Console and status must not leak external page logs / URL / title.
    let (status, resp) = ext.dispatch_http("GET", "/v1/browser/console", "", &headers, &[]).unwrap();
    assert_eq!(status, 403, "external console must be 403: {resp}");
    assert!(!resp.contains("/private"), "must not leak external URL path: {resp}");

    let (status, resp) = ext.dispatch_http("GET", "/v1/browser/status", "", &headers, &[]).unwrap();
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&resp).unwrap();
    assert_eq!(v["open"], true);
    assert_eq!(v["policyAllowed"], false);
    assert!(v["url"].is_null(), "external URL must not leak in status: {resp}");
    assert_eq!(v["title"], "");
    assert!(!resp.contains("example.com/private"), "must not leak full external URL: {resp}");
    assert!(!resp.contains("Secret External Title"));

    assert!(transport.inner.lock_or_recover().cdp_calls.is_empty(), "no CDP ran on external page");

    // Same-host localhost navigation mid-flight (loading == true): write actions -> 409.
    transport.set_status(|s| {
        s.committed_url = Some("http://localhost:3000/page-a".to_string());
        s.url = Some("http://localhost:3000/page-b".to_string());
        s.loading = true;
    });
    let (status, resp) = ext
        .dispatch_http("POST", "/v1/browser/eval", "", &headers, br##"{"expression":"1"}"##)
        .unwrap();
    assert_eq!(status, 409, "loading page must return 409: {resp}");

    // Loading finishes on allowed localhost page -> eval allowed.
    transport.set_status(|s| {
        s.committed_url = Some("http://localhost:3000/page-b".to_string());
        s.loading = false;
    });
    let (status, resp) = ext
        .dispatch_http("POST", "/v1/browser/eval", "", &headers, br##"{"expression":"1"}"##)
        .unwrap();
    assert_eq!(status, 200, "loaded localhost page must allow eval: {resp}");

    // Console allowed on localhost committed page.
    let (status, _) = ext.dispatch_http("GET", "/v1/browser/console", "", &headers, &[]).unwrap();
    assert_eq!(status, 200);
}

#[test]
fn eval_rechecks_page_policy_after_event_drain_cursor() {
    let sid = new_user_session("d3-recheck");
    let headers = session_headers(&sid);
    let transport = ScriptTransport::new(true, Some("http://localhost:3000"));
    let weak = Arc::downgrade(&transport);
    transport.inner.lock_or_recover().on_cursor = Some(Arc::new(move || {
        // Simulate page starting navigation to an external site during drain_events.
        if let Some(t) = weak.upgrade() {
            t.set_status(|s| {
                s.committed_url = Some("https://example.com/landing".to_string());
                s.url = Some("https://example.com/landing".to_string());
                s.loading = true;
            });
        }
    }));

    let ext = BrowserHttpExtension::new(make_service(transport.clone()));
    let (status, resp) = ext
        .dispatch_http("POST", "/v1/browser/eval", "", &headers, br##"{"expression":"alert(1)"}"##)
        .unwrap();
    assert_eq!(status, 403, "eval must be blocked if page navigated during cursor drain: {resp}");
    assert!(transport.inner.lock_or_recover().cdp_calls.is_empty(), "eval CDP must never execute");
}

// ---------------------------------------------------------------------------
// D8: navigate / open must never return ok:true when closed or timed out.
// ---------------------------------------------------------------------------

#[test]
fn navigate_and_open_fail_closed_when_window_closed_or_wait_timed_out() {
    let dir = temp_dir("d8-nav");
    let sid = new_user_session("d8-user");
    let headers = session_headers(&sid);
    let transport = ScriptTransport::new(false, None);
    let ext = BrowserHttpExtension::new(make_service(transport.clone()));

    // 1. Transport claims Ok(default snapshot with open=false) -> must be non-2xx ok:false.
    transport.inner.lock_or_recover().open_nav_result =
        Some(Ok(BrowserStatusSnapshot::default()));
    for path in ["/v1/browser/navigate", "/v1/browser/open"] {
        let body: &[u8] = if path.ends_with("navigate") {
            br##"{"url":"http://localhost:3000"}"##
        } else {
            br##"{"url":"http://localhost:3000"}"##
        };
        let (status, resp) = ext.dispatch_http("POST", path, "", &headers, body).unwrap();
        assert_ne!(status, 200, "open=false must not return HTTP 200 on {path}: {resp}");
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["ok"], false, "open=false must have ok:false on {path}: {resp}");
        assert!(v["error"].as_str().is_some());
    }

    // 2. Transport returns Err(window failed to open) -> non-2xx ok:false (503).
    transport.inner.lock_or_recover().open_nav_result = Some(Err(
        "Browser window did not open (window creation failed or timed out).".to_string(),
    ));
    let (status, resp) = ext
        .dispatch_http("POST", "/v1/browser/navigate", "", &headers, br##"{"url":"http://localhost:3000"}"##)
        .unwrap();
    assert_eq!(status, 503);
    let v: Value = serde_json::from_str(&resp).unwrap();
    assert_eq!(v["ok"], false);

    // 3. User requested waiting (wait_ms > 0) but page is still loading after timeout -> 504 ok:false.
    let mut loading_snapshot = BrowserStatusSnapshot::default();
    loading_snapshot.open = true;
    loading_snapshot.webview_ready = true;
    loading_snapshot.loading = true;
    loading_snapshot.committed_url = Some("http://localhost:3000/slow".to_string());
    loading_snapshot.url = loading_snapshot.committed_url.clone();
    transport.inner.lock_or_recover().open_nav_result = Some(Ok(loading_snapshot.clone()));
    for (path, body) in [
        ("/v1/browser/navigate", br##"{"url":"http://localhost:3000/slow","waitMs":1200}"##.as_slice()),
        ("/v1/browser/open", br##"{"url":"http://localhost:3000/slow"}"##.as_slice()),
    ] {
        let (status, resp) = ext.dispatch_http("POST", path, "", &headers, body).unwrap();
        assert_eq!(status, 504, "timed-out wait must return 504 on {path}: {resp}");
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["ok"], false);
    }

    // 4. Explicit wait_ms == 0 with window open and navigation dispatched -> ok:true + pending/loading.
    let mut pending_snapshot = loading_snapshot;
    pending_snapshot.navigation_dispatched = true;
    transport.inner.lock_or_recover().open_nav_result = Some(Ok(pending_snapshot));
    let (status, resp) = ext
        .dispatch_http(
            "POST",
            "/v1/browser/navigate",
            "",
            &headers,
            br##"{"url":"http://localhost:3000/slow","waitMs":0}"##,
        )
        .unwrap();
    assert_eq!(status, 200, "explicit wait=0 with dispatched nav may succeed: {resp}");
    let v: Value = serde_json::from_str(&resp).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["loading"], true);
    assert_eq!(v["pending"], true);

    // 5. Direct service check on navigate timeout from transport error message.
    let svc = make_service(transport.clone());
    transport.inner.lock_or_recover().open_nav_result =
        Some(Err("Browser navigation timed out after 1200 ms".to_string()));
    let (status, body) = svc.handle_navigate(NavigateRequest {
        url: "http://localhost:3000".to_string(),
        wait_ms: Some(1200),
    });
    assert_eq!(status, 504);
    assert!(body.contains(r#""ok":false"#));

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// D1: host-side proxy + UI-side dedicated loopback HTTP server end-to-end.
// ---------------------------------------------------------------------------

/// Rewrite `pid` in `browser-bridge.json` to another always-alive OS pid so tests
/// exercising proxy + listener inside ONE test process do not trip the
/// "refuse self-proxy loop" guard (`discovery.pid == current_process_id`).
fn rewrite_discovery_pid_for_in_process_test(data_dir: &PathBuf) {
    let other_live_pid: u32 = if cfg!(windows) { 4 } else { 1 };
    assert!(process_exists(other_live_pid));
    let raw = std::fs::read_to_string(bridge_discovery_path(data_dir)).unwrap();
    let mut v: Value = serde_json::from_str(&raw).unwrap();
    v["pid"] = json!(other_live_pid);
    atomic_write(&bridge_discovery_path(data_dir), v.to_string().as_bytes()).unwrap();
}

#[test]
fn cross_process_bridge_proxy_delivers_browser_routes_instead_of_404() {
    let ui_dir = temp_dir("d1-ui");
    let transport = ScriptTransport::new(true, Some("http://localhost:3000"));
    transport.inner.lock_or_recover().logs.push(ConsoleLogRecord {
        id: 1,
        level: "error".to_string(),
        text: "boom".to_string(),
        source: None,
        line: None,
    });
    let service = make_service(transport.clone());
    let ui_ext = Arc::new(BrowserHttpExtension::new(service));

    // UI process starts its own dedicated loopback listener and writes browser-bridge.json.
    let handle = start_browser_bridge_server(&ui_dir, ui_ext).unwrap();
    assert!(handle.url.starts_with("http://127.0.0.1:"));
    let written = read_bridge_discovery(&ui_dir).expect("discovery file written");
    assert_eq!(written.pid, std::process::id());
    assert!(written.started_at > 0);
    assert_eq!(written.token.len(), 43); // 32-byte base64url token

    rewrite_discovery_pid_for_in_process_test(&ui_dir);

    // `agent-host` process registry has ONLY `BrowserHostProxyExtension` (no local
    // BrowserHttpExtension registered). Simulate that by calling the proxy extension's
    // HttpExtension methods directly (exactly what host_spi::dispatch_http invokes).
    let host_proxy = BrowserHostProxyExtension::new(ui_dir.clone());
    let user_sid = new_user_session("d1-human");
    let headers = session_headers(&user_sid);

    // 1. GET /v1/browser/status via proxy -> real UI status JSON, NOT 404!
    let (status, body) = host_proxy
        .dispatch_http("GET", "/v1/browser/status", "", &headers, &[])
        .expect("proxy handles /v1/browser/*");
    assert_eq!(status, 200, "proxied status body: {body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["open"], true);
    assert!(!body.contains("unknown route"));
    assert!(!body.contains("has no browser bridge"));

    // 2. POST body forwarded byte-for-byte to UI `click` -> CDP ran with our selector.
    let click_body = br##"{"selector":"#my-special-btn"}"##;
    let (status, body) = host_proxy
        .dispatch_http("POST", "/v1/browser/click", "", &headers, click_body)
        .unwrap();
    assert_eq!(status, 200, "proxied click body: {body}");
    {
        let calls = &transport.inner.lock_or_recover().cdp_calls;
        assert!(calls.iter().any(|c| c.contains("my-special-btn")), "selector not forwarded: {calls:?}");
    }

    // 3. Query string forwarded intact (no double '?' or dropped params).
    let (status, body) = host_proxy
        .dispatch_http("GET", "/v1/browser/console", "limit=7&errorsOnly=1", &headers, &[])
        .unwrap();
    assert_eq!(status, 200, "proxied console body: {body}");
    assert_eq!(transport.inner.lock_or_recover().recent_log_calls.last().copied(), Some((7, true)));

    // 4. Bot headers forwarded and rejected by UI policy with 403.
    let mut bot_headers = headers.clone();
    bot_headers.insert("x-mt-bot-id".to_string(), "bot_99".to_string());
    let (status, body) = host_proxy
        .dispatch_http("GET", "/v1/browser/status", "", &bot_headers, &[])
        .unwrap();
    assert_eq!(status, 403);
    assert!(body.contains("Bot"));

    // 5. Bot session detected by host-side session table: client strips x-mt-bot-id
    // AND forges x-mt-bridge-proxy-session: non-bot, but host proxy overrides with
    // verified server-side identity -> UI still rejects with 403 BotSessionDenied!
    let bot_sid = format!("d1-bot-{}", mt_host::mint_uuid_v4());
    host_spi::record_bot_session_identity(&bot_sid, Some("bot_evil_cross_proc"));
    let mut forged = session_headers(&bot_sid);
    forged.insert("x-mt-bridge-proxy-session".to_string(), "non-bot".to_string());
    let (status, body) = host_proxy
        .dispatch_http("POST", "/v1/browser/eval", "", &forged, br##"{"expression":"2+2"}"##)
        .unwrap();
    assert_eq!(status, 403, "bot via session_id through proxy must be 403: {body}");
    assert!(body.contains("Bot"));

    // 6. Non-bot session id verified by host proxy table passes (proxy marks non-bot).
    let host_only_sid = format!("d1-host-only-{}", mt_host::mint_uuid_v4());
    host_spi::record_non_bot_session_identity(&host_only_sid);
    let (status, body) = host_proxy
        .dispatch_http(
            "POST",
            "/v1/browser/eval",
            "",
            &session_headers(&host_only_sid),
            br##"{"expression":"6*7"}"##,
        )
        .unwrap();
    assert_eq!(status, 200, "verified non-bot session via proxy must pass: {body}");

    // 7. Non-browser routes are NOT handled by proxy extension.
    assert!(host_proxy.dispatch_http("GET", "/v1/workers", "", &headers, &[]).is_none());
    assert!(host_proxy.check_http_policy(None, "POST", "/v1/spawn").is_ok());

    drop(host_proxy);
    drop(handle);
    // Dropping the last UI bridge handle removes the discovery file for its owner.
    let _ = std::fs::remove_dir_all(&ui_dir);
}

#[test]
fn proxy_returns_503_when_ui_bridge_is_missing_or_unreachable() {
    let dir = temp_dir("d1-down");
    let proxy = BrowserHostProxyExtension::new(dir.clone());
    let headers = session_headers(&new_user_session("d1-down-user"));

    // Missing discovery file -> 503 JSON ok:false, never 404, and fast.
    let start = std::time::Instant::now();
    let (status, body) = proxy
        .dispatch_http("GET", "/v1/browser/status", "", &headers, &[])
        .unwrap();
    assert_eq!(status, 503, "expected 503 when no UI bridge exists: {body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["ok"], false);
    assert!(v["error"].as_str().unwrap_or("").contains("browser window host"));
    assert!(!body.contains("has no browser bridge"));
    assert!(start.elapsed() < Duration::from_secs(5));

    // Stale discovery file pointing at a closed port and a dead UI pid -> 503, bounded time.
    let dead_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_port = dead_listener.local_addr().unwrap().port();
    drop(dead_listener);
    let stale = BrowserBridgeDiscovery {
        pid: 999_999_991, // non-existent pid
        url: format!("http://127.0.0.1:{dead_port}"),
        token: "stale-token".to_string(),
        started_at: 1,
    };
    atomic_write(
        &dir.join(BRIDGE_DISCOVERY_FILE),
        serde_json::to_string(&stale).unwrap().as_bytes(),
    )
    .unwrap();
    let start = std::time::Instant::now();
    let (status, body) = proxy
        .dispatch_http("GET", "/v1/browser/status", "", &headers, &[])
        .unwrap();
    assert_eq!(status, 503, "dead UI pid must produce 503: {body}");
    assert!(start.elapsed() < Duration::from_secs(5));

    // UI pid is alive (System pid on Windows) but port is closed -> connection refused -> 503 fast.
    let mut live_dead_port = stale;
    live_dead_port.pid = if cfg!(windows) { 4 } else { 1 };
    atomic_write(
        &dir.join(BRIDGE_DISCOVERY_FILE),
        serde_json::to_string(&live_dead_port).unwrap().as_bytes(),
    )
    .unwrap();
    let start = std::time::Instant::now();
    let (status, _) = proxy
        .dispatch_http("GET", "/v1/browser/status", "", &headers, &[])
        .unwrap();
    assert_eq!(status, 503);
    assert!(start.elapsed() < Duration::from_secs(5));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ui_bridge_socket_enforces_bearer_auth_and_browser_only_routes() {
    let dir = temp_dir("d1-auth");
    let transport = ScriptTransport::new(true, Some("http://localhost:5173"));
    let ui_ext = Arc::new(BrowserHttpExtension::new(make_service(transport)));
    let handle = start_browser_bridge_server(&dir, ui_ext).unwrap();
    let port = handle.url.rsplit(':').next().unwrap().parse::<u16>().unwrap();

    fn raw_http(port: u16, request_text: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.write_all(request_text.as_bytes()).unwrap();
        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).unwrap();
        let status: u16 = status_line.split_whitespace().nth(1).unwrap().parse().unwrap();
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    content_length = v.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut body = vec![0u8; content_length];
        if content_length > 0 {
            reader.read_exact(&mut body).unwrap();
        }
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    // No token -> 401.
    let (status, _) = raw_http(port, "GET /v1/browser/status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    assert_eq!(status, 401);

    // Wrong token -> 401.
    let (status, _) = raw_http(port, "GET /v1/browser/status HTTP/1.1\r\nAuthorization: Bearer wrong-token\r\nConnection: close\r\n\r\n");
    assert_eq!(status, 401);

    // Valid bridge token but non-browser route -> 404.
    let non_browser = format!(
        "GET /v1/workers HTTP/1.1\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
        handle.token
    );
    let (status, _) = raw_http(port, &non_browser);
    assert_eq!(status, 404);

    // Valid bridge token + /v1/browser/status -> 200.
    let ok_req = format!(
        "GET /v1/browser/status HTTP/1.1\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
        handle.token
    );
    let (status, body) = raw_http(port, &ok_req);
    assert_eq!(status, 200);
    assert!(body.contains(r#""open":true"#));

    drop(handle);
    assert!(!bridge_discovery_path(&dir).exists(), "discovery file cleaned up on handle drop");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bridge_request_policy_chain_rejects_bot_before_dispatch() {
    let dir = temp_dir("d1-policy");
    let transport = ScriptTransport::new(true, Some("http://localhost:3000"));
    let ui_ext = BrowserHttpExtension::new(make_service(transport));

    let bot_sid = format!("policy-bot-{}", mt_host::mint_uuid_v4());
    host_spi::record_bot_session_identity(&bot_sid, Some("bot_pol"));

    // Request carrying both proxy attestation "bot" and bot session id is rejected.
    let mut headers = session_headers(&bot_sid);
    headers.insert("x-mt-bridge-proxy-session".to_string(), "bot".to_string());
    let req = Request::from_parts("POST", "/v1/browser/eval", "", headers, br##"{"expression":"1"}"##.to_vec());
    let resp = crate::bridge_server::dispatch_bridge_request(req, &ui_ext, "bridge-secret-token");
    assert_ne!(resp.status, 200, "expected policy denial, got {}", resp.status);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// D5: Address bar state machine (dirty typing vs Enter vs redirect vs blur).
// ---------------------------------------------------------------------------

#[test]
fn address_bar_does_not_revert_while_typing_but_syncs_after_enter_and_redirect() {
    let mut state = BrowserState::new(BrowserTheme::Dark);
    assert_eq!(state.navigate_input("localhost:3000"), Ok("http://localhost:3000".to_string()));
    state.record_observed_url("http://localhost:3000/");
    state.set_loading(false);
    assert_eq!(state.committed_url(), Some("http://localhost:3000/"));

    // User clicks address bar and types a new URL, keystroke by keystroke (dirty = true).
    state.set_address_input("http://localhost:8080/".to_string());
    assert!(state.address_input_dirty());
    assert!(!should_sync_address_bar_state(true, state.address_input_dirty(), false));

    // While user is typing, a background page navigation happens: must not clobber.
    state.record_observed_url("http://localhost:3000/background");
    assert!(!should_sync_address_bar_state(true, state.address_input_dirty(), false));
    assert!(!should_sync_address_bar_state(true, state.address_input_dirty(), true));

    // User finishes typing target and presses Enter: navigate_input commits target & clears dirty.
    state.set_address_input("localhost:3000".to_string());
    assert!(state.address_input_dirty());
    state.navigate_input("localhost:3000").unwrap();
    assert!(!state.address_input_dirty());
    assert_eq!(state.current_url(), Some("http://localhost:3000"));
    // Enter did not unload the previous committed page yet.
    assert_eq!(state.committed_url(), Some("http://localhost:3000/background"));

    // PageStarted for new URL -> committed_url updates to new page (NOT old page).
    state.record_observed_url("http://localhost:3000/");
    state.set_loading(true);
    assert_eq!(state.committed_url(), Some("http://localhost:3000/"));

    // PageFinished after redirect to /login -> address bar target syncs to /login even
    // if the input still has focus (residual focus from typing + Enter).
    state.record_observed_url("http://localhost:3000/login");
    state.set_loading(false);
    assert_eq!(state.committed_url(), Some("http://localhost:3000/login"));
    assert_eq!(state.address_input(), "http://localhost:3000/login");
    assert!(should_sync_address_bar_state(true, state.address_input_dirty(), false));

    // User starts another draft and blurs without Enter -> dirty cleared on blur -> syncs back.
    state.set_address_input("http://localhost:4444/unfinished".to_string());
    assert!(state.address_input_dirty());
    state.clear_address_input_dirty(); // blur handler does this
    assert!(should_sync_address_bar_state(false, state.address_input_dirty(), true));
    // Sync writes state.address_input (the committed URL) back into the widget.
    assert_eq!(state.address_input(), "http://localhost:3000/login");
}

// ---------------------------------------------------------------------------
// D4: Accelerator key classification & modifier tracking for WebView2 focus.
// ---------------------------------------------------------------------------

#[test]
fn accelerator_keys_match_browser_shortcuts_and_track_modifiers() {
    assert_eq!(classify_accelerator_key(0x4C, true, false, false), Some(BrowserShortcut::FocusAddressBar)); // Ctrl+L
    assert_eq!(classify_accelerator_key(0x52, true, false, false), Some(BrowserShortcut::Reload)); // Ctrl+R
    assert_eq!(classify_accelerator_key(0x74, false, false, false), Some(BrowserShortcut::Reload)); // F5
    assert_eq!(classify_accelerator_key(0x25, false, true, false), Some(BrowserShortcut::GoBack)); // Alt+Left
    assert_eq!(classify_accelerator_key(0x27, false, true, false), Some(BrowserShortcut::GoForward)); // Alt+Right
    assert_eq!(classify_accelerator_key(0x57, true, false, false), Some(BrowserShortcut::CloseWindow)); // Ctrl+W

    // Non-matching keys / extra modifiers must not be swallowed from the page.
    assert_eq!(classify_accelerator_key(0x4C, false, false, false), None);
    assert_eq!(classify_accelerator_key(0x4C, true, false, true), None);
    assert_eq!(classify_accelerator_key(0x25, true, true, false), None);
    assert_eq!(classify_accelerator_key(0x1B, false, false, false), None); // Escape left to page/Design Mode
    assert_eq!(classify_accelerator_key(0x11, true, false, false), None); // Ctrl key itself never triggers action

    // Modifier tracking bits across left/right variants.
    for vk in [0x11, 0xA2, 0xA3] {
        assert_eq!(modifier_bit_for_virtual_key(vk), 0b001);
    }
    for vk in [0x12, 0xA4, 0xA5] {
        assert_eq!(modifier_bit_for_virtual_key(vk), 0b010);
    }
    for vk in [0x10, 0xA0, 0xA1] {
        assert_eq!(modifier_bit_for_virtual_key(vk), 0b100);
    }
    assert_eq!(modifier_bit_for_virtual_key(0x4C), 0);
}

// ---------------------------------------------------------------------------
// D9: Console and HTTP error entries are length-bounded at ingestion.
// ---------------------------------------------------------------------------

#[test]
fn console_and_http_error_entries_are_capped_at_ingestion() {
    let mut state = BrowserState::new(BrowserTheme::Dark);

    // 100,000-char string pushed into state.
    let huge = "x".repeat(100_000);
    state.push_console(ConsoleLevel::Error, huge, Some("s".repeat(50_000)), Some(3));
    let entry = state.console_entries().back().unwrap();
    assert_eq!(entry.text.chars().count(), MAX_CONSOLE_TEXT_CHARS + TRUNCATED_SUFFIX.chars().count());
    assert!(entry.text.ends_with(TRUNCATED_SUFFIX));
    assert!(entry.text.len() <= MAX_CONSOLE_TEXT_CHARS + TRUNCATED_SUFFIX.len());
    assert!(entry.source.as_ref().unwrap().chars().count() < 3_000);

    // Multi-byte characters are truncated on valid UTF-8 boundaries.
    let crab = "🦀".repeat(50_000);
    state.push_console(ConsoleLevel::Log, crab, None, None);
    let crab_entry = state.console_entries().back().unwrap();
    assert_eq!(crab_entry.text.chars().count(), MAX_CONSOLE_TEXT_CHARS + TRUNCATED_SUFFIX.chars().count());
    assert!(crab_entry.text.ends_with(TRUNCATED_SUFFIX));

    // Short strings pass through unchanged (no suffix).
    state.push_console(ConsoleLevel::Info, "hello world".to_string(), None, None);
    assert_eq!(state.console_entries().back().unwrap().text, "hello world");

    // HTTP errors capped too.
    state.push_http_error(
        "https://localhost/".to_string() + &"q".repeat(50_000),
        500,
        "E".repeat(20_000),
        Some("XHR".to_string()),
        Some("err".repeat(20_000)),
    );
    let he = state.http_errors().back().unwrap();
    assert!(he.url.chars().count() <= 2_100 && he.url.ends_with(TRUNCATED_SUFFIX));
    assert!(he.status_text.chars().count() <= 2_100 && he.status_text.ends_with(TRUNCATED_SUFFIX));
    assert!(he.error_text.as_ref().unwrap().chars().count() <= 2_100);

    // Filling all 200 ring buffer slots with 100KB payloads stays bounded (~few MB, not 20MB+ raw).
    for _ in 0..300 {
        state.push_console(ConsoleLevel::Log, "y".repeat(100_000), None, None);
    }
    let total_bytes: usize = state.console_entries().iter().map(|e| e.text.len()).sum();
    assert_eq!(state.console_entries().len(), crate::model::MAX_CONSOLE_ENTRIES);
    assert!(total_bytes < 2 * 1024 * 1024, "ring buffer memory must stay bounded: {total_bytes}");
}

#[test]
fn cdp_console_parser_bounds_joined_args_before_allocating() {
    // 50 arguments of 20,000 chars each = 1MB raw; parser must cap to ~MAX_CONSOLE_TEXT_CHARS.
    let args: Vec<Value> = (0..50)
        .map(|i| json!({ "type": "string", "value": format!("{i:04}{}", "z".repeat(20_000)) }))
        .collect();
    let payload = json!({ "type": "log", "args": args }).to_string();
    let (_, text, _, _) = parse_cdp_console_event(&payload).unwrap();
    assert!(text.chars().count() <= MAX_CONSOLE_TEXT_CHARS + 16);
    assert!(text.ends_with(TRUNCATED_SUFFIX));

    // Exception description also capped at ingestion parser level.
    let exc = json!({
        "exceptionDetails": {
            "text": "Uncaught",
            "exception": { "description": "e".repeat(500_000) }
        }
    })
    .to_string();
    let (_, text, _, _) = parse_cdp_exception_event(&exc).unwrap();
    assert!(text.ends_with(TRUNCATED_SUFFIX));
    assert!(text.chars().count() <= MAX_CONSOLE_TEXT_CHARS + 16);
}

struct BotsRouteStub;

impl HttpExtension for BotsRouteStub {
    fn dispatch_http(
        &self,
        method: &str,
        path: &str,
        _query: &str,
        headers: &HashMap<String, String>,
        _body: &[u8],
    ) -> Option<(u16, String)> {
        if method != "GET" || path != "/v1/bots/automations" {
            return None;
        }
        let bot = headers.get("x-mt-bot-id").cloned().unwrap_or_default();
        Some((200, json!({ "ok": true, "automations": [], "bot": bot }).to_string()))
    }

    fn check_http_policy(&self, _session_id: Option<&str>, _method: &str, _path: &str) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn cross_process_bridge_proxy_delivers_bots_routes_instead_of_404() {
    use std::sync::Once;
    static REGISTER_STUB: Once = Once::new();
    REGISTER_STUB.call_once(|| host_spi::register_http_extension(Arc::new(BotsRouteStub)));

    let ui_dir = temp_dir("bots-route-ui");
    let transport = ScriptTransport::new(true, Some("http://localhost:3000"));
    let ui_ext = Arc::new(BrowserHttpExtension::new(make_service(transport)));
    let handle = start_browser_bridge_server(&ui_dir, ui_ext).unwrap();
    rewrite_discovery_pid_for_in_process_test(&ui_dir);
    let host_proxy = BrowserHostProxyExtension::new(ui_dir.clone());
    let mut headers = HashMap::new();
    headers.insert("x-mt-bot-id".to_string(), "bot_alpha".to_string());
    headers.insert("x-mt-session-id".to_string(), "bot-sess-1".to_string());

    let (status, body) = host_proxy
        .dispatch_http("GET", "/v1/bots/automations", "", &headers, &[])
        .expect("proxy handles /v1/bots/*");
    assert_eq!(status, 200, "proxied bots body: {body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["bot"], "bot_alpha");
    assert!(!body.contains("unknown route"));

    assert!(host_proxy
        .dispatch_http("GET", "/v1/workers", "", &headers, &[])
        .is_none());
    drop(host_proxy);
    drop(handle);
    let _ = std::fs::remove_dir_all(&ui_dir);
}
