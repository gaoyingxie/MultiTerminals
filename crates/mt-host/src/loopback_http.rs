//! Lightweight zero-dependency loopback HTTP/1.1 router, parser, and JSON responder.
//!
//! Designed specifically for `127.0.0.1` local IPC bridges (such as orchestration and plugin
//! HTTP endpoints). Provides:
//! - Strict loopback binding (`127.0.0.1`)
//! - Bounded HTTP/1.1 request parsing (`Content-Length` + `Transfer-Encoding: chunked`)
//! - Constant-time `Authorization: Bearer <token>` authentication
//! - Path-parameter routing (`/v1/bots/:bot_id/items/:item_id`) with distinct 404 vs 405 responses
//! - Size-bounded JSON request body decoding and uniform JSON response serialization

use std::collections::HashMap;
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::crypto_rand::constant_time_eq;

/// Default maximum total size of the HTTP request line plus headers (16 KiB).
pub const DEFAULT_MAX_HEADER_BYTES: usize = 16 * 1024;
/// Default maximum HTTP request body size (1 MiB).
pub const DEFAULT_MAX_BODY_BYTES: usize = 1024 * 1024;
/// Default socket read/write timeout for loopback requests.
pub const DEFAULT_SOCKET_TIMEOUT: Duration = Duration::from_secs(10);

/// Size bounds enforced while reading HTTP requests from a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpLimits {
    pub max_header_bytes: usize,
    pub max_body_bytes: usize,
}

impl Default for HttpLimits {
    fn default() -> Self {
        Self {
            max_header_bytes: DEFAULT_MAX_HEADER_BYTES,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
        }
    }
}

/// Structured HTTP error converted into `{ "ok": false, "error": "<message>" }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpErr {
    pub status: u16,
    pub message: String,
}

impl HttpErr {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(401, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(403, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(404, message)
    }

    pub fn method_not_allowed(method: &str, path: &str) -> Self {
        Self::new(405, format!("method {method} not allowed for {path}"))
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(409, message)
    }

    pub fn payload_too_large(message: impl Into<String>) -> Self {
        Self::new(413, message)
    }

    pub fn too_many_requests(message: impl Into<String>) -> Self {
        Self::new(429, message)
    }

    pub fn headers_too_large(message: impl Into<String>) -> Self {
        Self::new(431, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(500, message)
    }

    pub fn into_response(self) -> Response {
        Response::error(self.status, self.message)
    }
}

impl fmt::Display for HttpErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HTTP {}: {}", self.status, self.message)
    }
}

impl std::error::Error for HttpErr {}

/// Parsed loopback HTTP request passed to route handlers.
#[derive(Debug, Clone)]
pub struct Request {
    /// Uppercase HTTP method (e.g. `"GET"`, `"POST"`).
    pub method: String,
    /// Original request target including any query string.
    pub raw_target: String,
    /// Normalized path without query string or trailing slash (root stays `"/"`).
    pub path: String,
    /// Raw query string without leading `?`.
    pub query: String,
    /// Lowercased header map.
    pub headers: HashMap<String, String>,
    /// Extracted `:param` path parameters populated by [`Router::dispatch`].
    pub params: HashMap<String, String>,
    /// Raw request body bytes.
    pub body: Vec<u8>,
}

impl Request {
    /// Construct a request from a raw target (which may include `?query`).
    pub fn new(
        method: impl Into<String>,
        raw_target: impl Into<String>,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    ) -> Self {
        let raw_target = raw_target.into();
        let (raw_path, raw_query) = match raw_target.split_once('?') {
            Some((p, q)) => (p, q),
            None => (raw_target.as_str(), ""),
        };
        Self::from_parts(method, raw_path, raw_query, headers, body)
    }

