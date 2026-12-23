//! Core CDP agent bridge service backed by an injectable [`CdpTransport`].
//!
//! Enforces fail-closed URL/host/method policies, bounded inputs and responses,
//! single-step command serialization with backpressure (429), and structured
//! post-action `effects` (incremental consoleErrors + httpErrors).

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use image::{ImageFormat, ImageReader};
use mt_host::fs_atomic::atomic_write;
use mt_host::lock::LockOrRecover;
use serde_json::{json, Value};

use crate::capture::{
    build_cdp_capture_params, decode_cdp_screenshot_png, validate_and_cap_png,
};
use crate::cdp_policy::{
    resolve_screenshot_path, validate_cdp_method, validate_cdp_url, BrowserCdpPolicy,
};
use crate::cdp_protocol::{
    serialize_capped_json_with_status, CdpTransport, ClickRequest, EvalRequest, NavigateRequest, OpenRequest,
    ScreenshotRequest, SnapshotRequest, TypeRequest, DEFAULT_ACTION_SETTLE_MS,
    DEFAULT_COMMAND_TIMEOUT_MS, DEFAULT_CONSOLE_LIMIT, DEFAULT_NAV_WAIT_MS,
    DEFAULT_SNAPSHOT_ELEMENTS, MAX_COMMAND_TIMEOUT_MS, MAX_CONSOLE_LIMIT, MAX_EVAL_EXPR_LEN,
    MAX_QUEUED_COMMANDS, MAX_RESPONSE_BYTES, MAX_SCREENSHOT_BYTES, MAX_SELECTOR_LEN,
    MAX_SNAPSHOT_ELEMENTS, MAX_TYPE_TEXT_LEN, MAX_WAIT_MS,
};
use crate::cdp_scripts::{
    build_click_expression, build_runtime_eval_params, build_snapshot_expression,
    build_type_expression, extract_eval_result,
};

/// Structured HTTP error produced by [`BrowserCdpService`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeError {
    pub status: u16,
    pub message: String,
}

impl BridgeError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }

    pub fn to_json_pair(&self) -> (u16, String) {
        (
            self.status,
            json!({ "ok": false, "error": self.message }).to_string(),
        )
    }
}

/// Stateful, thread-safe coordinator for `/v1/browser/*` operations.
pub struct BrowserCdpService {
    transport: Arc<dyn CdpTransport>,
    policy: BrowserCdpPolicy,
    screenshots_dir: PathBuf,
    command_timeout: Duration,
    max_response_bytes: usize,
    in_flight: AtomicUsize,
    step_lock: Mutex<()>,
    screenshot_seq: AtomicU64,
}

struct QueuePermit<'a>(&'a AtomicUsize);

impl Drop for QueuePermit<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl BrowserCdpService {
    pub fn new(
        transport: Arc<dyn CdpTransport>,
        policy: BrowserCdpPolicy,
        screenshots_dir: PathBuf,
    ) -> Self {
        Self {
            transport,
            policy,
            screenshots_dir,
            command_timeout: Duration::from_millis(DEFAULT_COMMAND_TIMEOUT_MS),
            max_response_bytes: MAX_RESPONSE_BYTES,
            in_flight: AtomicUsize::new(0),
            step_lock: Mutex::new(()),
            screenshot_seq: AtomicU64::new(1),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        let clamped_ms = (timeout.as_millis() as u64).clamp(50, MAX_COMMAND_TIMEOUT_MS);
        self.command_timeout = Duration::from_millis(clamped_ms);
        self
    }

    pub fn with_max_response_bytes(mut self, max_bytes: usize) -> Self {
        self.max_response_bytes = max_bytes.max(512);
        self
    }

    pub fn policy(&self) -> &BrowserCdpPolicy {
        &self.policy
    }

    fn acquire_queue_permit(&self) -> Result<QueuePermit<'_>, BridgeError> {
        let prev = self.in_flight.fetch_add(1, Ordering::AcqRel);
        if prev >= MAX_QUEUED_COMMANDS {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            return Err(BridgeError::new(
                429,
                "Browser bridge is busy (too many concurrent commands); retry shortly.",
            ));
        }
        Ok(QueuePermit(&self.in_flight))
    }

