//! Dedicated loopback HTTP server owned by the UI (browser window host) process.
//!
//! Exists so `/v1/browser/*` requests arriving at `--agent-host` (where
//! `MT_ORCH_URL` points in default host mode) can be proxied back to the live
//! `BrowserHttpExtension` instance inside the UI process.
//!
//! - Strictly binds `127.0.0.1` on an ephemeral port (never `0.0.0.0`).
//! - Writes `<user_data_dir>/browser-bridge.json` atomically with `{pid, url, token, startedAt}`.
//! - Requires Bearer auth (`bridge` token from the discovery file, or `MT_ORCH_TOKEN`
//!   if present in the UI process). Only requests authenticated with the private
//!   bridge token may pass proxy session attestations.
//! - Runs the same policy checks as `orchestration/http.rs` in the UI process before
//!   dispatching to `BrowserHttpExtension` (which applies bot gating and policy too).

use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mt_host::crypto_rand::{constant_time_eq, random_token};
use mt_host::fs_atomic::atomic_write;
use mt_host::host_spi;
use mt_host::loopback_http::{bind_loopback, read_request, HttpLimits, Request, Response};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cdp_protocol::MAX_HTTP_BODY_BYTES;
use crate::http_bridge::BrowserHttpExtension;

/// Discovery file written into `user_data_dir` for the `--agent-host` proxy.
pub const BRIDGE_DISCOVERY_FILE: &str = "browser-bridge.json";
/// Header through which the authenticated host proxy reports its server-side
/// session lookup (`"bot"` or `"non-bot"`). Stripped from untrusted traffic.
pub const BRIDGE_PROXY_SESSION_HEADER: &str = "x-mt-bridge-proxy-session";

const MAX_HEADER_BYTES: usize = 32 * 1024;
const SOCKET_READ_TIMEOUT: Duration = Duration::from_secs(10);
const SOCKET_WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// Contents of `<user_data_dir>/browser-bridge.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserBridgeDiscovery {
    pub pid: u32,
    pub url: String,
    pub token: String,
    pub started_at: u64,
}

pub fn bridge_discovery_path(data_dir: &Path) -> PathBuf {
    data_dir.join(BRIDGE_DISCOVERY_FILE)
}

pub fn read_bridge_discovery(data_dir: &Path) -> Option<BrowserBridgeDiscovery> {
    let raw = std::fs::read_to_string(bridge_discovery_path(data_dir)).ok()?;
    let parsed: BrowserBridgeDiscovery = serde_json::from_str(&raw).ok()?;
    if parsed.token.is_empty() || parsed.url.is_empty() || parsed.pid == 0 {
        return None;
    }
    Some(parsed)
}

/// Running handle for the UI loopback bridge listener. Keeps the listener alive;
/// dropping it removes `browser-bridge.json` only when it is still owned by us.
pub struct BrowserBridgeServerHandle {
    pub url: String,
    pub token: String,
    pub discovery_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    thread: std::sync::Mutex<Option<thread::JoinHandle<()>>>,
}

impl BrowserBridgeServerHandle {
    /// Read the live discovery record written by this handle (if still present).
    pub fn discovery(&self) -> Option<BrowserBridgeDiscovery> {
        let raw = std::fs::read_to_string(&self.discovery_path).ok()?;
        serde_json::from_str(&raw).ok()
    }
}

impl Drop for BrowserBridgeServerHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Wake the accept loop so it observes `shutdown` immediately.
        if let Some(port) = extract_loopback_port(&self.url) {
            if let Ok(mut s) = TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                Duration::from_millis(300),
            ) {
                use std::io::Write as _;
                let _ = s.write_all(b"GET /__mt_bridge_wake HTTP/1.1\r\nConnection: close\r\n\r\n");
            }
        }
        if let Ok(mut guard) = self.thread.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
        if let Ok(raw) = std::fs::read_to_string(&self.discovery_path) {
            if let Ok(existing) = serde_json::from_str::<BrowserBridgeDiscovery>(&raw) {
                if existing.pid == std::process::id()
                    && constant_time_eq(existing.token.as_bytes(), self.token.as_bytes())
                {
                    let _ = std::fs::remove_file(&self.discovery_path);
                }
            }
        }
    }
}

/// Bind `127.0.0.1:0`, spawn the accept thread, and atomically write
/// `<data_dir>/browser-bridge.json`. Never opens a browser window or creates a WebView.
pub fn start_browser_bridge_server(
    data_dir: &Path,
    extension: Arc<BrowserHttpExtension>,
) -> Result<BrowserBridgeServerHandle, String> {
    start_browser_bridge_server_on(bind_loopback(0).map_err(|e| format!("bind loopback failed: {e}"))?, data_dir, extension)
}

/// Variant that accepts an already-bound loopback listener (used by tests and `start`).
pub fn start_browser_bridge_server_on(
    listener: TcpListener,
    data_dir: &Path,
    extension: Arc<BrowserHttpExtension>,
) -> Result<BrowserBridgeServerHandle, String> {
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("listener local_addr failed: {e}"))?;
    if !local_addr.ip().is_loopback() {
        return Err(format!("refusing non-loopback browser bridge bind address {local_addr}"));
    }
    let url = format!("http://127.0.0.1:{}", local_addr.port());
    let token = random_token(32);
    let discovery = BrowserBridgeDiscovery {
        pid: std::process::id(),
        url: url.clone(),
        token: token.clone(),
        started_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
    };
    let bytes = serde_json::to_vec(&discovery)
        .map_err(|e| format!("serialize browser bridge discovery failed: {e}"))?;
    let discovery_path = bridge_discovery_path(data_dir);
    atomic_write(&discovery_path, &bytes)
        .map_err(|e| format!("write browser-bridge.json failed: {e}"))?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let thread_shutdown = Arc::clone(&shutdown);
    let thread_token = token.clone();
    let handle = thread::Builder::new()
        .name("mt-browser-bridge-http".into())
        .spawn(move || serve_bridge_loop(listener, extension, thread_token, thread_shutdown))
        .map_err(|e| format!("spawn browser bridge http thread failed: {e}"))?;

    Ok(BrowserBridgeServerHandle {
        url,
        token,
        discovery_path,
        shutdown,
        thread: std::sync::Mutex::new(Some(handle)),
    })
}

