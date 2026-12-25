//! Loopback HTTP extension (`/v1/browser/*`) mounted on `mt_host::host_spi`.
//!
//! Reuses `OrchestrationService`'s loopback listener and constant-time Bearer
//! `MT_ORCH_TOKEN` authentication (401 on missing/invalid token), then applies
//! Bot-session gating, `host_spi::check_http_policy`, and request size bounds.
//!
//! Bot-session gating is fail-closed: it combines explicit bot headers with the
//! server-maintained session identity registry (`MT_SESSION_ID` -> Bot ownership,
//! including inherited worker restrictions) and requires a verified non-bot
//! session for all `/v1/browser/*` operations other than `status` probing.

use std::collections::HashMap;
use std::sync::Arc;

use mt_host::host_spi::{self, HttpExtension};
use mt_host::loopback_http::Request;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::cdp_policy::CdpPolicyError;
use crate::cdp_protocol::{
    ClickRequest, EvalRequest, NavigateRequest, OpenRequest, ScreenshotRequest, SnapshotRequest,
    TypeRequest, MAX_HTTP_BODY_BYTES,
};
use crate::cdp_service::BrowserCdpService;

/// Session trust classification derived from headers plus server-side registries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionTrust {
    Bot,
    VerifiedNonBot,
    UnknownOrMissing,
}

/// `HttpExtension` routing `/v1/browser/*` requests to [`BrowserCdpService`].
pub struct BrowserHttpExtension {
    service: Arc<BrowserCdpService>,
}

impl BrowserHttpExtension {
    pub fn new(service: Arc<BrowserCdpService>) -> Self {
        Self { service }
    }

    pub fn service(&self) -> &Arc<BrowserCdpService> {
        &self.service
    }

    fn is_browser_path(path: &str) -> bool {
        path == "/v1/browser" || path.starts_with("/v1/browser/")
    }

    fn classify_session(
        req: &Request,
        bridge_verified_session: Option<&str>,
    ) -> SessionTrust {
        // 1. Explicit bot headers remain denied as before.
        let has_bot_header = req
            .header("x-mt-bot-id")
            .or_else(|| req.header("x-mt-bot-session-id"))
            .is_some_and(|v| !v.trim().is_empty());
        if has_bot_header {
            return SessionTrust::Bot;
        }

        // 2. Look up `x-mt-session-id` in the server-maintained session table and
        // the Bots plugin's own session-ownership registry (never client-asserted).
        let sid = req
            .header("x-mt-session-id")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(sid) = sid else {
            return match bridge_verified_session {
                Some("bot") => SessionTrust::Bot,
                _ => SessionTrust::UnknownOrMissing,
            };
        };
        if host_spi::is_bot_or_inherited_session(sid) {
            return SessionTrust::Bot;
        }
        if let Some(identity) = host_spi::session_bot_identity(sid) {
            return if identity.is_bot_restricted() {
                SessionTrust::Bot
            } else {
                SessionTrust::VerifiedNonBot
            };
        }

        // 3. Session id lives in another process (e.g. a worker spawned by
        // `--agent-host`): accept the bridge proxy's attestation only because it
        // arrived over the bridge-token-authenticated UI listener.
        match bridge_verified_session {
            Some("non-bot") => SessionTrust::VerifiedNonBot,
            Some("bot") => SessionTrust::Bot,
            _ => SessionTrust::UnknownOrMissing,
        }
    }

    fn bot_denied_pair() -> (u16, String) {
        let err = CdpPolicyError::BotSessionDenied;
        (
            err.status_code(),
            json!({ "ok": false, "error": err.to_string() }).to_string(),
        )
    }

    fn check_bot_session_gate(
        &self,
        req: &Request,
        bridge_verified_session: Option<&str>,
    ) -> Result<(), (u16, String)> {
        if self.service.policy().allow_bot_sessions {
            return Ok(());
        }
        match Self::classify_session(req, bridge_verified_session) {
            SessionTrust::Bot => Err(Self::bot_denied_pair()),
            SessionTrust::VerifiedNonBot => Ok(()),
            SessionTrust::UnknownOrMissing => {
                // `status` remains usable for bridge availability probing, but
                // every other operation requires a verified non-bot session id.
                if req.method == "GET" && req.path == "/v1/browser/status" {
                    return Ok(());
                }
                Err((
                    403,
                    json!({
                        "ok": false,
                        "error": format!(
                            "{} A registered non-bot x-mt-session-id is required.",
                            CdpPolicyError::BotSessionDenied
                        )
                    })
                    .to_string(),
                ))
            }
        }
    }

