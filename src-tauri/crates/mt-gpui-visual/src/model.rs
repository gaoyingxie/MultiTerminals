//! Pure, GPU-free model for the Plan B visual preview window.
//!
//! Everything in this module is deterministic (aside from [`generate_token`])
//! and operates on plain paths/strings so it can be unit-tested without a GPU,
//! a window, or WebView2.

use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use mt_core::chat_visuals::{
    is_valid_filename, is_valid_scope, prepare_inline_visual_in, resolve_visual_in, visual_url,
    MAX_VISUAL_BYTES,
};
use mt_gpui_chat_model::visual::VisualDirective;
use mt_gpui_theme::{ColorScheme, Color, GraphiteTheme};

/// CSS font stacks mirrored from `visualThemeVars` in `chat-visuals-parse.ts`.
const FONT_SANS_CSS: &str = "'Segoe UI Variable Text', 'Segoe UI', -apple-system, BlinkMacSystemFont, 'Microsoft YaHei UI', 'PingFang SC', 'Hiragino Sans GB', 'Noto Sans CJK SC', sans-serif";
const FONT_MONO_CSS: &str = "'Cascadia Mono', 'Consolas', ui-monospace, monospace";

/// Dark/light theme for a visual preview. Mirrors the host Graphite scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VisualTheme {
    #[default]
    Dark,
    Light,
}

impl VisualTheme {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub const fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    pub const fn toggled(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }

    /// Normalize an arbitrary CSS/theme word: only `light` (case-insensitive)
    /// selects light; everything else falls back to dark, matching mt-core's
    /// bridge normalization.
    pub fn from_css(raw: &str) -> Self {
        if raw.eq_ignore_ascii_case("light") {
            Self::Light
        } else {
            Self::Dark
        }
    }

    pub const fn from_color_scheme(scheme: ColorScheme) -> Self {
        match scheme {
            ColorScheme::Dark => Self::Dark,
            ColorScheme::Light => Self::Light,
        }
    }

    pub const fn to_color_scheme(self) -> ColorScheme {
        match self {
            Self::Dark => ColorScheme::Dark,
            Self::Light => ColorScheme::Light,
        }
    }
}

impl From<ColorScheme> for VisualTheme {
    fn from(scheme: ColorScheme) -> Self {
        Self::from_color_scheme(scheme)
    }
}

impl From<VisualTheme> for ColorScheme {
    fn from(theme: VisualTheme) -> Self {
        theme.to_color_scheme()
    }
}

/// Request to open or update the single preview window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualPreviewRequest {
    /// Session scope directory under `<user data>/chat-visuals` (or `_inline`).
    pub scope: String,
    /// Bare `.html` filename under the scope.
    pub file: String,
    /// Card/directive title; falls back to `file` then `"Visual preview"`.
    pub title: String,
    /// Optional inline HTML. When present it is staged under `_inline/` by
    /// content hash and `scope`/`file` are derived from that staged file.
    pub html: Option<String>,
    /// Initial/desired theme. `open_or_update`'s explicit `theme` argument wins.
    pub theme: VisualTheme,
}

impl VisualPreviewRequest {
    pub fn new(
        scope: impl Into<String>,
        file: impl Into<String>,
        title: impl Into<String>,
    ) -> Self {
        Self {
            scope: scope.into(),
            file: file.into(),
            title: title.into(),
            html: None,
            theme: VisualTheme::Dark,
        }
    }

    /// Build a request for an inline HTML document (staged content-addressed).
    pub fn inline(html: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            scope: "_inline".to_string(),
            file: String::new(),
            title: title.into(),
            html: Some(html.into()),
            theme: VisualTheme::Dark,
        }
    }

    /// Build a request from a parsed `::visual{...}` directive.
    pub fn from_directive(
        scope: impl Into<String>,
        directive: &VisualDirective,
        theme: VisualTheme,
    ) -> Self {
        Self {
            scope: scope.into(),
            file: directive.file.clone(),
            title: directive.display_title().to_string(),
            html: None,
            theme,
        }
    }

    pub fn with_theme(mut self, theme: VisualTheme) -> Self {
        self.theme = theme;
        self
    }
}

