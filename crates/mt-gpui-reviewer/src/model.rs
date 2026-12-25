//! Pure, GPU-free state machine, theme token mapping, IPC validation, and JS
//! script helpers for the Presentation Reviewer window.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use mt_gpui_theme::ColorScheme;
use mt_host::crypto_rand::{constant_time_eq, random_hex};
use mt_plugin_pptx_reviewer::normalize_path_key;
use serde_json::{json, Value};

/// Maximum incoming WebView IPC message size (8 MiB: twice the 4 MiB comment
/// ledger cap so a full 4 MiB ledger plus JSON envelope always fits).
pub const MAX_IPC_BYTES: usize = 8 * 1024 * 1024;

/// Bytes of the envelope head inspected for `token` and `id` when a payload
/// exceeds `MAX_IPC_BYTES`, so an authenticated sender gets an immediate error
/// reply instead of hanging until the 30 s bridge timeout.
const OVERSIZE_HEAD_SCAN_BYTES: usize = 64 * 1024;

/// Allowed editor-to-host RPC method names.
pub const ALLOWED_RPC_METHODS: [&str; 5] = [
    "resolveFile",
    "loadComments",
    "saveComments",
    "listTargets",
    "sendReview",
];

/// Light or Dark palette applied to both the native toolbar and the embedded editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewerTheme {
    Dark,
    Light,
}

impl ReviewerTheme {
    pub fn from_color_scheme(scheme: ColorScheme) -> Self {
        match scheme {
            ColorScheme::Dark => Self::Dark,
            ColorScheme::Light => Self::Light,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    /// Map MultiTerminals' Graphite theme onto the seven `--orca-*` CSS variables
    /// consumed by the vendored `editor.css`.
    pub fn orca_theme_vars(self) -> [(&'static str, &'static str); 7] {
        match self {
            Self::Dark => [
                ("--orca-background", "#18191c"),
                ("--orca-foreground", "#d6d6da"),
                ("--orca-muted", "#101114"),
                ("--orca-muted-foreground", "#9297a3"),
                ("--orca-border", "rgba(255, 255, 255, 0.12)"),
                ("--orca-accent", "#22242b"),
                ("--orca-ring", "#86a9ed"),
            ],
            Self::Light => [
                ("--orca-background", "#fafafa"),
                ("--orca-foreground", "#171717"),
                ("--orca-muted", "#f2f2f4"),
                ("--orca-muted-foreground", "#666a73"),
                ("--orca-border", "rgba(0, 0, 0, 0.10)"),
                ("--orca-accent", "#e5e7eb"),
                ("--orca-ring", "#4a78d1"),
            ],
        }
    }

    /// Inline `<style>` block injected into `<head>` before first paint so dark
    /// mode never flashes white and native controls match `color-scheme`.
    pub fn initial_style_block(self) -> String {
        let mut decls = format!("color-scheme:{};", self.as_str());
        for (key, val) in self.orca_theme_vars() {
            decls.push_str(key);
            decls.push(':');
            decls.push_str(val);
            decls.push(';');
        }
        format!("<style data-mt-reviewer-theme>:root{{{decls}}}</style>")
    }

    /// JS snippet evaluated via `evaluate_script` to switch themes live.
    pub fn update_script(self) -> String {
        let mut map = serde_json::Map::new();
        for (key, val) in self.orca_theme_vars() {
            map.insert(key.to_string(), Value::String(val.to_string()));
        }
        let vars_json = escape_js_json(&Value::Object(map));
        format!(
            "window.__mtSetTheme && window.__mtSetTheme({vars_json}, {:?});",
            self.as_str()
        )
    }
}

/// Request sent from the embedded editor frame to the app host (`mt-gpui-app`).
#[derive(Debug, Clone)]
pub struct HostRpcRequest {
    pub id: String,
    pub name: String,
    pub input: Value,
    pub open_path: PathBuf,
    pub reply: flume::Sender<Result<Value, String>>,
}

impl PartialEq for HostRpcRequest {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.name == other.name
            && self.input == other.input
            && self.open_path == other.open_path
    }
}

/// Callback registered by `mt-gpui-app` to serve editor RPC calls.
pub type HostRequestHandler = Arc<dyn Fn(HostRpcRequest) + Send + Sync>;

/// Callback registered by `mt-gpui-app` when the user clicks "Open…" in the reviewer toolbar.
pub type OpenPickerCallback = Arc<dyn Fn() + Send + Sync>;

/// Callback invoked when the user pops a docked reviewer out into a standalone window,
/// or docks a standalone reviewer window back into the main window's right-hand split pane.
pub type ModeSwitchCallback = Arc<dyn Fn(PathBuf) + Send + Sync>;

/// Callback invoked when the user closes a docked reviewer panel.
pub type CloseDockedCallback = Arc<dyn Fn() + Send + Sync>;

/// Hosting mode of a [`crate::view::ReviewerView`] instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewerMode {
    /// Embedded as a right-hand split pane inside MultiTerminals' main window.
    Docked,
    /// Hosted inside its own top-level GPUI window.
    Standalone,
}