    /// Construct a request when path and query have already been split.
    pub fn from_parts(
        method: impl Into<String>,
        path: &str,
        query: &str,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    ) -> Self {
        let (path_only, embedded_query) = match path.split_once('?') {
            Some((p, q)) => (p, q),
            None => (path, ""),
        };
        let normalized_path = normalize_path(path_only);
        let effective_query = if query.is_empty() {
            embedded_query.trim_start_matches('?')
        } else {
            query.trim_start_matches('?')
        };
        let raw_target = if effective_query.is_empty() {
            normalized_path.clone()
        } else {
            format!("{normalized_path}?{effective_query}")
        };
        let lowered_headers = headers
            .into_iter()
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v))
            .collect();

        Self {
            method: method.into().trim().to_ascii_uppercase(),
            raw_target,
            path: normalized_path,
            query: effective_query.to_string(),
            headers: lowered_headers,
            params: HashMap::new(),
            body,
        }
    }

    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        let key = name.to_ascii_lowercase();
        self.headers.get(&key).map(String::as_str)
    }

    /// Look up a route `:param` captured during dispatch.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.get(name).map(String::as_str)
    }

    /// Look up the first query parameter matching `key`, percent-decoded.
    pub fn query_param(&self, key: &str) -> Option<String> {
        for pair in self.query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if k == key {
                return Some(percent_decode(v));
            }
        }
        None
    }

    /// Parse all query parameters as `(key, value)` pairs with percent-decoding.
    pub fn query_params(&self) -> Vec<(String, String)> {
        self.query
            .split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                (percent_decode(k), percent_decode(v))
            })
            .collect()
    }

    /// Extract the bearer token from `Authorization: Bearer <token>`, if present and non-empty.
    pub fn bearer_token(&self) -> Option<&str> {
        let auth = self.header("authorization")?.trim();
        let (scheme, rest) = auth.split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("bearer") {
            return None;
        }
        let token = rest.trim();
        if token.is_empty() {
            None
        } else {
            Some(token)
        }
    }

    /// Verify `Authorization: Bearer <token>` against `expected` in constant time.
    pub fn verify_bearer_token(&self, expected: &str) -> Result<(), HttpErr> {
        if expected.is_empty() {
            return Err(HttpErr::unauthorized("server bearer token is not configured"));
        }
        let Some(auth) = self.header("authorization") else {
            return Err(HttpErr::unauthorized("missing Authorization header"));
        };
        let Some(provided) = self.bearer_token() else {
            let _ = auth;
            return Err(HttpErr::unauthorized("expected Bearer token"));
        };
        if !constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
            return Err(HttpErr::unauthorized("invalid bearer token"));
        }
        Ok(())
    }

    /// Parse the request body as JSON enforcing [`DEFAULT_MAX_BODY_BYTES`].
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, HttpErr> {
        self.json_with_limit(DEFAULT_MAX_BODY_BYTES)
    }

    /// Parse the request body as JSON enforcing an explicit `max_bytes` ceiling.
    pub fn json_with_limit<T: DeserializeOwned>(&self, max_bytes: usize) -> Result<T, HttpErr> {
        if self.body.len() > max_bytes {
            return Err(HttpErr::payload_too_large(format!(
                "request body exceeds limit of {max_bytes} bytes"
            )));
        }
        if self.body.is_empty() {
            return Err(HttpErr::bad_request("request body is empty"));
        }
        serde_json::from_slice(&self.body)
            .map_err(|err| HttpErr::bad_request(format!("invalid JSON body: {err}")))
    }
}

/// JSON HTTP response produced by a handler or error path.
#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    pub status: u16,
    pub body: Value,
    pub headers: Vec<(String, String)>,
}

impl Response {
    pub fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            body,
            headers: Vec::new(),
        }
    }

    pub fn ok(body: Value) -> Self {
        Self::json(200, body)
    }

    pub fn created(body: Value) -> Self {
        Self::json(201, body)
    }

    pub fn error(status: u16, message: impl Into<String>) -> Self {
        Self::json(status, json!({ "ok": false, "error": message.into() }))
    }

    pub fn from_err(err: HttpErr) -> Self {
        err.into_response()
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Serialize the JSON body to a compact UTF-8 string.
    pub fn body_string(&self) -> String {
        self.body.to_string()
    }

    /// Write a complete HTTP/1.1 response with `Content-Type: application/json; charset=utf-8`.
    pub fn write_to<W: Write>(&self, writer: &mut W) -> std::io::Result<()> {
        let payload = serde_json::to_vec(&self.body).unwrap_or_else(|_| b"{}".to_vec());
        let reason = status_reason(self.status);
        let mut head = format!(
            "HTTP/1.1 {} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n",
            self.status,
            payload.len()
        );
        for (name, value) in &self.headers {
            if !name.contains(['\r', '\n']) && !value.contains(['\r', '\n']) {
                head.push_str(name);
                head.push_str(": ");
                head.push_str(value);
                head.push_str("\r\n");
            }
        }
        head.push_str("\r\n");
        writer.write_all(head.as_bytes())?;
        writer.write_all(&payload)?;
        writer.flush()
    }
}