/// Validation/staging failure for a preview request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VisualError {
    InvalidReference(String),
    MissingFile(String),
    EmptyInlineHtml,
    InlineHtmlTooLarge { size: usize, max: u64 },
    InlineStageFailed(String),
}

impl fmt::Display for VisualError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidReference(message) => write!(f, "{message}"),
            Self::MissingFile(file) => write!(f, "Visual file not found: {file}"),
            Self::EmptyInlineHtml => write!(f, "Inline visual HTML is empty"),
            Self::InlineHtmlTooLarge { size, max } => {
                write!(
                    f,
                    "Visual HTML exceeds the 512 KiB limit ({size} bytes > {max} bytes)"
                )
            }
            Self::InlineStageFailed(message) => {
                write!(f, "Could not stage inline visual: {message}")
            }
        }
    }
}

impl std::error::Error for VisualError {}

/// A validated, tokenized visual ready to load into the preview WebView.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedVisual {
    pub scope: String,
    pub file: String,
    pub title: String,
    /// `mtvisual` URL without theme/token query.
    pub base_url: String,
    pub token: String,
    /// Full URL including `theme`, `token`, and `mode=modal`.
    pub url: String,
    pub theme: VisualTheme,
    pub inline: bool,
}

/// Tokens must match mt-core's bridge check (`[A-Za-z0-9_-]{1,64}`).
fn is_valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 64
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Return `token` if it is URL/JS-safe for the bridge, else empty.
pub fn sanitize_token(token: &str) -> String {
    if is_valid_token(token) {
        token.to_string()
    } else {
        String::new()
    }
}

static NEXT_TOKEN_ID: AtomicU64 = AtomicU64::new(0);

/// Generate a per-document bridge token.
///
/// Rust's `RandomState` is randomly seeded per process; mixing in a process-wide
/// counter and the current nanosecond timestamp keeps tokens unique even when
/// two documents are prepared in the same clock tick.
pub fn generate_token() -> String {
    let counter = NEXT_TOKEN_ID.fetch_add(1, Ordering::Relaxed);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();

    let mut first = RandomState::new().build_hasher();
    counter.hash(&mut first);
    now.hash(&mut first);
    pid.hash(&mut first);
    let a = first.finish();

    let mut second = RandomState::new().build_hasher();
    a.hash(&mut second);
    now.rotate_left(17).hash(&mut second);
    counter.rotate_left(7).hash(&mut second);
    let b = second.finish();

    format!("v{a:016x}{b:016x}")
}

fn clean_text(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string()
}

fn display_title(request: &VisualPreviewRequest) -> String {
    let title = clean_text(&request.title);
    if !title.is_empty() {
        return title;
    }
    let file = clean_text(&request.file);
    if !file.is_empty() {
        return file;
    }
    "Visual preview".to_string()
}

fn split_visual_url(url: &str) -> Option<(String, String)> {
    let without_query = url.split(['?', '#']).next()?;
    let rest = without_query.split("://").nth(1)?;
    let (_, path) = rest.split_once('/')?;
    let rest = format!("/{path}");
    let rest = rest.strip_prefix("/v/")?;
    let (scope, file) = rest.split_once('/')?;
    if scope.is_empty() || file.is_empty() || file.contains('/') {
        return None;
    }
    Some((scope.to_string(), file.to_string()))
}