/// Mint a fresh 16-byte cryptographic hex session token (32 lowercase hex chars).
pub fn generate_token() -> String {
    random_hex(16)
}

/// Constant-time check for session tokens.
pub fn verify_token(candidate: &str, expected: &str) -> bool {
    !expected.is_empty() && constant_time_eq(candidate.as_bytes(), expected.as_bytes())
}

/// Outcome of parsing an incoming WebView IPC message.
#[derive(Debug, PartialEq)]
pub enum ParsedIpc {
    /// Authenticated, well-formed RPC call for an allowlisted method.
    Valid {
        id: String,
        name: String,
        input: Value,
    },
    /// Authenticated request that failed validation or named an unknown method;
    /// reject the JS promise immediately so the editor does not wait for timeout.
    Rejected { id: String, message: String },
    /// Missing/wrong token or unparseable envelope — drop silently without side effects.
    DropSilent,
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Extract a top-level JSON string field from the leading bytes of an envelope
/// by streaming a single `String` value after `"key":` (handles escapes/UTF-8).
fn extract_head_field(head: &[u8], key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut from = 0usize;
    while from < head.len() {
        let rel = find_subslice(&head[from..], needle.as_bytes())?;
        let mut pos = from + rel + needle.len();
        while head.get(pos).is_some_and(|b| b.is_ascii_whitespace()) {
            pos += 1;
        }
        if head.get(pos) == Some(&b':') {
            pos += 1;
            while head.get(pos).is_some_and(|b| b.is_ascii_whitespace()) {
                pos += 1;
            }
            let tail = head.get(pos..)?;
            let max_len = tail.len().min(4096);
            let mut de = serde_json::Deserializer::from_slice(&tail[..max_len]);
            return serde::Deserialize::deserialize(&mut de).ok();
        }
        from += rel + needle.len();
    }
    None
}

/// For an oversized payload whose head carries the matching session `token` and a
/// valid request `id`, return the id so the caller can reject immediately rather
/// than dropping the message and forcing a 30 s client timeout.
fn oversized_ipc_request_id(raw: &str, expected_token: &str) -> Option<String> {
    let mut end = OVERSIZE_HEAD_SCAN_BYTES.min(raw.len());
    while !raw.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    let head = raw[..end].as_bytes();
    let token: String = extract_head_field(head, "token")?;
    if !verify_token(&token, expected_token) {
        return None;
    }
    let id: String = extract_head_field(head, "id")?;
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }
    Some(trimmed.to_string())
}

/// Validate and parse one incoming WebView IPC payload against `expected_token`.
pub fn parse_ipc_message(raw: &str, expected_token: &str) -> ParsedIpc {
    if expected_token.is_empty() {
        return ParsedIpc::DropSilent;
    }
    if raw.len() > MAX_IPC_BYTES {
        return match oversized_ipc_request_id(raw, expected_token) {
            Some(id) => ParsedIpc::Rejected {
                id,
                message: format!(
                    "Reviewer request exceeds the maximum message size of {} MiB",
                    MAX_IPC_BYTES / (1024 * 1024)
                ),
            },
            None => ParsedIpc::DropSilent,
        };
    }
    let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(raw) else {
        return ParsedIpc::DropSilent;
    };
    let Some(token) = obj.get("token").and_then(Value::as_str) else {
        return ParsedIpc::DropSilent;
    };
    if !verify_token(token, expected_token) {
        return ParsedIpc::DropSilent;
    }
    let Some(id) = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(str::to_string)
    else {
        return ParsedIpc::DropSilent;
    };
    let Some(name) = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return ParsedIpc::Rejected {
            id,
            message: "Missing request method name".to_string(),
        };
    };
    if !ALLOWED_RPC_METHODS.iter().any(|allowed| *allowed == name) {
        return ParsedIpc::Rejected {
            id,
            message: format!("Unsupported reviewer request: {name}"),
        };
    }
    let input = obj.remove("input").unwrap_or_else(|| json!({}));
    if !input.is_object() {
        return ParsedIpc::Rejected {
            id,
            message: "Invalid request parameters".to_string(),
        };
    }
    ParsedIpc::Valid { id, name, input }
}

