//! Shared protocol DTOs, bounds, and mockable [`CdpTransport`] trait for the
//! in-process WebView2 CDP agent bridge (`/v1/browser/*`).

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::model::{ConsoleEntry, HttpErrorEntry};

/// Hard cap on incoming HTTP JSON request bodies for `/v1/browser/*`.
pub const MAX_HTTP_BODY_BYTES: usize = 64 * 1024;
/// Hard cap on serialized JSON responses returned by `/v1/browser/*`.
pub const MAX_RESPONSE_BYTES: usize = 256 * 1024;
/// Maximum selector length accepted by `click` and `type`.
pub const MAX_SELECTOR_LEN: usize = 1024;
/// Maximum text length accepted by `type`.
pub const MAX_TYPE_TEXT_LEN: usize = 16 * 1024;
/// Maximum JS expression length accepted by `eval`.
pub const MAX_EVAL_EXPR_LEN: usize = 16 * 1024;
/// Default and hard maximum number of interactive elements returned by `snapshot`.
pub const DEFAULT_SNAPSHOT_ELEMENTS: usize = 100;
pub const MAX_SNAPSHOT_ELEMENTS: usize = 150;
/// Default and hard maximum log entries returned by `console`.
pub const DEFAULT_CONSOLE_LIMIT: usize = 50;
pub const MAX_CONSOLE_LIMIT: usize = 100;
/// Hard maximum incremental errors attached to `ActionEffects`.
pub const MAX_EFFECTS_ITEMS: usize = 50;
/// Maximum decoded screenshot file size (8 MiB).
pub const MAX_SCREENSHOT_BYTES: usize = 8 * 1024 * 1024;
/// Default and maximum wait/timeout bounds.
pub const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 8_000;
pub const MAX_COMMAND_TIMEOUT_MS: u64 = 15_000;
pub const DEFAULT_NAV_WAIT_MS: u64 = 1_200;
pub const DEFAULT_ACTION_SETTLE_MS: u64 = 150;
pub const MAX_WAIT_MS: u64 = 5_000;
/// Maximum queued commands waiting behind the active single-step execution lock.
pub const MAX_QUEUED_COMMANDS: usize = 4;

/// Monotonic cursor captured before a mutating browser action so post-action
/// `effects` only report newly emitted console and HTTP errors.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectsCursor {
    pub last_console_id: u64,
    pub last_http_error_id: u64,
}

/// Snapshot of browser window availability and metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserStatusSnapshot {
    pub open: bool,
    pub webview_ready: bool,
    pub url: Option<String>,
    #[serde(default)]
    pub committed_url: Option<String>,
    #[serde(default)]
    pub navigation_dispatched: bool,
    pub title: String,
    pub loading: bool,
    pub fallback: Option<String>,
    pub unread_errors: usize,
    pub console_error_count: usize,
    pub http_error_count: usize,
}

impl Default for BrowserStatusSnapshot {
    fn default() -> Self {
        Self {
            open: false,
            webview_ready: false,
            url: None,
            committed_url: None,
            navigation_dispatched: false,
            title: crate::model::DEFAULT_TITLE.to_string(),
            loading: false,
            fallback: None,
            unread_errors: 0,
            console_error_count: 0,
            http_error_count: 0,
        }
    }
}

/// Serializable console entry returned in `console` and `effects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleLogRecord {
    pub id: u64,
    pub level: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

impl ConsoleLogRecord {
    pub fn from_entry(entry: &ConsoleEntry) -> Self {
        Self {
            id: entry.id,
            level: entry.level.label().to_ascii_lowercase(),
            text: truncate_chars(&entry.text, 512),
            source: entry.source.as_deref().map(|s| truncate_chars(s, 256)),
            line: entry.line,
        }
    }
}

/// Serializable HTTP >= 400 or network error entry returned in `console` and `effects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpErrorRecord {
    pub id: u64,
    pub url: String,
    pub status: u16,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub status_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_text: Option<String>,
}

impl HttpErrorRecord {
    pub fn from_entry(entry: &HttpErrorEntry) -> Self {
        Self {
            id: entry.id,
            url: truncate_chars(&entry.url, 512),
            status: entry.status,
            status_text: truncate_chars(&entry.status_text, 128),
            resource_type: entry.resource_type.clone(),
            error_text: entry.error_text.as_deref().map(|s| truncate_chars(s, 256)),
        }
    }
}