fn serve_bridge_loop(
    listener: TcpListener,
    extension: Arc<BrowserHttpExtension>,
    token: String,
    shutdown: Arc<AtomicBool>,
) {
    for stream in listener.incoming() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else { continue };
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let ext = Arc::clone(&extension);
        let tok = token.clone();
        let sd = Arc::clone(&shutdown);
        let spawned = thread::Builder::new()
            .name("mt-browser-bridge-conn".into())
            .spawn(move || {
                handle_bridge_stream(stream, ext.as_ref(), &tok, &sd);
            });
        // Bound runaway thread creation under local flood: fallback inline on failure.
        if let Err(err) = spawned {
            log_bridge_thread_error(&err);
        }
    }
}

fn log_bridge_thread_error(err: &std::io::Error) {
    eprintln!("[mt-gpui-browser] browser bridge connection thread spawn failed: {err}");
}

fn handle_bridge_stream(
    mut stream: TcpStream,
    extension: &BrowserHttpExtension,
    bridge_token: &str,
    shutdown: &AtomicBool,
) {
    let _ = stream.set_read_timeout(Some(SOCKET_READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_WRITE_TIMEOUT));
    if shutdown.load(Ordering::SeqCst) {
        return;
    }
    let limits = HttpLimits {
        max_header_bytes: MAX_HEADER_BYTES,
        max_body_bytes: MAX_HTTP_BODY_BYTES,
    };
    let req = match read_request(&mut stream, &limits) {
        Ok(req) => req,
        Err(err) => {
            let _ = err.into_response().write_to(&mut stream);
            return;
        }
    };
    let response = dispatch_bridge_request(req, extension, bridge_token);
    let _ = response.write_to(&mut stream);
}

fn extract_loopback_port(url: &str) -> Option<u16> {
    let rest = url.strip_prefix("http://")?;
    let (host, port_str) = rest.split_once(':')?;
    if host != "127.0.0.1" && host != "localhost" {
        return None;
    }
    port_str.parse::<u16>().ok()
}

fn request_authorized(req: &Request, bridge_token: &str) -> (bool, bool) {
    let via_bridge_token = req.verify_bearer_token(bridge_token).is_ok();
    if via_bridge_token {
        return (true, true);
    }
    if let Ok(orch_token) = std::env::var("MT_ORCH_TOKEN") {
        let orch_token = orch_token.trim();
        if !orch_token.is_empty() && req.verify_bearer_token(orch_token).is_ok() {
            // Authenticated with the orchestrator token: allowed, but never trusted
            // to carry proxy session attestations (agents also know MT_ORCH_TOKEN).
            return (true, false);
        }
    }
    (false, false)
}

fn extract_policy_session_id(req: &Request) -> Option<&str> {
    req.header("x-mt-bot-session-id")
        .or_else(|| req.header("x-mt-session-id"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Pure request-to-response mapping for the UI bridge listener, testable without sockets.
pub fn dispatch_bridge_request(
    req: Request,
    extension: &BrowserHttpExtension,
    bridge_token: &str,
) -> Response {
    let (authorized, via_bridge_token) = request_authorized(&req, bridge_token);
    if !authorized {
        return Response::json(401, json!({ "ok": false, "error": "missing or invalid browser bridge bearer token" }));
    }
    if req.method == "GET" && req.path == "/v1/browser-bridge/health" {
        return Response::ok(json!({ "ok": true, "pid": std::process::id() }));
    }
    let is_browser = req.path == "/v1/browser" || req.path.starts_with("/v1/browser/");
    let is_bots = req.path == "/v1/bots" || req.path.starts_with("/v1/bots/");
    if !is_browser && !is_bots {
        return Response::json(404, json!({ "ok": false, "error": format!("unknown route: {}", req.path) }));
    }
    // Run the same policy check chain as `orchestration/http.rs` in the UI process
    // BEFORE calling `dispatch_http` (so UI-registered policy extensions apply).
    let sid = extract_policy_session_id(&req);
    if let Err(reason) = host_spi::check_http_policy(sid, &req.method, &req.path) {
        return Response::json(403, json!({ "ok": false, "error": reason }));
    }
    if is_browser {
        if let Err(reason) = host_spi::HttpExtension::check_http_policy(extension, sid, &req.method, &req.path) {
            return Response::json(403, json!({ "ok": false, "error": reason }));
        }
    }
    let proxy_session = if via_bridge_token {
        req.header(BRIDGE_PROXY_SESSION_HEADER).map(str::trim).filter(|v| matches!(*v, "bot" | "non-bot"))
    } else {
        None
    };
    let dispatched = if is_browser {
        extension.dispatch_http_from_bridge(&req.method, &req.path, &req.query, &req.headers, &req.body, proxy_session)
    } else {
        host_spi::dispatch_http(&req.method, &req.path, &req.query, &req.headers, &req.body)
    };
    match dispatched {
        Some((status, body_str)) => {
            let val: Value = serde_json::from_str(&body_str)
                .unwrap_or_else(|_| json!({ "ok": false, "error": body_str }));
            Response::json(status, val)
        }
        None => Response::json(404, json!({ "ok": false, "error": "unhandled bridge route" })),
    }
}