/// Serialize `value` to JSON safe for direct embedding in JavaScript `evaluate_script`
/// (escaping U+2028/U+2029 line terminators and `</` script-close sequences).
pub fn escape_js_json(value: &Value) -> String {
    let raw = serde_json::to_string(value).unwrap_or_else(|_| "null".to_string());
    raw.replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
        .replace("</", "<\\/")
}

/// JS call settling an editor `orca.plugin.request` promise.
pub fn resolve_script(id: &str, ok: bool, payload: &Value) -> String {
    let id_json = escape_js_json(&Value::String(id.to_string()));
    let payload_json = escape_js_json(payload);
    let ok_lit = if ok { "true" } else { "false" };
    format!(
        "window.__mtReviewerResolve && window.__mtReviewerResolve({id_json}, {ok_lit}, {payload_json});"
    )
}

/// JS call notifying the editor that a new document version is ready to fetch.
pub fn document_changed_script(version: u64) -> String {
    format!(
        "window.__mtReviewerDocumentChanged && window.__mtReviewerDocumentChanged({version});"
    )
}

/// JS call displaying a reload/document error inside the editor frame without discarding
/// an already-rendered slide.
pub fn document_error_script(message: &str) -> String {
    let msg_json = escape_js_json(&Value::String(message.to_string()));
    format!(
        "window.__mtReviewerDocumentError && window.__mtReviewerDocumentError({msg_json});"
    )
}

/// Snapshot of the currently open presentation in the reviewer window.
#[derive(Debug, Clone)]
pub struct DocumentSnapshot {
    pub path: PathBuf,
    pub path_key: String,
    pub version: u64,
    pub bytes: Arc<[u8]>,
    pub file_len: u64,
    pub modified: Option<SystemTime>,
}

/// Grace period during which `saveComments` from a just-replaced editor page
/// (old session token) is still accepted after switching to another file.
pub const RETIRED_TOKEN_TTL_SECS: u64 = 30;
const MAX_RETIRED_TOKENS: usize = 4;

#[derive(Debug, Clone)]
pub struct RetiredSession {
    pub token: String,
    pub path: PathBuf,
    pub expires_at: std::time::Instant,
}

/// Bounded, expiring registry of recently replaced `(token, path)` sessions.
///
/// Only `saveComments` is accepted from a retired token, and it is dispatched with
/// the retired file's `path` so a late or `pagehide` save from file A always writes
/// to A's ledger and can never run against B's open context.
#[derive(Debug, Default, Clone)]
pub struct RetiredTokenRegistry {
    sessions: Vec<RetiredSession>,
}

impl RetiredTokenRegistry {
    pub fn retire(&mut self, token: &str, path: PathBuf, now: std::time::Instant) {
        if token.is_empty() {
            return;
        }
        self.sessions
            .retain(|s| s.expires_at > now && s.token != token);
        self.sessions.push(RetiredSession {
            token: token.to_string(),
            path,
            expires_at: now + std::time::Duration::from_secs(RETIRED_TOKEN_TTL_SECS),
        });
        while self.sessions.len() > MAX_RETIRED_TOKENS {
            self.sessions.remove(0);
        }
    }

    pub fn clear(&mut self) {
        self.sessions.clear();
    }

    pub fn parse_save_from_retired(
        &self,
        raw: &str,
        now: std::time::Instant,
    ) -> Option<(String, PathBuf, Value)> {
        for session in self.sessions.iter().rev() {
            if session.expires_at <= now || session.token.is_empty() {
                continue;
            }
            if let ParsedIpc::Valid { id, name, input } = parse_ipc_message(raw, &session.token) {
                if name == "saveComments" {
                    return Some((id, session.path.clone(), input));
                }
            }
        }
        None
    }
}

