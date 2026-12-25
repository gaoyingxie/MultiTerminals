//! `--agent-host` side `HttpExtension` proxy that forwards `/v1/browser/*` requests
//! from the host orchestration HTTP server back to the UI process's dedicated
//! loopback bridge listener (`browser-bridge.json`).
//!
//! - Runs inside `--agent-host` (registered from `src/main.rs` before `run_from_args`).
//! - Never touches non-`/v1/browser` routes (`None` from `dispatch_http`, `Ok(())`
//!   from `check_http_policy`) so worker orchestration routes are unaffected.
//! - Forwards method, path, query, body, and business headers (`x-mt-bot-id`,
//!   `x-mt-bot-session-id`, `x-mt-session-id`, etc.) verbatim, authenticating to the
//!   UI listener with the discovery file's private bridge token.
//! - Adds server-derived session trust (`x-mt-bridge-proxy-session` and verified
//!   `x-mt-bot-id` for Bot sessions found in this process's session registry).
//! - Bounded connect/read timeouts; on failure clears cached discovery, re-reads
//!   the file once and retries once, otherwise returns `503` JSON (never hangs or
//!   returns a misleading `404` "has no browser bridge" message).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use mt_host::host_spi::{self, HttpExtension};
use mt_host::lock::LockOrRecover;
use serde_json::json;

use crate::bridge_server::{
    read_bridge_discovery, BrowserBridgeDiscovery, BRIDGE_PROXY_SESSION_HEADER,
};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(1_500);
const READ_TIMEOUT: Duration = Duration::from_secs(18);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE_HEADERS_BYTES: usize = 64 * 1024;
const MAX_RESPONSE_BODY_BYTES: usize = 8 * 1024 * 1024;
const PID_CACHE_TTL: Duration = Duration::from_secs(2);

struct PidLivenessEntry {
    pid: u32,
    alive: bool,
    checked_at: Instant,
}

/// `HttpExtension` that proxies `/v1/browser/*` from `--agent-host` to the UI app.
pub struct BrowserHostProxyExtension {
    data_dir: PathBuf,
    cached_discovery: Mutex<Option<BrowserBridgeDiscovery>>,
    pid_cache: Mutex<Option<PidLivenessEntry>>,
}

