//! Pure GPU-free state machine for the standalone local browser window.
//!
//! Manages URL normalization, navigation history, a bounded console ring buffer
//! with unread error counting, theme mirroring, and fallback/recovery state.

use std::collections::VecDeque;

use mt_gpui_theme::ColorScheme;

use crate::policy::{is_valid_port, is_valid_scheme_syntax, validate_url, UrlPolicyError};
use crate::design_mode::{generate_design_nonce, DesignFeedback};

/// Maximum number of console entries retained in memory.
pub const MAX_CONSOLE_ENTRIES: usize = 200;
/// Maximum number of HTTP >= 400 / network error entries retained in memory.
pub const MAX_HTTP_ERRORS: usize = 200;

/// Default window title before a document reports `document.title`.
pub const DEFAULT_TITLE: &str = "Local Browser";

/// Quick-launch localhost URLs shown on the browser start card.
pub const QUICK_LOCAL_URLS: [&str; 3] = [
    "http://localhost:3000",
    "http://localhost:5173",
    "http://localhost:8080",
];

/// Dark/light theme mirrored from the main MultiTerminals window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserTheme {
    Dark,
    Light,
}

impl BrowserTheme {
    pub fn from_color_scheme(scheme: ColorScheme) -> Self {
        match scheme {
            ColorScheme::Dark => Self::Dark,
            ColorScheme::Light => Self::Light,
        }
    }
}

/// Severity of a captured page console message or uncaught exception.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleLevel {
    Log,
    Info,
    Warn,
    Error,
}

impl ConsoleLevel {
    pub fn is_error(self) -> bool {
        matches!(self, Self::Error)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Log => "LOG",
            Self::Info => "INF",
            Self::Warn => "WRN",
            Self::Error => "ERR",
        }
    }
}

/// One console log or exception entry captured from the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleEntry {
    pub id: u64,
    pub level: ConsoleLevel,
    pub text: String,
    pub source: Option<String>,
    pub line: Option<u32>,
}

/// One HTTP >= 400 response or network loading failure captured from the page via CDP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpErrorEntry {
    pub id: u64,
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub resource_type: Option<String>,
    pub error_text: Option<String>,
}