/// Pure single-instance decision when [`open_or_focus`] is invoked on a live window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenDecision {
    /// Same file is already open: focus window and optionally push theme update.
    Reuse { theme_changed: bool },
    /// A different file was picked: flush previous saves, swap document, and navigate WebView.
    Replace { new_token: String, url: String },
}

/// Build the `mtpptx` editor entry URL for Windows WebView2.
pub fn build_editor_url(token: &str, theme: ReviewerTheme, version: u64) -> String {
    format!(
        "http://mtpptx.localhost/editor?token={token}&theme={}&v={version}",
        theme.as_str()
    )
}

/// Pure window state machine tested without GPUI or WebView2.
#[derive(Debug, Clone)]
pub struct ReviewerState {
    pub path: PathBuf,
    pub path_key: String,
    pub token: String,
    pub theme: ReviewerTheme,
    pub version: u64,
    pub file_len: u64,
    pub modified: Option<SystemTime>,
    pub load_error: Option<String>,
    pub reload_error: Option<String>,
}

impl ReviewerState {
    pub fn new(path: PathBuf, theme: ReviewerTheme, token: String) -> Self {
        let path_key = normalize_path_key(&path.to_string_lossy());
        Self {
            path,
            path_key,
            token,
            theme,
            version: 1,
            file_len: 0,
            modified: None,
            load_error: None,
            reload_error: None,
        }
    }

    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| self.path.to_string_lossy().into_owned())
    }

    pub fn editor_url(&self) -> String {
        build_editor_url(&self.token, self.theme, self.version)
    }

    /// Whether opening `next_path` replaces the loaded file (swaps token + document)
    /// rather than reusing the current page. Single source of truth for `plan_open`
    /// and for pre-open save flushing.
    pub fn would_replace(&self, next_path: &Path) -> bool {
        let next_key = normalize_path_key(&next_path.to_string_lossy());
        !(next_key == self.path_key && self.load_error.is_none())
    }

    /// Decide whether opening `next_path` reuses the existing loaded deck or replaces it.
    pub fn plan_open(
        &mut self,
        next_path: &Path,
        next_theme: ReviewerTheme,
        next_token: impl FnOnce() -> String,
    ) -> OpenDecision {
        let next_key = normalize_path_key(&next_path.to_string_lossy());
        if !self.would_replace(next_path) {
            let theme_changed = self.theme != next_theme;
            self.theme = next_theme;
            return OpenDecision::Reuse { theme_changed };
        }
        self.path = next_path.to_path_buf();
        self.path_key = next_key;
        self.theme = next_theme;
        self.token = next_token();
        self.version = 1;
        self.file_len = 0;
        self.modified = None;
        self.load_error = None;
        self.reload_error = None;
        let url = self.editor_url();
        OpenDecision::Replace {
            new_token: self.token.clone(),
            url,
        }
    }

    /// Advance version after a verified on-disk reload.
    pub fn record_reload(&mut self, len: u64, modified: Option<SystemTime>) -> u64 {
        self.version = self.version.saturating_add(1);
        self.file_len = len;
        self.modified = modified;
        self.load_error = None;
        self.reload_error = None;
        self.version
    }

    /// Record a reload failure while keeping the last loaded deck visible.
    pub fn record_reload_error(&mut self, message: String) {
        self.reload_error = Some(message);
    }

    pub fn set_theme(&mut self, theme: ReviewerTheme) -> bool {
        if self.theme == theme {
            return false;
        }
        self.theme = theme;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_maps_all_seven_orca_variables_and_color_scheme() {
        let dark_css = ReviewerTheme::Dark.initial_style_block();
        assert!(dark_css.contains("color-scheme:dark;"));
        for key in [
            "--orca-background",
            "--orca-foreground",
            "--orca-muted",
            "--orca-muted-foreground",
            "--orca-border",
            "--orca-accent",
            "--orca-ring",
        ] {
            assert!(dark_css.contains(key), "missing {key}");
        }
        let light_script = ReviewerTheme::Light.update_script();
        assert!(light_script.contains("__mtSetTheme"));
        assert!(light_script.contains("\"light\""));
    }

    #[test]
    fn ipc_parser_verifies_token_allowlist_and_returns_structured_rejection() {
        let tok = generate_token();
        assert_eq!(tok.len(), 32);

        // Wrong token is silently dropped.
        let wrong = json!({ "token": "bad", "id": "req-1", "name": "listTargets", "input": {} });
        assert_eq!(parse_ipc_message(&wrong.to_string(), &tok), ParsedIpc::DropSilent);

        // Unknown method with valid token rejects immediately with id.
        let unknown = json!({ "token": tok, "id": "req-2", "name": "execShell", "input": {} });
        match parse_ipc_message(&unknown.to_string(), &tok) {
            ParsedIpc::Rejected { id, message } => {
                assert_eq!(id, "req-2");
                assert!(message.contains("execShell"));
            }
            other => panic!("expected Rejected, got {other:?}"),
        }

        // Valid request passes through cleanly.
        let ok = json!({
            "token": tok,
            "id": "req-3",
            "name": "saveComments",
            "input": { "fileKey": "k", "comments": [] }
        });
        assert_eq!(
            parse_ipc_message(&ok.to_string(), &tok),
            ParsedIpc::Valid {
                id: "req-3".into(),
                name: "saveComments".into(),
                input: json!({ "fileKey": "k", "comments": [] }),
            }
        );

        // Oversized garbage without an authenticating envelope is dropped silently.
        let huge = "x".repeat(MAX_IPC_BYTES + 1);
        assert_eq!(parse_ipc_message(&huge, &tok), ParsedIpc::DropSilent);
    }

    #[test]
    fn save_comments_above_old_4mib_cap_parses_and_extreme_oversize_rejects_with_id() {
        let tok = generate_token();

        // 4 MiB + 1 KiB of comment data fits comfortably under the 8 MiB IPC cap.
        let big_text = "x".repeat(4 * 1024 * 1024 + 1024);
        let valid_big = json!({
            "token": tok,
            "id": "req-big-ok",
            "name": "saveComments",
            "input": { "fileKey": "d:/repo::a.pptx", "comments": [{ "id": "c1", "text": big_text }] }
        })
        .to_string();
        assert!(valid_big.len() > 4 * 1024 * 1024 && valid_big.len() < MAX_IPC_BYTES);
        match parse_ipc_message(&valid_big, &tok) {
            ParsedIpc::Valid { id, name, input } => {
                assert_eq!(id, "req-big-ok");
                assert_eq!(name, "saveComments");
                assert_eq!(
                    input["comments"][0]["text"].as_str().map(str::len),
                    Some(4 * 1024 * 1024 + 1024)
                );
            }
            other => panic!("expected Valid for >4 MiB saveComments, got {other:?}"),
        }

        // Bridge puts token and id first, so even an extreme >8 MiB payload gets an
        // immediate Rejected reply correlated to `id` (never DropSilent -> 30 s timeout).
        let envelope_head = format!(
            "{{\"token\":\"{tok}\",\"id\":\"req-too-big\",\"name\":\"saveComments\",\"input\":{{\"comments\":[{{\"text\":\""
        );
        let extreme = format!("{envelope_head}{} }}", "y".repeat(MAX_IPC_BYTES + 4096));
        assert!(extreme.len() > MAX_IPC_BYTES);
        match parse_ipc_message(&extreme, &tok) {
            ParsedIpc::Rejected { id, message } => {
                assert_eq!(id, "req-too-big");
                assert!(message.to_lowercase().contains("size"), "{message}");
            }
            other => panic!("expected Rejected for extreme oversize IPC, got {other:?}"),
        }

        // Same oversized body but forged/wrong token is still dropped silently.
        let forged = format!("{{\"token\":\"wrong\",\"id\":\"req-evil\",\"name\":\"saveComments\",\"input\":\"" );
        let forged = format!("{forged}{}", "z".repeat(MAX_IPC_BYTES + 100));
        assert_eq!(parse_ipc_message(&forged, &tok), ParsedIpc::DropSilent);
    }

    #[test]
    fn escape_js_json_neutralizes_line_separators_and_script_close() {
        let val = json!({ "text": "a\u{2028}b\u{2029}</script>" });
        let escaped = escape_js_json(&val);
        assert!(!escaped.contains('\u{2028}'));
        assert!(!escaped.contains('\u{2029}'));
        assert!(!escaped.contains("</script>"));
        assert!(escaped.contains("\\u2028"));
        assert!(escaped.contains("\\u2029"));
        assert!(escaped.contains("<\\/script>"));
    }

    #[test]
    fn state_machine_reuses_same_file_and_replaces_different_file() {
        let mut state = ReviewerState::new(
            PathBuf::from(r"D:\decks\a.pptx"),
            ReviewerTheme::Dark,
            "tok1".into(),
        );
        let reuse = state.plan_open(Path::new(r"D:/decks/a.pptx"), ReviewerTheme::Light, || {
            "unused".into()
        });
        assert_eq!(reuse, OpenDecision::Reuse { theme_changed: true });
        assert_eq!(state.token, "tok1");

        let replace = state.plan_open(Path::new(r"D:\decks\b.pptx"), ReviewerTheme::Light, || {
            "tok2".into()
        });
        assert_eq!(
            replace,
            OpenDecision::Replace {
                new_token: "tok2".into(),
                url: "http://mtpptx.localhost/editor?token=tok2&theme=light&v=1".into(),
            }
        );
        assert_eq!(state.record_reload(1024, None), 2);
    }

    #[test]
    fn retired_tokens_accept_only_old_save_comments_for_old_path_within_ttl() {
        let t0 = std::time::Instant::now();
        let mut registry = RetiredTokenRegistry::default();
        let path_a = PathBuf::from(r"D:\decks\a.pptx");
        let path_b = PathBuf::from(r"D:\decks\b.pptx");
        let path_c = PathBuf::from(r"D:\decks\c.pptx");
        let msg_a = json!({
            "token": "tok-a",
            "id": "save-a1",
            "name": "saveComments",
            "input": { "fileKey": "abs:d:/decks/a.pptx", "comments": [{ "id": "c1" }] }
        })
        .to_string();

        // Before A is retired, the new file's token rejects A's late save.
        assert_eq!(parse_ipc_message(&msg_a, "tok-b"), ParsedIpc::DropSilent);
        registry.retire("tok-a", path_a.clone(), t0);

        // After A -> B, A's `saveComments` lands with A's path (for `open_path`) and A's fileKey.
        let (id, open_path, input) = registry
            .parse_save_from_retired(&msg_a, t0 + std::time::Duration::from_secs(5))
            .expect("retired save accepted");
        assert_eq!(id, "save-a1");
        assert_eq!(open_path, path_a);
        assert_eq!(input["fileKey"], "abs:d:/decks/a.pptx");

        // Non-save RPCs from a retired page are never accepted.
        let send_from_old = json!({
            "token": "tok-a", "id": "send-old", "name": "sendReview", "input": {}
        })
        .to_string();
        assert!(registry
            .parse_save_from_retired(&send_from_old, t0 + std::time::Duration::from_secs(5))
            .is_none());

        // Rapid A -> B -> C: both A and B remain savable, each bound to its own path.
        registry.retire("tok-b", path_b.clone(), t0 + std::time::Duration::from_secs(6));
        let msg_b = json!({
            "token": "tok-b", "id": "save-b1", "name": "saveComments",
            "input": { "fileKey": "abs:d:/decks/b.pptx", "comments": [] }
        })
        .to_string();
        let now = t0 + std::time::Duration::from_secs(10);
        assert_eq!(
            registry.parse_save_from_retired(&msg_b, now).map(|(_, p, _)| p),
            Some(path_b)
        );
        assert_eq!(
            registry.parse_save_from_retired(&msg_a, now).map(|(_, p, _)| p),
            Some(path_a.clone())
        );
        registry.retire("tok-c", path_c, now);
        assert_eq!(registry.parse_save_from_retired(&msg_a, now).map(|(_, p, _)| p), Some(path_a));

        // After the grace window expires, A's token is no longer accepted.
        let expired_at = now + std::time::Duration::from_secs(RETIRED_TOKEN_TTL_SECS + 1);
        assert!(registry.parse_save_from_retired(&msg_a, expired_at).is_none());
        registry.clear();
        assert!(registry.parse_save_from_retired(&msg_a, now).is_none());
    }
}