/// Structured post-action observation returned with mutating browser commands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionEffects {
    pub url: Option<String>,
    pub title: String,
    pub loading: bool,
    pub console_errors: Vec<ConsoleLogRecord>,
    pub http_errors: Vec<HttpErrorRecord>,
    pub console_error_count: usize,
    pub http_error_count: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

impl ActionEffects {
    /// Build bounded `ActionEffects` from raw incremental entries captured after an action.
    pub fn from_delta(
        url: Option<String>,
        title: String,
        loading: bool,
        console_errors: &[ConsoleEntry],
        http_errors: &[HttpErrorEntry],
    ) -> Self {
        let truncated = console_errors.len() > MAX_EFFECTS_ITEMS
            || http_errors.len() > MAX_EFFECTS_ITEMS;
        let capped_console: Vec<ConsoleLogRecord> = console_errors
            .iter()
            .take(MAX_EFFECTS_ITEMS)
            .map(ConsoleLogRecord::from_entry)
            .collect();
        let capped_http: Vec<HttpErrorRecord> = http_errors
            .iter()
            .take(MAX_EFFECTS_ITEMS)
            .map(HttpErrorRecord::from_entry)
            .collect();
        Self {
            url,
            title,
            loading,
            console_error_count: console_errors.len(),
            http_error_count: http_errors.len(),
            console_errors: capped_console,
            http_errors: capped_http,
            truncated,
        }
    }
}

/// Snapshot of recent console entries and HTTP >= 400 errors.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserLogsSnapshot {
    pub open: bool,
    pub url: Option<String>,
    pub console: Vec<ConsoleLogRecord>,
    pub http_errors: Vec<HttpErrorRecord>,
}

/// Request payloads for `/v1/browser/*` endpoints.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OpenRequest {
    pub url: Option<String>,
    pub wait_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavigateRequest {
    pub url: String,
    #[serde(default)]
    pub wait_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SnapshotRequest {
    pub max_elements: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClickRequest {
    pub selector: String,
    #[serde(default)]
    pub wait_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeRequest {
    pub selector: String,
    pub text: String,
    #[serde(default = "default_true")]
    pub clear: bool,
    #[serde(default)]
    pub submit: bool,
    #[serde(default)]
    pub wait_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalRequest {
    pub expression: String,
    #[serde(default)]
    pub wait_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScreenshotRequest {
    pub out: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Abstract in-process CDP transport enabling 100% headless mock unit tests
/// alongside the live GPUI STA WebView2 implementation.
pub trait CdpTransport: Send + Sync + 'static {
    fn status(&self) -> BrowserStatusSnapshot;
    fn open_or_navigate(
        &self,
        url: Option<&str>,
        wait_ms: u64,
        timeout: Duration,
    ) -> Result<BrowserStatusSnapshot, String>;
    fn call_cdp(&self, method: &str, params_json: &str, timeout: Duration) -> Result<String, String>;
    fn recent_logs(&self, limit: usize, errors_only: bool) -> BrowserLogsSnapshot;
    fn effects_cursor(&self) -> EffectsCursor;
    fn collect_effects(
        &self,
        cursor: EffectsCursor,
        settle_ms: u64,
        timeout: Duration,
    ) -> ActionEffects;
}

/// Truncate a UTF-8 string cleanly on char boundaries.
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Serialize a JSON response while guaranteeing the returned string never
/// exceeds `max_bytes`, preserving `status` on success or returning 413 when capped.
pub fn serialize_capped_json_with_status(status: u16, value: Value, max_bytes: usize) -> (u16, String) {
    let serialized = serde_json::to_string(&value)
        .unwrap_or_else(|e| json!({ "ok": false, "error": format!("serialization error: {e}") }).to_string());
    if serialized.len() <= max_bytes {
        return (status, serialized);
    }
    let fallback = json!({
        "ok": false,
        "error": format!(
            "Browser response exceeded maximum size limit ({} bytes > {} bytes).",
            serialized.len(),
            max_bytes
        ),
        "truncated": true
    })
    .to_string();
    (413, fallback)
}

/// Serialize a 200 OK JSON response while guaranteeing the returned string never
/// exceeds `max_bytes`.
pub fn serialize_capped_json(value: Value, max_bytes: usize) -> (u16, String) {
    serialize_capped_json_with_status(200, value, max_bytes)
}