impl BrowserHostProxyExtension {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            cached_discovery: Mutex::new(None),
            pid_cache: Mutex::new(None),
        }
    }

    /// Resolve `data_dir` the exact same way `agent_host::parse_data_dir` does:
    /// `--data-dir` / `--data-dir=...` from CLI args, then `mt_host::paths::user_data_dir()`.
    pub fn data_dir_from_args(args: &[String]) -> PathBuf {
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            if let Some(value) = arg.strip_prefix("--data-dir=") {
                if !value.trim().is_empty() {
                    return PathBuf::from(value);
                }
            } else if arg == "--data-dir" {
                if let Some(value) = args.get(index + 1) {
                    if !value.starts_with("--") && !value.trim().is_empty() {
                        return PathBuf::from(value);
                    }
                }
            }
            index += 1;
        }
        mt_host::paths::user_data_dir()
    }

    pub fn from_args(args: &[String]) -> Self {
        Self::new(Self::data_dir_from_args(args))
    }

    fn handles_path(path: &str) -> bool {
        path == "/v1/browser" || path.starts_with("/v1/browser/")
            || path == "/v1/bots" || path.starts_with("/v1/bots/")
    }

    fn service_unavailable() -> (u16, String) {
        (
            503,
            json!({
                "ok": false,
                "error": "browser window host (UI app) is not running"
            })
            .to_string(),
        )
    }

    fn is_pid_alive(&self, pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        if pid == std::process::id() {
            return true;
        }
        if let Some(entry) = self.pid_cache.lock_or_recover().as_ref() {
            if entry.pid == pid && entry.checked_at.elapsed() < PID_CACHE_TTL {
                return entry.alive;
            }
        }
        let alive = process_exists(pid);
        *self.pid_cache.lock_or_recover() = Some(PidLivenessEntry {
            pid,
            alive,
            checked_at: Instant::now(),
        });
        alive
    }

    fn read_discovery_fresh(&self) -> Option<BrowserBridgeDiscovery> {
        let found = read_bridge_discovery(&self.data_dir);
        *self.cached_discovery.lock_or_recover() = found.clone();
        found
    }

    fn read_discovery_cached(&self) -> Option<BrowserBridgeDiscovery> {
        if let Some(cached) = self.cached_discovery.lock_or_recover().as_ref() {
            return Some(cached.clone());
        }
        self.read_discovery_fresh()
    }

    fn forward_with_retry(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: &HashMap<String, String>,
        body: &[u8],
    ) -> (u16, String) {
        let first = self.read_discovery_cached();
        if let Some(disc) = first {
            match self.attempt_forward(&disc, method, path, query, headers, body) {
                Ok(resp @ (status, _)) if status != 401 => return resp,
                Ok(_) | Err(_) => {}
            }
        }

        // Retry path: drop cached address, re-read browser-bridge.json once, retry once.
        *self.cached_discovery.lock_or_recover() = None;
        if let Some(fresh) = self.read_discovery_fresh() {
            if let Ok(resp) = self.attempt_forward(&fresh, method, path, query, headers, body) {
                return resp;
            }
        }
        Self::service_unavailable()
    }

    fn attempt_forward(
        &self,
        discovery: &BrowserBridgeDiscovery,
        method: &str,
        path: &str,
        query: &str,
        headers: &HashMap<String, String>,
        body: &[u8],
    ) -> Result<(u16, String), String> {
        let port = parse_loopback_port(&discovery.url)
            .ok_or_else(|| format!("invalid loopback url in discovery file: {}", discovery.url))?;
        if discovery.pid == std::process::id() {
            return Err("discovery pid is this process (refusing self-proxy loop)".to_string());
        }
        if !self.is_pid_alive(discovery.pid) {
            return Err(format!("browser UI process pid {} is not running", discovery.pid));
        }

        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
            .map_err(|e| format!("connect to UI browser bridge failed: {e}"))?;
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));

        let forward_headers = build_forward_headers(headers, discovery, body.len());
        let target = if query.trim().is_empty() || path.contains('?') {
            path.to_string()
        } else {
            format!("{path}?{query}")
        };

        let mut req_head = format!("{method} {target} HTTP/1.1\r\n");
        req_head.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
        req_head.push_str(&format!("Authorization: Bearer {}\r\n", discovery.token));
        req_head.push_str(&format!("Content-Length: {}\r\n", body.len()));
        req_head.push_str("Connection: close\r\n");
        for (name, value) in &forward_headers {
            if name.contains(['\r', '\n', ':']) || value.contains(['\r', '\n']) {
                continue;
            }
            req_head.push_str(name);
            req_head.push_str(": ");
            req_head.push_str(value);
            req_head.push_str("\r\n");
        }
        req_head.push_str("\r\n");
        stream
            .write_all(req_head.as_bytes())
            .and_then(|()| stream.write_all(body))
            .and_then(|()| stream.flush())
            .map_err(|e| format!("write proxy request failed: {e}"))?;

        read_http_response(&mut stream)
    }
}

impl HttpExtension for BrowserHostProxyExtension {
    fn dispatch_http(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: &HashMap<String, String>,
        body: &[u8],
    ) -> Option<(u16, String)> {
        if !Self::handles_path(path) {
            return None;
        }
        Some(self.forward_with_retry(method, path, query, headers, body))
    }