    fn dispatch_http_inner(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: &HashMap<String, String>,
        body: &[u8],
        bridge_verified_session: Option<&str>,
    ) -> Option<(u16, String)> {
        let req = Request::from_parts(method, path, query, headers.clone(), body.to_vec());
        if !Self::is_browser_path(&req.path) {
            return None;
        }

        // Return protocol-level 404 / 405 before session gating: unknown routes
        // and unsupported methods never touch page data and stay distinguishable.
        let known_route = matches!(
            req.path.as_str(),
            "/v1/browser/status"
                | "/v1/browser/open"
                | "/v1/browser/navigate"
                | "/v1/browser/snapshot"
                | "/v1/browser/click"
                | "/v1/browser/type"
                | "/v1/browser/eval"
                | "/v1/browser/console"
                | "/v1/browser/screenshot"
        );
        if !known_route {
            return Some((
                404,
                json!({ "ok": false, "error": format!("Unknown browser route: {}", req.path) })
                    .to_string(),
            ));
        }
        let method_allowed = match req.path.as_str() {
            "/v1/browser/snapshot" => matches!(req.method.as_str(), "GET" | "POST"),
            "/v1/browser/status" | "/v1/browser/console" => req.method == "GET",
            _ => req.method == "POST",
        };
        if !method_allowed {
            return Some((
                405,
                json!({
                    "ok": false,
                    "error": format!("Method {} not allowed for {}", req.method, req.path)
                })
                .to_string(),
            ));
        }

        if let Err(denied) = self.check_bot_session_gate(&req, bridge_verified_session) {
            return Some(denied);
        }

        let sid = req
            .header("x-mt-bot-session-id")
            .or_else(|| req.header("x-mt-session-id"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Err(reason) = host_spi::check_http_policy(sid, &req.method, &req.path) {
            return Some((403, json!({ "ok": false, "error": reason }).to_string()));
        }

        let response = match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/v1/browser/status") => self.service.handle_status(),
            ("POST", "/v1/browser/open") => match self.parse_optional_body::<OpenRequest>(&req.body, "open") {
                Ok(payload) => self.service.handle_open(payload),
                Err(err) => err,
            },
            ("POST", "/v1/browser/navigate") => match self.parse_body::<NavigateRequest>(&req.body, "navigate") {
                Ok(payload) => self.service.handle_navigate(payload),
                Err(err) => err,
            },
            ("GET", "/v1/browser/snapshot") => {
                let max_elements = req
                    .query_param("maxElements")
                    .and_then(|v| v.parse::<usize>().ok());
                self.service.handle_snapshot(SnapshotRequest { max_elements })
            }
            ("POST", "/v1/browser/snapshot") => {
                match self.parse_optional_body::<SnapshotRequest>(&req.body, "snapshot") {
                    Ok(payload) => self.service.handle_snapshot(payload),
                    Err(err) => err,
                }
            }
            ("POST", "/v1/browser/click") => match self.parse_body::<ClickRequest>(&req.body, "click") {
                Ok(payload) => self.service.handle_click(payload),
                Err(err) => err,
            },
            ("POST", "/v1/browser/type") => match self.parse_body::<TypeRequest>(&req.body, "type") {
                Ok(payload) => self.service.handle_type(payload),
                Err(err) => err,
            },
            ("POST", "/v1/browser/eval") => match self.parse_body::<EvalRequest>(&req.body, "eval") {
                Ok(payload) => self.service.handle_eval(payload),
                Err(err) => err,
            },
            ("GET", "/v1/browser/console") => {
                let limit = req.query_param("limit").and_then(|v| v.parse::<usize>().ok());
                let errors_only = req
                    .query_param("errorsOnly")
                    .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes"));
                self.service.handle_console(limit, errors_only)
            }
            ("POST", "/v1/browser/screenshot") => {
                match self.parse_optional_body::<ScreenshotRequest>(&req.body, "screenshot") {
                    Ok(payload) => self.service.handle_screenshot(payload),
                    Err(err) => err,
                }
            }
            (_, "/v1/browser/status"
                | "/v1/browser/open"
                | "/v1/browser/navigate"
                | "/v1/browser/snapshot"
                | "/v1/browser/click"
                | "/v1/browser/type"
                | "/v1/browser/eval"
                | "/v1/browser/console"
                | "/v1/browser/screenshot") => (
                405,
                json!({
                    "ok": false,
                    "error": format!("Method {} not allowed for {}", req.method, req.path)
                })
                .to_string(),
            ),
            _ => (
                404,
                json!({ "ok": false, "error": format!("Unknown browser route: {}", req.path) })
                    .to_string(),
            ),
        };
        Some(response)
    }

    /// Entry point for the dedicated UI loopback listener after it has already
    /// verified the bridge bearer token and run the UI-side policy checks.
    /// `bridge_verified_session` is derived from headers received ONLY on that
    /// authenticated listener (never accepted from unauthenticated callers).
    pub(crate) fn dispatch_http_from_bridge(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: &HashMap<String, String>,
        body: &[u8],
        bridge_verified_session: Option<&str>,
    ) -> Option<(u16, String)> {
        self.dispatch_http_inner(
            method,
            path,
            query,
            headers,
            body,
            bridge_verified_session,
        )
    }

    fn parse_body<T: DeserializeOwned>(&self, body: &[u8], label: &str) -> Result<T, (u16, String)> {
        if body.len() > MAX_HTTP_BODY_BYTES {
            return Err((
                413,
                json!({
                    "ok": false,
                    "error": format!("Request body exceeds maximum allowed size ({MAX_HTTP_BODY_BYTES} bytes).")
                })
                .to_string(),
            ));
        }
        serde_json::from_slice(body).map_err(|e| {
            (
                400,
                json!({ "ok": false, "error": format!("Invalid {label} JSON payload: {e}") })
                    .to_string(),
            )
        })
    }

    fn parse_optional_body<T: DeserializeOwned + Default>(
        &self,
        body: &[u8],
        label: &str,
    ) -> Result<T, (u16, String)> {
        if body.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(T::default());
        }
        self.parse_body(body, label)
    }
}

impl HttpExtension for BrowserHttpExtension {
    fn dispatch_http(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: &HashMap<String, String>,
        body: &[u8],
    ) -> Option<(u16, String)> {
        self.dispatch_http_inner(method, path, query, headers, body, None)
    }

    fn check_http_policy(
        &self,
        _session_id: Option<&str>,
        _method: &str,
        _path: &str,
    ) -> Result<(), String> {
        Ok(())
    }
}