/// Append `theme`, `token`, and `mode=modal` to a `mtvisual` URL while
/// preserving any existing query and hash fragment.
pub fn build_preview_url(base_url: &str, theme: VisualTheme, token: &str) -> String {
    let token = sanitize_token(token);
    let (without_hash, hash) = match base_url.split_once('#') {
        Some((before, after)) => (before, format!("#{after}")),
        None => (base_url, String::new()),
    };
    let (path, query) = match without_hash.split_once('?') {
        Some((before, after)) => (before, after),
        None => (without_hash, ""),
    };
    let mut out = String::with_capacity(base_url.len() + 64);
    out.push_str(path);
    out.push('?');
    if !query.is_empty() {
        out.push_str(query);
        out.push('&');
    }
    out.push_str("theme=");
    out.push_str(theme.as_str());
    out.push_str("&token=");
    out.push_str(&token);
    out.push_str("&mode=modal");
    out.push_str(&hash);
    out
}

fn hex(color: Color) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b)
}

/// Semantic CSS custom properties for the visual bridge, derived from the
/// Graphite theme tokens where they line up with `visualThemeVars` in
/// `src/renderer/chat-visuals-parse.ts` (and mt-core's injected SSR CSS).
pub fn theme_vars(theme: VisualTheme) -> Vec<(&'static str, String)> {
    let graphite = GraphiteTheme::for_scheme(theme.to_color_scheme());
    let light = theme == VisualTheme::Light;
    let literal = |dark: &str, light_value: &str| {
        if light {
            light_value.to_string()
        } else {
            dark.to_string()
        }
    };
    let ink = if light {
        hex(graphite.surface)
    } else {
        hex(graphite.canvas)
    };
    vec![
        ("--background", hex(graphite.canvas)),
        ("--foreground", hex(graphite.fg)),
        ("--card", hex(graphite.surface)),
        ("--card-foreground", hex(graphite.fg)),
        ("--popover", hex(graphite.tab_active)),
        ("--popover-foreground", hex(graphite.fg)),
        ("--primary", hex(graphite.accent)),
        ("--primary-foreground", ink.clone()),
        ("--secondary", literal("#22242b", "#e6e7ec")),
        ("--secondary-foreground", hex(graphite.fg)),
        ("--muted", literal("#1e2026", "#e8e8ed")),
        ("--muted-foreground", hex(graphite.fg_faint)),
        ("--accent", literal("#292e39", "#dde3f2")),
        ("--accent-foreground", literal("#e4e6ec", "#1f3f8f")),
        ("--destructive", hex(graphite.danger)),
        ("--destructive-foreground", ink),
        ("--border", literal("#2a2c33", "#d8d8de")),
        ("--input", literal("#343740", "#c8c8d0")),
        ("--ring", hex(graphite.accent)),
        ("--radius", "4px".to_string()),
        ("--font-sans", FONT_SANS_CSS.to_string()),
        ("--font-mono", FONT_MONO_CSS.to_string()),
        ("--chart-1", hex(graphite.accent)),
        ("--chart-2", hex(graphite.ok)),
        ("--chart-3", if light { "#8c5e0d".to_string() } else { hex(graphite.warn) }),
        ("--chart-4", hex(graphite.danger)),
        ("--chart-5", literal("#b993f2", "#7a46c4")),
    ]
}

fn theme_vars_object(theme: VisualTheme) -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    for (name, value) in theme_vars(theme) {
        map.insert(name.to_string(), serde_json::Value::String(value));
    }
    map
}

/// Payload equivalent to the iframe `postMessage` theme update consumed by
/// mt-core's injected bridge (`type: "mt-visual-theme"`).
pub fn theme_message(theme: VisualTheme, token: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "mt-visual-theme",
        "token": sanitize_token(token),
        "theme": theme.as_str(),
        "vars": theme_vars_object(theme),
    })
}

/// Serialized [`theme_message`] payload.
pub fn theme_message_json(theme: VisualTheme, token: &str) -> String {
    serde_json::to_string(&theme_message(theme, token)).unwrap_or_default()
}