/// Bind a TCP listener strictly on `127.0.0.1:<port>` (pass `0` for an ephemeral port).
pub fn bind_loopback(port: u16) -> std::io::Result<TcpListener> {
    TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
}

/// Standard HTTP reason phrase for status codes used by loopback endpoints.
pub const fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// Decode a URL percent-encoded query or path component (`+` decodes as space).
pub fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Read and parse one HTTP/1.1 request from `stream`, enforcing [`HttpLimits`].
pub fn read_request<R: Read>(stream: &mut R, limits: &HttpLimits) -> Result<Request, HttpErr> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    let n = read_bounded_line(&mut reader, limits.max_header_bytes, &mut request_line)
        .map_err(|err| map_line_err(err, 431, "request headers too large"))?;
    if n == 0 {
        return Err(HttpErr::bad_request("empty request"));
    }

    let mut parts = request_line
        .trim_end_matches(&['\r', '\n'][..])
        .split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| HttpErr::bad_request("missing HTTP method"))?
        .to_ascii_uppercase();
    let target = parts
        .next()
        .ok_or_else(|| HttpErr::bad_request("missing request path"))?
        .to_string();

    let mut headers = HashMap::new();
    let mut header_bytes = n;
    loop {
        let remaining = limits.max_header_bytes.saturating_sub(header_bytes);
        if remaining == 0 {
            return Err(HttpErr::headers_too_large("request headers too large"));
        }
        let mut line = String::new();
        let read = read_bounded_line(&mut reader, remaining, &mut line)
            .map_err(|err| map_line_err(err, 431, "request headers too large"))?;
        if read == 0 {
            break;
        }
        header_bytes += read;
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), val.trim().to_string());
        }
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));

    let body = if is_chunked {
        read_chunked_body(&mut reader, limits.max_body_bytes)?
    } else if let Some(len_str) = headers.get("content-length") {
        let len: usize = len_str
            .parse()
            .map_err(|_| HttpErr::bad_request("invalid Content-Length"))?;
        if len > limits.max_body_bytes {
            return Err(HttpErr::payload_too_large("request body too large"));
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|err| HttpErr::bad_request(format!("incomplete request body: {err}")))?;
        buf
    } else {
        Vec::new()
    };

    Ok(Request::new(method, target, headers, body))
}

enum LineReadError {
    TooLong,
    Io(std::io::Error),
}

fn map_line_err(err: LineReadError, status: u16, too_long_msg: &str) -> HttpErr {
    match err {
        LineReadError::TooLong => HttpErr::new(status, too_long_msg),
        LineReadError::Io(io_err) => HttpErr::bad_request(format!("failed to read request: {io_err}")),
    }
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
    out: &mut String,
) -> Result<usize, LineReadError> {
    let mut raw = Vec::new();
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf().map_err(LineReadError::Io)?;
        if available.is_empty() {
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total.saturating_add(take) > max_bytes {
                return Err(LineReadError::TooLong);
            }
            raw.extend_from_slice(&available[..take]);
            reader.consume(take);
            total += take;
            break;
        }
        let take = available.len();
        if total.saturating_add(take) > max_bytes {
            return Err(LineReadError::TooLong);
        }
        raw.extend_from_slice(available);
        reader.consume(take);
        total += take;
    }
    let text = String::from_utf8(raw).map_err(|_| {
        LineReadError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid UTF-8 in HTTP header",
        ))
    })?;
    out.push_str(&text);
    Ok(total)
}