    /// Must never reject non-bridge routes (`/v1/orch/*`, …).
    fn check_http_policy(
        &self,
        _session_id: Option<&str>,
        _method: &str,
        _path: &str,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Register the browser bridge proxy extension in the current process.
/// Called from the root binary in `--agent-host` mode before `run_from_args`.
pub fn install_browser_host_proxy(args: &[String]) {
    host_spi::register_http_extension(std::sync::Arc::new(BrowserHostProxyExtension::from_args(args)));
}

fn parse_loopback_port(raw_url: &str) -> Option<u16> {
    let rest = raw_url.trim().strip_prefix("http://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port_str) = authority.rsplit_once(':')?;
    if host != "127.0.0.1" && host != "localhost" {
        return None;
    }
    port_str.parse::<u16>().ok().filter(|p| *p > 0)
}

fn build_forward_headers(
    incoming: &HashMap<String, String>,
    discovery: &BrowserBridgeDiscovery,
    body_len: usize,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (key, value) in incoming {
        let lower = key.trim().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host"
                | "content-length"
                | "connection"
                | "authorization"
                | "transfer-encoding"
                | "proxy-authorization"
                | "proxy-connection"
        ) || lower == BRIDGE_PROXY_SESSION_HEADER
        {
            continue;
        }
        if value.contains(['\r', '\n']) || lower.is_empty() {
            continue;
        }
        out.insert(lower, value.clone());
    }
    let _ = discovery;
    let _ = body_len;

    // Server-side bot identity for `x-mt-session-id` in THIS host process.
    // Strip any client-asserted proxy attestation above, then set ours.
    let sid = out
        .get("x-mt-session-id")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(sid) = sid {
        if host_spi::is_bot_or_inherited_session(&sid) {
            let bot_id = host_spi::resolve_session_bot_id(&sid)
                .unwrap_or_else(|| "bot-worker".to_string());
            out.insert("x-mt-bot-id".to_string(), bot_id);
            out.insert(BRIDGE_PROXY_SESSION_HEADER.to_string(), "bot".to_string());
        } else if host_spi::session_bot_identity(&sid).is_some() {
            out.insert(BRIDGE_PROXY_SESSION_HEADER.to_string(), "non-bot".to_string());
        }
    }
    out
}

fn read_http_response(stream: &mut TcpStream) -> Result<(u16, String), String> {
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    let n = reader
        .read_line(&mut status_line)
        .map_err(|e| format!("read response status line failed: {e}"))?;
    if n == 0 {
        return Err("empty response from UI browser bridge".to_string());
    }
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("invalid HTTP status line: {}", status_line.trim()))?;

    let mut header_bytes = n;
    let mut content_length: Option<usize> = None;
    loop {
        if header_bytes > MAX_RESPONSE_HEADERS_BYTES {
            return Err("response headers too large".to_string());
        }
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .map_err(|e| format!("read response header failed: {e}"))?;
        if read == 0 {
            break;
        }
        header_bytes += read;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse::<usize>().ok();
            }
        }
    }

    let mut body_bytes = Vec::new();
    match content_length {
        Some(len) => {
            if len > MAX_RESPONSE_BODY_BYTES {
                return Err("response body exceeds proxy limit".to_string());
            }
            let mut buf = vec![0u8; len];
            reader
                .read_exact(&mut buf)
                .map_err(|e| format!("read response body failed: {e}"))?;
            body_bytes = buf;
        }
        None => {
            let mut limited = reader.take(MAX_RESPONSE_BODY_BYTES as u64 + 1);
            limited
                .read_to_end(&mut body_bytes)
                .map_err(|e| format!("read response body to EOF failed: {e}"))?;
            if body_bytes.len() > MAX_RESPONSE_BODY_BYTES {
                return Err("response body exceeds proxy limit".to_string());
            }
        }
    }
    Ok((status, String::from_utf8_lossy(&body_bytes).into_owned()))
}

/// Check whether `pid` exists on the local machine without requiring extra crates.
pub fn process_exists(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        use std::process::{Command, Stdio};
        // CREATE_NO_WINDOW = 0x08000000 so no console window flashes.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let filter = format!("PID eq {pid}");
        let out = {
            use std::os::windows::process::CommandExt;
            Command::new("tasklist")
                .args(["/NH", "/FO", "CSV", "/FI", &filter])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .output()
        };
        match out {
            Ok(o) if o.status.success() => {
                let text = String::from_utf8_lossy(&o.stdout);
                text.lines().any(|line| {
                    let mut cols = line.split(',').map(|c| c.trim_matches('"').trim());
                    let _name = cols.next();
                    cols.next().and_then(|p| p.parse::<u32>().ok()) == Some(pid)
                })
            }
            _ => true, // If tasklist itself cannot run, rely on TCP connect + token probe.
        }
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        true
    }
}