/// JS evaluated in the preview WebView to apply a live theme update.
///
/// Calls the helper defined by [`crate::protocol::ipc_shim_html`], which
/// dispatches the same `mt-visual-theme` message mt-core's bridge understands.
pub fn theme_script(theme: VisualTheme) -> String {
    let vars = serde_json::Value::Object(theme_vars_object(theme));
    format!(
        "(function(){{try{{if(typeof window.__mtSetTheme==='function'){{window.__mtSetTheme('{}',{});}}}}catch(_){{}}}})();",
        theme.as_str(),
        vars
    )
}

/// Prepare a request against a visuals root directory.
///
/// Validates scope/filename or stages inline HTML via `mt-core::chat_visuals`,
/// resolves the actual scope (including cross-scope fallback for resumed
/// sessions), and builds the full modal preview URL.
pub fn prepare_visual(
    root: &Path,
    request: &VisualPreviewRequest,
    theme: VisualTheme,
    token: &str,
) -> Result<PreparedVisual, VisualError> {
    let title = display_title(request);
    let token = if is_valid_token(token) {
        token.to_string()
    } else {
        generate_token()
    };

    if let Some(html) = &request.html {
        if html.trim().is_empty() {
            return Err(VisualError::EmptyInlineHtml);
        }
        let size = html.len();
        if size as u64 > MAX_VISUAL_BYTES {
            return Err(VisualError::InlineHtmlTooLarge {
                size,
                max: MAX_VISUAL_BYTES,
            });
        }
        let info =
            prepare_inline_visual_in(root, html).map_err(VisualError::InlineStageFailed)?;
        let (scope, file) = split_visual_url(&info.url).ok_or_else(|| {
            VisualError::InlineStageFailed(format!("unexpected visual URL: {}", info.url))
        })?;
        let base_url = info.url;
        let url = build_preview_url(&base_url, theme, &token);
        return Ok(PreparedVisual {
            scope,
            file,
            title,
            base_url,
            token,
            url,
            theme,
            inline: true,
        });
    }

    if !is_valid_scope(&request.scope) || !is_valid_filename(&request.file) {
        return Err(VisualError::InvalidReference(format!(
            "invalid visual reference: scope={:?} file={:?}",
            request.scope, request.file
        )));
    }

    let (scope, file, base_url) = if request.scope == "_inline" {
        let candidate = root.join("_inline").join(&request.file);
        let meta = std::fs::symlink_metadata(&candidate)
            .map_err(|_| VisualError::MissingFile(request.file.clone()))?;
        if !meta.file_type().is_file() {
            return Err(VisualError::MissingFile(request.file.clone()));
        }
        let size = meta.len();
        if size == 0 || size > MAX_VISUAL_BYTES {
            return Err(VisualError::MissingFile(request.file.clone()));
        }
        (
            "_inline".to_string(),
            request.file.clone(),
            visual_url("_inline", &request.file),
        )
    } else {
        let info = resolve_visual_in(root, &request.scope, None, &request.file)
            .ok_or_else(|| VisualError::MissingFile(request.file.clone()))?;
        let (scope, file) = split_visual_url(&info.url)
            .unwrap_or_else(|| (request.scope.clone(), request.file.clone()));
        (scope, file, info.url)
    };

    let url = build_preview_url(&base_url, theme, &token);
    Ok(PreparedVisual {
        scope,
        file,
        title,
        base_url,
        token,
        url,
        theme,
        inline: false,
    })
}

/// One document currently loaded in the preview window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewDocument {
    pub scope: String,
    pub file: String,
    pub title: String,
    pub base_url: String,
    pub token: String,
    pub url: String,
    pub theme: VisualTheme,
    pub inline: bool,
    pub generation: u64,
}