fn read_chunked_body<R: BufRead>(reader: &mut R, max_body_bytes: usize) -> Result<Vec<u8>, HttpErr> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let read = read_bounded_line(reader, 1024, &mut size_line)
            .map_err(|err| map_line_err(err, 400, "chunk size header too long"))?;
        if read == 0 {
            return Err(HttpErr::bad_request("unexpected EOF in chunked body"));
        }
        let size_hex = size_line
            .trim()
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| HttpErr::bad_request("invalid chunk size"))?;
        if size == 0 {
            let mut trailer = String::new();
            let _ = read_bounded_line(reader, 1024, &mut trailer);
            break;
        }
        if out.len().saturating_add(size) > max_body_bytes {
            return Err(HttpErr::payload_too_large("chunked body too large"));
        }
        let start = out.len();
        out.resize(start + size, 0);
        reader
            .read_exact(&mut out[start..])
            .map_err(|err| HttpErr::bad_request(format!("incomplete chunk payload: {err}")))?;
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .map_err(|err| HttpErr::bad_request(format!("missing chunk CRLF: {err}")))?;
        if crlf != *b"\r\n" {
            return Err(HttpErr::bad_request("malformed chunk terminator"));
        }
    }
    Ok(out)
}

type RouteHandler<S> = Box<dyn Fn(&S, &Request) -> Result<Response, HttpErr> + Send + Sync>;
type BeforeHook<S> = Box<dyn Fn(&S, &Request) -> Result<(), HttpErr> + Send + Sync>;

#[derive(Debug, Clone)]
enum PathSegment {
    Literal(String),
    Param(String),
}

struct RouteEntry<S> {
    method: String,
    segments: Vec<PathSegment>,
    handler: RouteHandler<S>,
}

/// Lightweight loopback HTTP router parameterized over shared handler state `S`.
pub struct Router<S> {
    bearer_token: Option<String>,
    before_hooks: Vec<BeforeHook<S>>,
    routes: Vec<RouteEntry<S>>,
}

impl<S> Default for Router<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S> Router<S> {
    pub fn new() -> Self {
        Self {
            bearer_token: None,
            before_hooks: Vec::new(),
            routes: Vec::new(),
        }
    }

    /// Require `Authorization: Bearer <token>` on every dispatched request, verified in
    /// constant time.
    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.bearer_token = Some(token.into());
        self
    }

    /// Register a pre-dispatch hook (such as an execution-policy or caller-header gate).
    /// Hooks run in registration order after bearer-token verification and before handlers.
    pub fn before(
        mut self,
        hook: impl Fn(&S, &Request) -> Result<(), HttpErr> + Send + Sync + 'static,
    ) -> Self {
        self.before_hooks.push(Box::new(hook));
        self
    }

    /// Register a handler for `(method, pattern)`.
    ///
    /// Pattern segments prefixed with `:` capture URL path parameters (e.g.
    /// `"/v1/bots/:bot_id/items/:item_id"`).
    pub fn route(
        mut self,
        method: &str,
        pattern: &str,
        handler: impl Fn(&S, &Request) -> Result<Response, HttpErr> + Send + Sync + 'static,
    ) -> Self {
        self.routes.push(RouteEntry {
            method: method.trim().to_ascii_uppercase(),
            segments: compile_pattern(pattern),
            handler: Box::new(handler),
        });
        self
    }

    pub fn get(
        self,
        pattern: &str,
        handler: impl Fn(&S, &Request) -> Result<Response, HttpErr> + Send + Sync + 'static,
    ) -> Self {
        self.route("GET", pattern, handler)
    }

    pub fn post(
        self,
        pattern: &str,
        handler: impl Fn(&S, &Request) -> Result<Response, HttpErr> + Send + Sync + 'static,
    ) -> Self {
        self.route("POST", pattern, handler)
    }

    pub fn put(
        self,
        pattern: &str,
        handler: impl Fn(&S, &Request) -> Result<Response, HttpErr> + Send + Sync + 'static,
    ) -> Self {
        self.route("PUT", pattern, handler)
    }

    pub fn patch(
        self,
        pattern: &str,
        handler: impl Fn(&S, &Request) -> Result<Response, HttpErr> + Send + Sync + 'static,
    ) -> Self {
        self.route("PATCH", pattern, handler)
    }

    pub fn delete(
        self,
        pattern: &str,
        handler: impl Fn(&S, &Request) -> Result<Response, HttpErr> + Send + Sync + 'static,
    ) -> Self {
        self.route("DELETE", pattern, handler)
    }

    /// Dispatch a parsed [`Request`] through authentication, hooks, and matching routes.
    pub fn dispatch(&self, state: &S, mut req: Request) -> Response {
        if let Some(expected) = self.bearer_token.as_deref() {
            if let Err(err) = req.verify_bearer_token(expected) {
                return err.into_response();
            }
        }

        for hook in &self.before_hooks {
            if let Err(err) = hook(state, &req) {
                return err.into_response();
            }
        }

        let req_segments = split_path_segments(&req.path);
        let mut allowed_methods: Vec<&str> = Vec::new();

        for entry in &self.routes {
            if let Some(params) = match_segments(&entry.segments, &req_segments) {
                if entry.method == req.method {
                    req.params = params;
                    return match (entry.handler)(state, &req) {
                        Ok(resp) => resp,
                        Err(err) => err.into_response(),
                    };
                }
                if !allowed_methods.contains(&entry.method.as_str()) {
                    allowed_methods.push(entry.method.as_str());
                }
            }
        }

        if !allowed_methods.is_empty() {
            return HttpErr::method_not_allowed(&req.method, &req.path)
                .into_response()
                .with_header("Allow", allowed_methods.join(", "));
        }

        let mut msg = format!("unknown route: {} {}", req.method, req.path);
        if req.path == "/v1/browser" || req.path.starts_with("/v1/browser/") {
            msg.push_str(
                " (this MultiTerminals build has no browser bridge; update the app to use mt-browser)",
            );
        }
        HttpErr::not_found(msg).into_response()
    }

    /// Read one HTTP/1.1 request from `stream`, dispatch it, and write the JSON response.
    pub fn handle_stream(&self, state: &S, stream: &mut TcpStream, limits: &HttpLimits) {
        let _ = stream.set_read_timeout(Some(DEFAULT_SOCKET_TIMEOUT));
        let _ = stream.set_write_timeout(Some(DEFAULT_SOCKET_TIMEOUT));
        let response = match read_request(stream, limits) {
            Ok(req) => self.dispatch(state, req),
            Err(err) => err.into_response(),
        };
        let _ = response.write_to(stream);
    }
}