/// Native GPUI fallback/recovery state replacing the WebView surface when
/// WebView2 cannot run or its renderer process crashes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserFallback {
    RuntimeUnavailable(String),
    ProcessCrashed(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AttachState { scheduled: bool, attaching: bool, pending_url: Option<String> }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttachRequest { Schedule, Queued }
impl AttachState {
    pub(crate) fn request(&mut self, url: &str) -> AttachRequest {
        let schedule = !self.scheduled && !self.attaching;
        self.scheduled |= schedule;
        self.pending_url = Some(url.to_string());
        if schedule { AttachRequest::Schedule } else { AttachRequest::Queued }
    }
    pub(crate) fn begin(&mut self) -> Option<String> {
        if !std::mem::take(&mut self.scheduled) { return None; }
        self.attaching = true;
        self.pending_url.take()
    }
    pub(crate) fn is_attaching(&self) -> bool { self.attaching }
    pub(crate) fn finish(&mut self) -> Option<String> { self.attaching = false; self.pending_url.take() }
    pub(crate) fn abort(&mut self) { *self = Self::default(); }
}

/// Pure state machine backing [`crate::BrowserView`].
#[derive(Debug, Clone)]
pub struct BrowserState {
    theme: BrowserTheme,
    current_url: Option<String>,
    address_input: String,
    title: String,
    loading: bool,
    history: Vec<String>,
    history_index: Option<usize>,
    console: VecDeque<ConsoleEntry>,
    next_console_id: u64,
    http_errors: VecDeque<HttpErrorEntry>,
    next_http_error_id: u64,
    unread_errors: usize,
    console_open: bool,
    fallback: Option<BrowserFallback>,
    url_error: Option<String>,
    design_mode: bool,
    design_nonce: Option<String>,
    design_feedback: Option<DesignFeedback>,
}

impl BrowserState {
    pub fn new(theme: BrowserTheme) -> Self {
        Self {
            theme,
            current_url: None,
            address_input: String::new(),
            title: DEFAULT_TITLE.to_string(),
            loading: false,
            history: Vec::new(),
            history_index: None,
            console: VecDeque::new(),
            next_console_id: 1,
            http_errors: VecDeque::new(),
            next_http_error_id: 1,
            unread_errors: 0,
            console_open: false,
            fallback: None,
            url_error: None,
            design_mode: false,
            design_nonce: None,
            design_feedback: None,
        }
    }

    pub fn theme(&self) -> BrowserTheme { self.theme }
    pub fn current_url(&self) -> Option<&str> { self.current_url.as_deref() }
    pub fn address_input(&self) -> &str { &self.address_input }
    pub fn set_address_input(&mut self, text: String) { self.address_input = text; }
    pub fn title(&self) -> &str { &self.title }
    pub fn is_loading(&self) -> bool { self.loading }
    pub fn set_loading(&mut self, loading: bool) { self.loading = loading; }
    pub fn fallback(&self) -> Option<&BrowserFallback> { self.fallback.as_ref() }
    pub fn clear_fallback(&mut self) { self.fallback = None; }
    pub fn url_error(&self) -> Option<&str> { self.url_error.as_deref() }
    pub fn clear_url_error(&mut self) { self.url_error = None; }
    pub fn console_entries(&self) -> &VecDeque<ConsoleEntry> { &self.console }
    pub fn http_errors(&self) -> &VecDeque<HttpErrorEntry> { &self.http_errors }
    pub fn last_console_id(&self) -> u64 { self.next_console_id.saturating_sub(1) }
    pub fn last_http_error_id(&self) -> u64 { self.next_http_error_id.saturating_sub(1) }
    pub fn console_open(&self) -> bool { self.console_open }
    pub fn unread_errors(&self) -> usize { self.unread_errors }
    pub fn design_mode(&self) -> bool { self.design_mode }
    pub fn design_nonce(&self) -> Option<&str> { self.design_nonce.as_deref() }
    pub fn design_feedback(&self) -> Option<&DesignFeedback> { self.design_feedback.as_ref() }

    /// Turn on Design Mode with a fresh 16-byte random nonce and return it.
    pub fn enable_design_mode(&mut self) -> String {
        let nonce = generate_design_nonce();
        self.design_mode = true;
        self.design_nonce = Some(nonce.clone());
        self.design_feedback = None;
        nonce
    }

    /// Rotate the active Design Mode nonce (used after navigation/reload).
    pub fn refresh_design_nonce(&mut self) -> Option<String> {
        if !self.design_mode {
            return None;
        }
        let nonce = generate_design_nonce();
        self.design_nonce = Some(nonce.clone());
        Some(nonce)
    }

    /// Turn off Design Mode and invalidate the active nonce.
    pub fn disable_design_mode(&mut self) {
        self.design_mode = false;
        self.design_nonce = None;
    }

    pub fn set_design_feedback(&mut self, ok: bool, message: impl Into<String>) {
        self.design_feedback = Some(DesignFeedback { ok, message: message.into() });
    }

    pub fn clear_design_feedback(&mut self) {
        self.design_feedback = None;
    }

    pub fn set_theme(&mut self, theme: BrowserTheme) -> bool {
        if self.theme == theme {
            return false;
        }
        self.theme = theme;
        true
    }

    pub fn set_title(&mut self, title: &str) {
        let trimmed = title.trim();
        self.title = if trimmed.is_empty() {
            DEFAULT_TITLE.to_string()
        } else {
            trimmed.to_string()
        };
    }

    pub fn set_runtime_unavailable(&mut self, detail: String) {
        self.loading = false;
        self.fallback = Some(BrowserFallback::RuntimeUnavailable(detail));
        self.disable_design_mode();
    }

    pub fn set_process_crashed(&mut self, reason: String) {
        self.loading = false;
        self.fallback = Some(BrowserFallback::ProcessCrashed(reason));
        self.disable_design_mode();
    }

    /// Normalize and validate address bar text, recording it in history on success.
    pub fn navigate_input(&mut self, raw: &str) -> Result<String, UrlPolicyError> {
        match normalize_user_url(raw) {
            Ok(url) => {
                self.url_error = None;
                self.fallback = None;
                self.push_history(url.clone());
                self.loading = true;
                Ok(url)
            }
            Err(err) => {
                self.url_error = Some(err.to_string());
                Err(err)
            }
        }
    }

    /// Record a URL reported by the WebView itself (in-page links or redirects).
    pub fn record_observed_url(&mut self, raw: &str) {
        let Ok(url) = validate_url(raw) else {
            return;
        };
        if self.current_url.as_deref() == Some(url.as_str()) {
            self.address_input = url;
            return;
        }
        self.push_history(url);
    }

    fn push_history(&mut self, url: String) {
        if let Some(idx) = self.history_index {
            if self.history.get(idx).map(String::as_str) == Some(url.as_str()) {
                self.current_url = Some(url.clone());
                self.address_input = url;
                return;
            }
            self.history.truncate(idx + 1);
        }
        self.history.push(url.clone());
        self.history_index = Some(self.history.len().saturating_sub(1));
        self.current_url = Some(url.clone());
        self.address_input = url;
    }

    pub fn can_go_back(&self) -> bool {
        self.history_index.is_some_and(|idx| idx > 0)
    }

    pub fn can_go_forward(&self) -> bool {
        self.history_index
            .is_some_and(|idx| idx + 1 < self.history.len())
    }

    pub fn go_back(&mut self) -> Option<String> {
        let idx = self.history_index?;
        if idx == 0 {
            return None;
        }
        self.move_history(idx - 1)
    }

    pub fn go_forward(&mut self) -> Option<String> {
        let idx = self.history_index?;
        self.move_history(idx + 1)
    }

    fn move_history(&mut self, next_idx: usize) -> Option<String> {
        let url = self.history.get(next_idx)?.clone();
        self.history_index = Some(next_idx);
        self.current_url = Some(url.clone());
        self.address_input = url.clone();
        self.url_error = None;
        self.loading = true;
        Some(url)
    }

    pub fn total_errors(&self) -> usize {
        self.console.iter().filter(|e| e.level.is_error()).count()
    }

    /// Push a console log or exception entry into the bounded ring buffer.
    pub fn push_console(
        &mut self,
        level: ConsoleLevel,
        text: String,
        source: Option<String>,
        line: Option<u32>,
    ) {
        while self.console.len() >= MAX_CONSOLE_ENTRIES {
            self.console.pop_front();
        }
        let id = self.next_console_id;
        self.next_console_id = self.next_console_id.saturating_add(1);
        self.console.push_back(ConsoleEntry {
            id,
            level,
            text,
            source,
            line,
        });
        if level.is_error() && !self.console_open {
            self.unread_errors = self.unread_errors.saturating_add(1);
        }
    }

    /// Push an HTTP >= 400 or network failure entry into the bounded ring buffer.
    pub fn push_http_error(
        &mut self,
        url: String,
        status: u16,
        status_text: String,
        resource_type: Option<String>,
        error_text: Option<String>,
    ) {
        while self.http_errors.len() >= MAX_HTTP_ERRORS {
            self.http_errors.pop_front();
        }
        let id = self.next_http_error_id;
        self.next_http_error_id = self.next_http_error_id.saturating_add(1);
        self.http_errors.push_back(HttpErrorEntry {
            id,
            url,
            status,
            status_text,
            resource_type,
            error_text,
        });
    }

    /// Return console error entries added strictly after `since_id`.
    pub fn console_errors_since(&self, since_id: u64) -> Vec<ConsoleEntry> {
        self.console
            .iter()
            .filter(|e| e.id > since_id && e.level.is_error())
            .cloned()
            .collect()
    }

    /// Return HTTP error entries added strictly after `since_id`.
    pub fn http_errors_since(&self, since_id: u64) -> Vec<HttpErrorEntry> {
        self.http_errors
            .iter()
            .filter(|e| e.id > since_id)
            .cloned()
            .collect()
    }

    pub fn toggle_console(&mut self) {
        self.set_console_open(!self.console_open);
    }

    pub fn set_console_open(&mut self, open: bool) {
        self.console_open = open;
        if open {
            self.unread_errors = 0;
        }
    }

    pub fn clear_console(&mut self) {
        self.console.clear();
        self.unread_errors = 0;
        self.http_errors.clear();
    }
}

/// Normalize address bar input into a validated `http://` or `https://` URL.
///
/// Bare local endpoints such as `localhost:3000`, `127.0.0.1:5173/app`, or
/// `[::1]:8080` default to `http://`; bare public hostnames such as
/// `example.com` default to `https://`. Disallowed schemes are rejected.
pub fn normalize_user_url(raw: &str) -> Result<String, UrlPolicyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(UrlPolicyError::EmptyUrl);
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(UrlPolicyError::InvalidCharacters);
    }
    if trimmed.contains("://") {
        return validate_url(trimmed);
    }
    if trimmed.starts_with('[') {
        return validate_url(&format!("http://{trimmed}"));
    }

    let authority_end = trimmed.find(['/', '?', '#']).unwrap_or(trimmed.len());
    let head = &trimmed[..authority_end];
    if let Some((before_colon, after_colon)) = head.split_once(':') {
        if is_valid_port(after_colon) && !before_colon.is_empty() {
            return validate_url(&format!("http://{trimmed}"));
        }
        if is_valid_scheme_syntax(before_colon) {
            return validate_url(trimmed);
        }
        return Err(UrlPolicyError::MissingHost);
    }

    let scheme = if is_local_host(head) { "http" } else { "https" };
    validate_url(&format!("{scheme}://{trimmed}"))
}