/// Native error view shown when a request cannot be prepared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewErrorView {
    pub title: String,
    pub message: String,
    pub theme: VisualTheme,
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewContent {
    Document(PreviewDocument),
    Error(PreviewErrorView),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewUpdateKind {
    /// First document opened in a fresh window.
    Opened,
    /// Same visual requested again with the same theme: just raise the window.
    Reused,
    /// Same visual, new theme: apply via `evaluate_script`, no navigation.
    ThemeUpdated,
    /// Another visual (or inline HTML whose hash changed): navigate in place.
    Replaced,
    /// Reloaded the current visual with a fresh token/generation.
    Reloaded,
    /// Request failed validation/staging/missing file; native error view shown.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewUpdate {
    pub kind: PreviewUpdateKind,
    pub content: PreviewContent,
}

/// Pure single-instance preview state.
///
/// The GPUI layer owns one of these inside the preview window entity; tests can
/// drive it directly without touching GPUI, a window, or WebView2.
#[derive(Debug, Clone)]
pub struct VisualPreviewState {
    content: Option<PreviewContent>,
    theme: VisualTheme,
    generation: u64,
    last_request: Option<VisualPreviewRequest>,
}

impl Default for VisualPreviewState {
    fn default() -> Self {
        Self {
            content: None,
            theme: VisualTheme::Dark,
            generation: 0,
            last_request: None,
        }
    }
}

impl VisualPreviewState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn content(&self) -> Option<&PreviewContent> {
        self.content.as_ref()
    }

    pub fn document(&self) -> Option<&PreviewDocument> {
        match self.content.as_ref() {
            Some(PreviewContent::Document(doc)) => Some(doc),
            _ => None,
        }
    }

    pub fn error(&self) -> Option<&PreviewErrorView> {
        match self.content.as_ref() {
            Some(PreviewContent::Error(err)) => Some(err),
            _ => None,
        }
    }

    pub fn theme(&self) -> VisualTheme {
        self.theme
    }

    pub fn is_open(&self) -> bool {
        self.content.is_some()
    }

    pub fn title(&self) -> Option<&str> {
        match self.content.as_ref() {
            Some(PreviewContent::Document(doc)) => Some(&doc.title),
            Some(PreviewContent::Error(err)) => Some(&err.title),
            None => None,
        }
    }

    pub fn last_request(&self) -> Option<&VisualPreviewRequest> {
        self.last_request.as_ref()
    }

    /// Open a new document or update the existing one in place.
    ///
    /// Same `(scope, file, base_url)` as the current document reuses the loaded
    /// page: only title/theme change. A different document replaces the page
    /// (the caller navigates the existing WebView rather than opening a second
    /// window). Errors replace the page with a native error view.
    pub fn open_or_update(
        &mut self,
        request: &VisualPreviewRequest,
        theme: VisualTheme,
        token: &str,
        root: &Path,
    ) -> PreviewUpdate {
        let mut normalized = request.clone();
        normalized.theme = theme;
        self.theme = theme;
        self.last_request = Some(normalized.clone());

        match prepare_visual(root, &normalized, theme, token) {
            Err(error) => {
                self.generation += 1;
                let content = PreviewContent::Error(PreviewErrorView {
                    title: display_title(&normalized),
                    message: error.to_string(),
                    theme,
                    generation: self.generation,
                });
                self.content = Some(content.clone());
                PreviewUpdate {
                    kind: PreviewUpdateKind::Failed,
                    content,
                }
            }
            Ok(prepared) => {
                let had_content = self.content.is_some();
                if let Some(PreviewContent::Document(previous)) = self.content.as_ref() {
                    if previous.scope == prepared.scope
                        && previous.file == prepared.file
                        && previous.base_url == prepared.base_url
                    {
                        let previous_theme = previous.theme;
                        let mut document = previous.clone();
                        document.title = prepared.title;
                        document.theme = theme;
                        let kind = if previous_theme != theme {
                            PreviewUpdateKind::ThemeUpdated
                        } else {
                            PreviewUpdateKind::Reused
                        };
                        let content = PreviewContent::Document(document);
                        self.content = Some(content.clone());
                        return PreviewUpdate { kind, content };
                    }
                }

                self.generation += 1;
                let content = PreviewContent::Document(PreviewDocument {
                    scope: prepared.scope,
                    file: prepared.file,
                    title: prepared.title,
                    base_url: prepared.base_url,
                    token: prepared.token,
                    url: prepared.url,
                    theme,
                    inline: prepared.inline,
                    generation: self.generation,
                });
                self.content = Some(content.clone());
                let kind = if had_content {
                    PreviewUpdateKind::Replaced
                } else {
                    PreviewUpdateKind::Opened
                };
                PreviewUpdate { kind, content }
            }
        }
    }

    /// Update the active theme. Returns `true` when the caller should push the
    /// new theme to the page via `evaluate_script`.
    pub fn set_theme(&mut self, theme: VisualTheme) -> bool {
        if self.theme == theme {
            return false;
        }
        self.theme = theme;
        let Some(content) = self.content.as_mut() else {
            return false;
        };
        match content {
            PreviewContent::Document(document) => document.theme = theme,
            PreviewContent::Error(error) => error.theme = theme,
        }
        if let Some(request) = self.last_request.as_mut() {
            request.theme = theme;
        }
        true
    }

    /// Reload the current visual with a fresh token and generation.
    pub fn reload(&mut self, token: &str, root: &Path) -> Option<PreviewUpdate> {
        let request = self.last_request.clone()?;
        let theme = self.theme;
        self.generation += 1;
        let content = match prepare_visual(root, &request, theme, token) {
            Ok(prepared) => PreviewContent::Document(PreviewDocument {
                scope: prepared.scope,
                file: prepared.file,
                title: prepared.title,
                base_url: prepared.base_url,
                token: prepared.token,
                url: prepared.url,
                theme,
                inline: prepared.inline,
                generation: self.generation,
            }),
            Err(error) => PreviewContent::Error(PreviewErrorView {
                title: display_title(&request),
                message: error.to_string(),
                theme,
                generation: self.generation,
            }),
        };
        let kind = match &content {
            PreviewContent::Document(_) => PreviewUpdateKind::Reloaded,
            PreviewContent::Error(_) => PreviewUpdateKind::Failed,
        };
        self.content = Some(content.clone());
        Some(PreviewUpdate { kind, content })
    }

    /// Clear the current document/error. Returns whether anything was open.
    pub fn close(&mut self) -> bool {
        let was_open = self.content.take().is_some();
        self.last_request = None;
        was_open
    }
}