fn normalize_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return "/".to_string();
    }
    let without_trailing = trimmed.trim_end_matches('/');
    if without_trailing.is_empty() {
        return "/".to_string();
    }
    if without_trailing.starts_with('/') {
        without_trailing.to_string()
    } else {
        format!("/{without_trailing}")
    }
}

fn split_path_segments(path: &str) -> Vec<&str> {
    path.trim_matches('/')
        .split('/')
        .filter(|seg| !seg.is_empty())
        .collect()
}

fn compile_pattern(pattern: &str) -> Vec<PathSegment> {
    let normalized = normalize_path(pattern);
    split_path_segments(&normalized)
        .into_iter()
        .map(|seg| {
            if let Some(name) = seg.strip_prefix(':') {
                PathSegment::Param(name.to_string())
            } else {
                PathSegment::Literal(seg.to_string())
            }
        })
        .collect()
}

fn match_segments(
    pattern: &[PathSegment],
    actual: &[&str],
) -> Option<HashMap<String, String>> {
    if pattern.len() != actual.len() {
        return None;
    }
    let mut params = HashMap::new();
    for (pat, act) in pattern.iter().zip(actual.iter()) {
        match pat {
            PathSegment::Literal(lit) => {
                if lit != act {
                    return None;
                }
            }
            PathSegment::Param(name) => {
                params.insert(name.clone(), percent_decode(act));
            }
        }
    }
    Some(params)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::io::Cursor;
    use std::sync::Arc;
    use std::thread;

    #[derive(Debug, Deserialize, PartialEq, Eq)]
    struct EchoBody {
        text: String,
    }

    #[test]
    fn router_matches_static_and_param_routes_and_distinguishes_404_vs_405() {
        let router: Router<()> = Router::new()
            .get("/v1/health", |_, _| Ok(Response::ok(json!({ "ok": true }))))
            .get("/v1/bots/:bot_id/items/:item_id", |_, req| {
                Ok(Response::ok(json!({
                    "ok": true,
                    "bot": req.param("bot_id"),
                    "item": req.param("item_id"),
                    "filter": req.query_param("status"),
                })))
            })
            .post("/v1/bots/:bot_id/items/:item_id", |_, req| {
                let body: EchoBody = req.json()?;
                Ok(Response::created(json!({
                    "ok": true,
                    "bot": req.param("bot_id"),
                    "text": body.text,
                })))
            });

        let health = router.dispatch(&(), Request::new("GET", "/v1/health/", HashMap::new(), vec![]));
        assert_eq!(health.status, 200);
        assert_eq!(health.body["ok"], json!(true));

        let item = router.dispatch(
            &(),
            Request::new(
                "GET",
                "/v1/bots/bot%201/items/itm_42?status=in+progress&extra=1",
                HashMap::new(),
                vec![],
            ),
        );
        assert_eq!(item.status, 200);
        assert_eq!(item.body["bot"], json!("bot 1"));
        assert_eq!(item.body["item"], json!("itm_42"));
        assert_eq!(item.body["filter"], json!("in progress"));

        let created = router.dispatch(
            &(),
            Request::new(
                "POST",
                "/v1/bots/b1/items/i2",
                HashMap::new(),
                br#"{"text":"hello"}"#.to_vec(),
            ),
        );
        assert_eq!(created.status, 201);
        assert_eq!(created.body["text"], json!("hello"));

        let method_err = router.dispatch(
            &(),
            Request::new("DELETE", "/v1/bots/b1/items/i2", HashMap::new(), vec![]),
        );
        assert_eq!(method_err.status, 405);
        assert!(method_err
            .headers
            .iter()
            .any(|(k, v)| k == "Allow" && v.contains("GET") && v.contains("POST")));

        let not_found = router.dispatch(
            &(),
            Request::new("GET", "/v1/missing", HashMap::new(), vec![]),
        );
        assert_eq!(not_found.status, 404);
        assert_eq!(not_found.body["ok"], json!(false));
    }

    #[test]
    fn router_enforces_bearer_auth_and_before_hooks() {
        let router: Router<&str> = Router::new()
            .with_bearer_token("secret-token-123")
            .before(|_, req| {
                if req.header("x-mt-policy") == Some("deny") {
                    return Err(HttpErr::forbidden("blocked by execution policy"));
                }
                Ok(())
            })
            .get("/v1/secret", |state, _| {
                Ok(Response::ok(json!({ "ok": true, "state": state })))
            });

        // Missing header -> 401
        let no_auth = router.dispatch(&"ok", Request::new("GET", "/v1/secret", HashMap::new(), vec![]));
        assert_eq!(no_auth.status, 401);

        // Wrong scheme -> 401
        let mut h = HashMap::new();
        h.insert("Authorization".into(), "Basic abc".into());
        let bad_scheme = router.dispatch(&"ok", Request::new("GET", "/v1/secret", h, vec![]));
        assert_eq!(bad_scheme.status, 401);

        // Wrong token -> 401
        let mut h = HashMap::new();
        h.insert("Authorization".into(), "Bearer wrong-token".into());
        let bad_token = router.dispatch(&"ok", Request::new("GET", "/v1/secret", h, vec![]));
        assert_eq!(bad_token.status, 401);

        // Valid token but blocked by policy hook -> 403
        let mut h = HashMap::new();
        h.insert("Authorization".into(), "Bearer secret-token-123".into());
        h.insert("X-MT-Policy".into(), "deny".into());
        let blocked = router.dispatch(&"ok", Request::new("GET", "/v1/secret", h, vec![]));
        assert_eq!(blocked.status, 403);

        // Valid token & allowed -> 200
        let mut h = HashMap::new();
        h.insert("Authorization".into(), "bearer secret-token-123".into());
        let ok = router.dispatch(&"live", Request::new("GET", "/v1/secret", h, vec![]));
        assert_eq!(ok.status, 200);
        assert_eq!(ok.body["state"], json!("live"));
    }

    #[test]
    fn json_body_parser_rejects_empty_malformed_and_oversized_payloads() {
        let empty = Request::new("POST", "/v1/x", HashMap::new(), vec![]);
        assert_eq!(empty.json::<EchoBody>().unwrap_err().status, 400);

        let malformed = Request::new("POST", "/v1/x", HashMap::new(), b"{bad".to_vec());
        assert_eq!(malformed.json::<EchoBody>().unwrap_err().status, 400);

        let big = Request::new("POST", "/v1/x", HashMap::new(), br#"{"text":"0123456789"}"#.to_vec());
        assert_eq!(big.json_with_limit::<EchoBody>(8).unwrap_err().status, 413);
        assert_eq!(
            big.json_with_limit::<EchoBody>(64).unwrap(),
            EchoBody {
                text: "0123456789".into()
            }
        );
    }

    #[test]
    fn read_request_handles_content_length_chunked_and_limit_rejections() {
        let limits = HttpLimits {
            max_header_bytes: 128,
            max_body_bytes: 32,
        };

        // Valid Content-Length request
        let raw = b"POST /v1/echo?a=1 HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 13\r\n\r\n{\"text\":\"hi\"}";
        let req = read_request(&mut Cursor::new(&raw[..]), &limits).unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/v1/echo");
        assert_eq!(req.query_param("a").as_deref(), Some("1"));
        assert_eq!(req.body, br#"{"text":"hi"}"#);

        // Valid chunked request
        let chunked = b"POST /v1/echo HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"text\"\r\n6\r\n:\"ok\"}\r\n0\r\n\r\n";
        let req = read_request(&mut Cursor::new(&chunked[..]), &limits).unwrap();
        assert_eq!(req.body, br#"{"text":"ok"}"#);

        // Oversized Content-Length -> 413
        let too_big = b"POST /v1/echo HTTP/1.1\r\nContent-Length: 64\r\n\r\n";
        assert_eq!(
            read_request(&mut Cursor::new(&too_big[..]), &limits)
                .unwrap_err()
                .status,
            413
        );

        // Oversized chunked payload -> 413
        let chunk_big = format!(
            "POST /v1/echo HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n21\r\n{}\r\n0\r\n\r\n",
            "a".repeat(33)
        );
        assert_eq!(
            read_request(&mut Cursor::new(chunk_big.as_bytes()), &limits)
                .unwrap_err()
                .status,
            413
        );

        // Oversized headers -> 431
        let huge_header = format!("GET / HTTP/1.1\r\nX-Big: {}\r\n\r\n", "x".repeat(200));
        assert_eq!(
            read_request(&mut Cursor::new(huge_header.as_bytes()), &limits)
                .unwrap_err()
                .status,
            431
        );
    }

    #[test]
    fn loopback_tcp_roundtrip_serves_authenticated_json_over_localhost() {
        let listener = bind_loopback(0).unwrap();
        let addr = listener.local_addr().unwrap();
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);

        let router = Arc::new(
            Router::<()>::new()
                .with_bearer_token("tok_local")
                .post("/v1/ping/:who", |_, req| {
                    let body: EchoBody = req.json()?;
                    Ok(Response::ok(json!({
                        "ok": true,
                        "who": req.param("who"),
                        "echo": body.text,
                    })))
                }),
        );

        let server_router = Arc::clone(&router);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            server_router.handle_stream(&(), &mut stream, &HttpLimits::default());
        });

        let mut client = TcpStream::connect(addr).unwrap();
        let payload = br#"{"text":"pong"}"#;
        let wire = format!(
            "POST /v1/ping/alice HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer tok_local\r\nContent-Length: {}\r\n\r\n",
            payload.len()
        );
        client.write_all(wire.as_bytes()).unwrap();
        client.write_all(payload).unwrap();
        client.flush().unwrap();

        let mut raw_resp = String::new();
        client.read_to_string(&mut raw_resp).unwrap();
        server.join().unwrap();

        let (head, body) = raw_resp.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200 OK"), "unexpected head: {head}");
        let parsed: Value = serde_json::from_str(body).unwrap();
        assert_eq!(parsed["ok"], json!(true));
        assert_eq!(parsed["who"], json!("alice"));
        assert_eq!(parsed["echo"], json!("pong"));
    }

    #[test]
    fn browser_route_404_includes_upgrade_hint_while_other_routes_stay_plain() {
        let router = Router::<()>::new();
        let browser_req = Request::new("GET", "/v1/browser/status", HashMap::new(), Vec::new());
        let browser_resp = router.dispatch(&(), browser_req);
        assert_eq!(browser_resp.status, 404);
        let body = browser_resp.body.to_string();
        assert!(body.contains("unknown route: GET /v1/browser/status"));
        assert!(body.contains("this MultiTerminals build has no browser bridge; update the app to use mt-browser"));

        let other_req = Request::new("GET", "/v1/other", HashMap::new(), Vec::new());
        let other_resp = router.dispatch(&(), other_req);
        assert_eq!(other_resp.status, 404);
        let other_body = other_resp.body.to_string();
        assert!(!other_body.contains("has no browser bridge"));
    }
}