    fn require_ready_allowed_page(&self) -> Result<String, BridgeError> {
        let status = self.transport.status();
        if !status.open {
            return Err(BridgeError::new(
                409,
                "Browser window is not open. Call `open <url>` or `navigate <url>` first.",
            ));
        }
        if let Some(fallback) = status.fallback {
            return Err(BridgeError::new(
                503,
                format!("Browser WebView2 is unavailable: {fallback}"),
            ));
        }
        if !status.webview_ready {
            return Err(BridgeError::new(
                409,
                "Browser WebView2 is not ready yet. Navigate to a localhost URL first.",
            ));
        }
        let Some(current_url) = status.url.as_deref() else {
            return Err(BridgeError::new(
                409,
                "Browser has no active page loaded. Call `navigate <url>` first.",
            ));
        };
        validate_cdp_url(current_url, &self.policy)
            .map_err(|e| BridgeError::new(e.status_code(), format!("Current page blocked: {e}")))
    }

    fn invoke_cdp(&self, method: &str, params_json: &str) -> Result<String, BridgeError> {
        validate_cdp_method(method)
            .map_err(|e| BridgeError::new(e.status_code(), e.to_string()))?;
        self.transport
            .call_cdp(method, params_json, self.command_timeout)
            .map_err(|msg| {
                let status = if msg.to_ascii_lowercase().contains("timed out") {
                    504
                } else {
                    502
                };
                BridgeError::new(status, msg)
            })
    }

    fn finish_json(&self, value: Value) -> (u16, String) {
        self.finish_json_status(200, value)
    }

    fn finish_json_status(&self, status: u16, value: Value) -> (u16, String) {
        serialize_capped_json_with_status(status, value, self.max_response_bytes)
    }
    pub fn handle_status(&self) -> (u16, String) {
        let status = self.transport.status();
        self.finish_json(json!({
            "ok": true,
            "open": status.open,
            "webviewReady": status.webview_ready,
            "url": status.url,
            "title": status.title,
            "loading": status.loading,
            "fallback": status.fallback,
            "unreadErrors": status.unread_errors,
            "consoleErrorCount": status.console_error_count,
            "httpErrorCount": status.http_error_count,
            "policy": {
                "localhostOnly": self.policy.localhost_only,
                "allowBotSessions": self.policy.allow_bot_sessions,
            }
        }))
    }

    fn run_serialized(&self, f: impl FnOnce() -> (u16, String)) -> (u16, String) {
        let _permit = match self.acquire_queue_permit() {
            Ok(p) => p,
            Err(e) => return e.to_json_pair(),
        };
        let _step = self.step_lock.lock_or_recover();
        f()
    }