/// Messages the injected bridge can send over wry IPC.
#[derive(Debug, Clone, PartialEq)]
pub enum IpcEvent {
    Ready { height: Option<f64> },
    Height(f64),
    RuntimeError(String),
    Ignored,
}

/// Parse and validate one IPC payload against the current document token.
///
/// Messages with a missing/mismatched token, invalid JSON, or unknown `type`
/// are ignored. Height values must be finite and non-negative.
pub fn parse_ipc_message(raw: &str, expected_token: &str) -> IpcEvent {
    if expected_token.is_empty() {
        return IpcEvent::Ignored;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return IpcEvent::Ignored;
    };
    let Some(object) = value.as_object() else {
        return IpcEvent::Ignored;
    };
    let token = object.get("token").and_then(|value| value.as_str()).unwrap_or("");
    if token != expected_token {
        return IpcEvent::Ignored;
    }
    let kind = object.get("type").and_then(|value| value.as_str()).unwrap_or("");
    match kind {
        "mt-visual-ready" => IpcEvent::Ready {
            height: object.get("height").and_then(|value| value.as_f64()),
        },
        "mt-visual-height" => object
            .get("height")
            .and_then(|value| value.as_f64())
            .filter(|height| height.is_finite() && *height >= 0.0)
            .map(IpcEvent::Height)
            .unwrap_or(IpcEvent::Ignored),
        "mt-visual-error" => {
            let message = object
                .get("message")
                .and_then(|value| value.as_str())
                .filter(|message| !message.is_empty())
                .unwrap_or("Visual script error");
            IpcEvent::RuntimeError(message.to_string())
        }
        _ => IpcEvent::Ignored,
    }
}