fn is_local_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower == "127.0.0.1"
        || lower == "0.0.0.0"
        || lower.starts_with("127.")
}

/// Keyboard shortcuts handled by the standalone browser window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowserShortcut {
    ExitDesignMode,
    FocusAddressBar,
    Reload,
    GoBack,
    GoForward,
    CloseWindow,
}

/// Resolve a keystroke into a browser shortcut, if any.
pub(crate) fn classify_browser_shortcut(
    key: &str,
    ctrl_or_cmd: bool,
    alt: bool,
    shift: bool,
    design_mode: bool,
) -> Option<BrowserShortcut> {
    let lower = key.to_ascii_lowercase();
    match lower.as_str() {
        "escape" if design_mode && !ctrl_or_cmd && !alt => Some(BrowserShortcut::ExitDesignMode),
        "l" if ctrl_or_cmd && !alt && !shift => Some(BrowserShortcut::FocusAddressBar),
        "f5" if !ctrl_or_cmd && !alt && !shift => Some(BrowserShortcut::Reload),
        "r" if ctrl_or_cmd && !alt && !shift => Some(BrowserShortcut::Reload),
        "left" | "arrowleft" if alt && !ctrl_or_cmd && !shift => Some(BrowserShortcut::GoBack),
        "right" | "arrowright" if alt && !ctrl_or_cmd && !shift => Some(BrowserShortcut::GoForward),
        "w" if ctrl_or_cmd && !alt && !shift => Some(BrowserShortcut::CloseWindow),
        _ => None,
    }
}

/// Whether `BrowserView::sync_address_bar` should overwrite the address input text.
/// Passive page load events (`force == false`) must not clobber user input while focused.
pub(crate) fn should_sync_address_bar(address_focused: bool, force: bool) -> bool {
    force || !address_focused
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