    fn validate_selector<'a>(&self, raw: &'a str) -> Result<&'a str, BridgeError> {
        let selector = raw.trim();
        if selector.is_empty() {
            return Err(BridgeError::new(400, "Missing required selector."));
        }
        if selector.len() > MAX_SELECTOR_LEN {
            return Err(BridgeError::new(
                400,
                format!("Selector exceeds maximum length of {MAX_SELECTOR_LEN} bytes."),
            ));
        }
        Ok(selector)
    }

    pub fn handle_open(&self, req: OpenRequest) -> (u16, String) {
        self.run_serialized(|| {
            let validated_url = match req.url.as_deref() {
                Some(raw) => match validate_cdp_url(raw, &self.policy) {
                    Ok(url) => Some(url),
                    Err(e) => return BridgeError::new(e.status_code(), e.to_string()).to_json_pair(),
                },
                None => None,
            };
            let wait_ms = req.wait_ms.unwrap_or(DEFAULT_NAV_WAIT_MS).min(MAX_WAIT_MS);
            let cursor = self.transport.effects_cursor();
            let status = match self.transport.open_or_navigate(
                validated_url.as_deref(),
                wait_ms,
                self.command_timeout,
            ) {
                Ok(s) => s,
                Err(msg) => return BridgeError::new(502, msg).to_json_pair(),
            };
            let effects = self.transport.collect_effects(cursor, 0, self.command_timeout);
            self.finish_json(json!({
                "ok": true,
                "open": status.open,
                "webviewReady": status.webview_ready,
                "url": status.url,
                "title": status.title,
                "loading": status.loading,
                "effects": effects,
            }))
        })
    }

    pub fn handle_navigate(&self, req: NavigateRequest) -> (u16, String) {
        self.run_serialized(|| {
            let validated_url = match validate_cdp_url(&req.url, &self.policy) {
                Ok(url) => url,
                Err(e) => return BridgeError::new(e.status_code(), e.to_string()).to_json_pair(),
            };
            let wait_ms = req.wait_ms.unwrap_or(DEFAULT_NAV_WAIT_MS).min(MAX_WAIT_MS);
            let cursor = self.transport.effects_cursor();
            let status = match self.transport.open_or_navigate(
                Some(&validated_url),
                wait_ms,
                self.command_timeout,
            ) {
                Ok(s) => s,
                Err(msg) => return BridgeError::new(502, msg).to_json_pair(),
            };
            let effects = self.transport.collect_effects(cursor, 0, self.command_timeout);
            self.finish_json(json!({
                "ok": true,
                "url": status.url.unwrap_or(validated_url),
                "title": status.title,
                "loading": status.loading,
                "effects": effects,
            }))
        })
    }

    pub fn handle_snapshot(&self, req: SnapshotRequest) -> (u16, String) {
        self.run_serialized(|| {
            if let Err(err) = self.require_ready_allowed_page() {
                return err.to_json_pair();
            }
            let max_elements = req
                .max_elements
                .unwrap_or(DEFAULT_SNAPSHOT_ELEMENTS)
                .clamp(1, MAX_SNAPSHOT_ELEMENTS);
            let params = build_runtime_eval_params(&build_snapshot_expression(max_elements), false);
            let raw = match self.invoke_cdp("Runtime.evaluate", &params) {
                Ok(r) => r,
                Err(e) => return e.to_json_pair(),
            };
            match extract_eval_result(&raw) {
                Ok(snapshot) => self.finish_json(json!({ "ok": true, "snapshot": snapshot })),
                Err(msg) => BridgeError::new(502, msg).to_json_pair(),
            }
        })
    }

    pub fn handle_click(&self, req: ClickRequest) -> (u16, String) {
        self.run_serialized(|| {
            let selector = match self.validate_selector(&req.selector) {
                Ok(s) => s,
                Err(e) => return e.to_json_pair(),
            };
            if let Err(err) = self.require_ready_allowed_page() {
                return err.to_json_pair();
            }
            let cursor = self.transport.effects_cursor();
            let params = build_runtime_eval_params(&build_click_expression(selector), false);
            let raw = match self.invoke_cdp("Runtime.evaluate", &params) {
                Ok(r) => r,
                Err(e) => return e.to_json_pair(),
            };
            let outcome = match extract_eval_result(&raw) {
                Ok(v) => v,
                Err(msg) => return BridgeError::new(502, msg).to_json_pair(),
            };
            let settle_ms = req.wait_ms.unwrap_or(DEFAULT_ACTION_SETTLE_MS).min(MAX_WAIT_MS);
            let effects = self.transport.collect_effects(cursor, settle_ms, self.command_timeout);
            if outcome.get("ok").and_then(Value::as_bool) == Some(false) {
                let err_msg = outcome.get("error").and_then(Value::as_str).unwrap_or("Click action failed");
                return self.finish_json_status(400, json!({ "ok": false, "error": err_msg, "effects": effects }));
            }
            self.finish_json(json!({ "ok": true, "clicked": outcome, "effects": effects }))
        })
    }

    pub fn handle_type(&self, req: TypeRequest) -> (u16, String) {
        self.run_serialized(|| {
            let selector = match self.validate_selector(&req.selector) {
                Ok(s) => s,
                Err(e) => return e.to_json_pair(),
            };
            if req.text.len() > MAX_TYPE_TEXT_LEN {
                return BridgeError::new(
                    400,
                    format!("Text exceeds maximum length of {MAX_TYPE_TEXT_LEN} bytes."),
                )
                .to_json_pair();
            }
            if let Err(err) = self.require_ready_allowed_page() {
                return err.to_json_pair();
            }
            let cursor = self.transport.effects_cursor();
            let expr = build_type_expression(selector, &req.text, req.clear, req.submit);
            let params = build_runtime_eval_params(&expr, false);
            let raw = match self.invoke_cdp("Runtime.evaluate", &params) {
                Ok(r) => r,
                Err(e) => return e.to_json_pair(),
            };
            let outcome = match extract_eval_result(&raw) {
                Ok(v) => v,
                Err(msg) => return BridgeError::new(502, msg).to_json_pair(),
            };
            let settle_ms = req.wait_ms.unwrap_or(DEFAULT_ACTION_SETTLE_MS).min(MAX_WAIT_MS);
            let effects = self.transport.collect_effects(cursor, settle_ms, self.command_timeout);
            if outcome.get("ok").and_then(Value::as_bool) == Some(false) {
                let err_msg = outcome.get("error").and_then(Value::as_str).unwrap_or("Type action failed");
                return self.finish_json_status(400, json!({ "ok": false, "error": err_msg, "effects": effects }));
            }
            self.finish_json(json!({ "ok": true, "typed": outcome, "effects": effects }))
        })
    }

    pub fn handle_eval(&self, req: EvalRequest) -> (u16, String) {
        self.run_serialized(|| {
            let expr = req.expression.trim();
            if expr.is_empty() {
                return BridgeError::new(400, "Missing required JavaScript expression.").to_json_pair();
            }
            if expr.len() > MAX_EVAL_EXPR_LEN {
                return BridgeError::new(
                    400,
                    format!("Expression exceeds maximum length of {MAX_EVAL_EXPR_LEN} bytes."),
                )
                .to_json_pair();
            }
            if let Err(err) = self.require_ready_allowed_page() {
                return err.to_json_pair();
            }
            let cursor = self.transport.effects_cursor();
            let params = build_runtime_eval_params(expr, true);
            let raw = match self.invoke_cdp("Runtime.evaluate", &params) {
                Ok(r) => r,
                Err(e) => return e.to_json_pair(),
            };
            let eval_res = extract_eval_result(&raw);
            let settle_ms = req.wait_ms.unwrap_or(100).min(MAX_WAIT_MS);
            let effects = self.transport.collect_effects(cursor, settle_ms, self.command_timeout);
            match eval_res {
                Ok(value) => self.finish_json(json!({ "ok": true, "value": value, "effects": effects })),
                Err(exception) => self.finish_json_status(400, json!({ "ok": false, "error": exception, "effects": effects })),
            }
        })
    }

    pub fn handle_console(&self, limit: Option<usize>, errors_only: bool) -> (u16, String) {
        let capped_limit = limit.unwrap_or(DEFAULT_CONSOLE_LIMIT).clamp(1, MAX_CONSOLE_LIMIT);
        let logs = self.transport.recent_logs(capped_limit, errors_only);
        self.finish_json(json!({
            "ok": true,
            "open": logs.open,
            "url": logs.url,
            "console": logs.console,
            "httpErrors": logs.http_errors,
        }))
    }

    pub fn handle_screenshot(&self, req: ScreenshotRequest) -> (u16, String) {
        self.run_serialized(|| {
            if let Err(err) = self.require_ready_allowed_page() {
                return err.to_json_pair();
            }
            let default_name = self.next_screenshot_filename();
            let dest = match resolve_screenshot_path(req.out.as_deref(), &self.screenshots_dir, &default_name) {
                Ok(p) => p,
                Err(e) => return BridgeError::new(e.status_code(), e.to_string()).to_json_pair(),
            };
            let cursor = self.transport.effects_cursor();
            let raw = match self.invoke_cdp("Page.captureScreenshot", &build_cdp_capture_params(None)) {
                Ok(r) => r,
                Err(e) => return e.to_json_pair(),
            };
            let decoded = match decode_cdp_screenshot_png(&raw) {
                Ok(bytes) => bytes,
                Err(msg) => return BridgeError::new(502, msg).to_json_pair(),
            };
            let png = match validate_and_cap_png(decoded) {
                Ok(bytes) => bytes,
                Err(msg) => return BridgeError::new(502, msg).to_json_pair(),
            };
            if png.len() > MAX_SCREENSHOT_BYTES {
                return BridgeError::new(
                    413,
                    format!("Screenshot exceeds maximum allowed size ({MAX_SCREENSHOT_BYTES} bytes)."),
                )
                .to_json_pair();
            }
            let (width, height) = read_png_dimensions(&png).unwrap_or((0, 0));
            if let Err(err) = atomic_write(&dest, &png) {
                return BridgeError::new(500, format!("Failed to save screenshot PNG: {err}")).to_json_pair();
            }
            let effects = self.transport.collect_effects(cursor, 0, self.command_timeout);
            self.finish_json(json!({
                "ok": true,
                "path": dest.display().to_string(),
                "width": width,
                "height": height,
                "bytes": png.len(),
                "effects": effects,
            }))
        })
    }

    fn next_screenshot_filename(&self) -> String {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let seq = self.screenshot_seq.fetch_add(1, Ordering::Relaxed);
        format!("browser-{now_ms}-{seq}.png")
    }
}

fn read_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png)
        .into_dimensions()
        .ok()
}
