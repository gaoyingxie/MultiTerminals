//! Loopback HTTP extension (`/v1/browser/*`) mounted on `mt_host::host_spi`.
//!
//! Reuses `OrchestrationService`'s loopback listener and constant-time Bearer
//! `MT_ORCH_TOKEN` authentication (401 on missing/invalid token), then applies
//! Bot-session gating, `host_spi::check_http_policy`, and request size bounds.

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

    fn check_bot_session_gate(&self, req: &Request) -> Result<(), (u16, String)> {
        if self.service.policy().allow_bot_sessions {
            return Ok(());
        }
        let has_bot_header = req
            .header("x-mt-bot-id")
            .or_else(|| req.header("x-mt-bot-session-id"))
            .is_some_and(|v| !v.trim().is_empty());
        if has_bot_header {
            let err = CdpPolicyError::BotSessionDenied;
            return Err((
                err.status_code(),
                json!({ "ok": false, "error": err.to_string() }).to_string(),
            ));
        }
        Ok(())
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
        let req = Request::from_parts(method, path, query, headers.clone(), body.to_vec());
        if !Self::is_browser_path(&req.path) {
            return None;
        }

        if let Err(denied) = self.check_bot_session_gate(&req) {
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

    fn check_http_policy(
        &self,
        _session_id: Option<&str>,
        _method: &str,
        _path: &str,
    ) -> Result<(), String> {
        Ok(())
    }
}
