//! Isolated interactive HTML visuals for the chat view.
//!
//! Agents save complete single-file `.html` artifacts into a per-session folder
//! under `<user data>/chat-visuals/<scope>/` (pointed to by `MT_CHAT_VISUALS_DIR`)
//! and reference them on a standalone markdown line (`::visual{file="..."}`).
//! Inline fenced ` ```html ` blocks are staged into `<user data>/chat-visuals/_inline/`
//! keyed by their SHA-256 content hash so identical renders deduplicate on disk.
//!
//! # Isolation model
//!
//! Visuals are served through a dedicated custom URI scheme (`mtvisual`) rather
//! than from the main app origin or `data:` URLs. That gives every iframe an
//! isolated origin with a strict CSP (`connect-src 'none'`, `frame-src 'none'`,
//! CDN allowlist for chart/font libraries) while still letting the host inject
//! theme tokens, auto-height reporting, link guards, and error forwarding right
//! into the HTML response before the WebView parses it.

use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use serde::Serialize;
use sha2::{Digest, Sha256};
use http::{header, Method, Request, Response, StatusCode};

use crate::paths;

/// Custom URI scheme registered in `main.rs` (`http://mtvisual.localhost/v/<scope>/<file>`).
pub const VISUAL_PROTOCOL_SCHEME: &str = "mtvisual";

/// Hard upper bound for a single visual HTML file (512 KiB).
///
/// Keeps agent-generated artifacts lightweight and prevents a runaway script or
/// dumped dataset from bloating memory when the bridge injects CSS/JS into it.
pub const MAX_VISUAL_BYTES: u64 = 512 * 1024;

/// Retention window (days) for on-disk visuals pruned at startup.
pub const VISUAL_RETENTION_DAYS: u64 = 30;

/// Reserved content-addressed subdirectory for inline fenced HTML blocks.
const INLINE_SCOPE: &str = "_inline";


/// Content-Security-Policy applied to every visual HTML response.
///
/// Permits inline `<script>` / `<style>` plus a curated set of public CDNs for
/// visualization libraries and fonts, while blocking network exfiltration
/// (`connect-src 'none'`), media playback, plugins, forms, and nested frames.
pub const VISUAL_CSP: &str = "default-src 'none'; script-src 'unsafe-inline' https://cdn.jsdelivr.net https://unpkg.com https://cdnjs.cloudflare.com https://esm.sh; style-src 'unsafe-inline' https://cdn.jsdelivr.net https://unpkg.com https://cdnjs.cloudflare.com https://esm.sh https://fonts.googleapis.com; font-src data: https://cdn.jsdelivr.net https://unpkg.com https://cdnjs.cloudflare.com https://esm.sh https://fonts.gstatic.com; img-src data: blob:; connect-src 'none'; media-src 'none'; object-src 'none'; form-action 'none'; frame-src 'none'; base-uri 'none'";

/// Metadata returned to the renderer for a resolved or staged visual.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualInfo {
    pub url: String,
    pub path: String,
    pub size: u64,
}

// ---------------------------------------------------------------------------
// Pure validation helpers
// ---------------------------------------------------------------------------

/// Validate a visual directory scope (`tab_id`, `conversation_id`, or `_inline`).
///
/// Accepts 1..=128 ASCII characters restricted to `[A-Za-z0-9_-]` so a scope
/// segment can never contain path separators, dots, or URL-encoded escapes.
pub fn is_valid_scope(scope: &str) -> bool {
    !scope.is_empty()
        && scope.len() <= 128
        && scope
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// True when `scope` may hold session-authored visuals (excludes the reserved
/// `_inline` content-addressed pool).
fn is_session_scope(scope: &str) -> bool {
    scope != INLINE_SCOPE && is_valid_scope(scope)
}

/// Validate a bare visual filename (`latency-by-region-7c1e.html`).
///
/// Rejects path separators, leading dots (including bare `.html`), `..`,
/// non-ASCII characters, uppercase extensions, and names longer than 160 bytes.
pub fn is_valid_filename(file: &str) -> bool {
    !file.is_empty()
        && file.len() <= 160
        && !file.starts_with('.')
        && file.ends_with(".html")
        && !file.contains("..")
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

/// Normalize an arbitrary raw identifier into a safe session scope, or `None`
/// if trimming and replacing disallowed characters does not yield a valid scope.
#[allow(dead_code)]
pub fn sanitize_scope(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cleaned: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if !is_session_scope(&cleaned) || !cleaned.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(cleaned)
}

fn is_valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 64
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

// ---------------------------------------------------------------------------
// Directory & retention lifecycle
// ---------------------------------------------------------------------------

/// `<user data>/chat-visuals`: root folder for all visual artifacts.
pub fn visuals_root() -> PathBuf {
    paths::user_data_dir().join("chat-visuals")
}

/// Compute the per-session visuals directory under `root`.
///
/// Prefers a valid `conversation_id` over `tab_id` so visuals stay associated
/// with the conversation across tab reloads, falling back to `tab_id` before a
/// conversation id is known.
pub fn session_dir_in(root: &Path, tab_id: &str, conversation_id: Option<&str>) -> Option<PathBuf> {
    if let Some(conv) = conversation_id.filter(|s| is_session_scope(s)) {
        return Some(root.join(conv));
    }
    if is_session_scope(tab_id) {
        return Some(root.join(tab_id));
    }
    None
}

/// Create (if needed) and return the visuals directory for a chat session.
pub fn ensure_session_dir(tab_id: &str, conversation_id: Option<&str>) -> Result<PathBuf, String> {
    let dir = session_dir_in(&visuals_root(), tab_id, conversation_id)
        .ok_or_else(|| "invalid visual session scope".to_string())?;
    fs::create_dir_all(&dir)
        .map_err(|e| format!("failed to create chat visuals directory: {e}"))?;
    Ok(dir)
}

/// Delete visual `.html` files older than [`VISUAL_RETENTION_DAYS`] and prune
/// empty session subdirectories. Called once during app startup.
pub fn cleanup_stale() -> usize {
    let cutoff = match SystemTime::now()
        .checked_sub(Duration::from_secs(VISUAL_RETENTION_DAYS * 24 * 60 * 60))
    {
        Some(cutoff) => cutoff,
        None => return 0,
    };
    cleanup_before(&visuals_root(), cutoff)
}

/// Testable cleanup core: delete `.html` files under `root` modified before
/// `cutoff`, then remove any subdirectories left empty.
pub fn cleanup_before(root: &Path, cutoff: SystemTime) -> usize {
    let Ok(entries) = fs::read_dir(root) else {
        return 0;
    };
    let mut removed = 0;

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let ft = meta.file_type();
        // Never follow symlinks during recursive cleanup.
        if ft.is_symlink() {
            continue;
        }
        if ft.is_file() {
            if is_html_path(&path)
                && meta.modified().map(|m| m < cutoff).unwrap_or(false)
                && fs::remove_file(&path).is_ok()
            {
                removed += 1;
            }
            continue;
        }
        if ft.is_dir() {
            if let Ok(children) = fs::read_dir(&path) {
                for child in children.flatten() {
                    let child_path = child.path();
                    let Ok(child_meta) = fs::symlink_metadata(&child_path) else {
                        continue;
                    };
                    if !child_meta.file_type().is_file() || !is_html_path(&child_path) {
                        continue;
                    }
                    if child_meta.modified().map(|m| m < cutoff).unwrap_or(false)
                        && fs::remove_file(&child_path).is_ok()
                    {
                        removed += 1;
                    }
                }
            }
            if fs::read_dir(&path)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false)
            {
                let _ = fs::remove_dir(&path);
            }
        }
    }

    removed
}

fn is_html_path(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()) == Some("html")
}

// ---------------------------------------------------------------------------
// Resolution & inline staging
// ---------------------------------------------------------------------------

/// Build the isolated custom-protocol URL for `(scope, file)`.
pub fn visual_url(scope: &str, file: &str) -> String {
    format!("http://{VISUAL_PROTOCOL_SCHEME}.localhost/v/{scope}/{file}")
}

/// Resolve a `::visual{file="..."}` reference under [`visuals_root`].
pub fn resolve_visual(
    tab_id: &str,
    conversation_id: Option<&str>,
    file: &str,
) -> Option<VisualInfo> {
    resolve_visual_in(&visuals_root(), tab_id, conversation_id, file)
}

/// Testable visual resolver with deterministic search order:
/// 1. `<root>/<tab_id>/<file>`
/// 2. `<root>/<conversation_id>/<file>`
/// 3. Direct child scope directories of `<root>` (skipping `_inline` and
///    invalid scope names) so resuming an old session in a fresh tab still
///    locates visuals authored in an earlier tab.
pub fn resolve_visual_in(
    root: &Path,
    tab_id: &str,
    conversation_id: Option<&str>,
    file: &str,
) -> Option<VisualInfo> {
    if !is_valid_filename(file) {
        return None;
    }
    let canon_root = fs::canonicalize(root).ok()?;

    if is_session_scope(tab_id) {
        if let Some(info) = inspect_candidate(root, &canon_root, tab_id, file) {
            return Some(info);
        }
    }

    if let Some(conv) = conversation_id.filter(|s| is_session_scope(s) && *s != tab_id) {
        if let Some(info) = inspect_candidate(root, &canon_root, conv, file) {
            return Some(info);
        }
    }

    let entries = fs::read_dir(root).ok()?;
    let mut scopes: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            if !is_session_scope(&name)
                || name == tab_id
                || conversation_id == Some(name.as_str())
            {
                return None;
            }
            let meta = fs::symlink_metadata(entry.path()).ok()?;
            meta.file_type().is_dir().then_some(name)
        })
        .collect();
    scopes.sort();

    for scope in scopes {
        if let Some(info) = inspect_candidate(root, &canon_root, &scope, file) {
            return Some(info);
        }
    }

    None
}

fn inspect_candidate(
    root: &Path,
    canon_root: &Path,
    scope: &str,
    file: &str,
) -> Option<VisualInfo> {
    let scope_dir = root.join(scope);
    let dir_meta = fs::symlink_metadata(&scope_dir).ok()?;
    if !dir_meta.file_type().is_dir() {
        return None;
    }

    let candidate = scope_dir.join(file);
    let file_meta = fs::symlink_metadata(&candidate).ok()?;
    if !file_meta.file_type().is_file() {
        return None;
    }

    let size = file_meta.len();
    if size == 0 || size > MAX_VISUAL_BYTES {
        return None;
    }

    let canon_candidate = fs::canonicalize(&candidate).ok()?;
    if !canon_candidate.starts_with(canon_root) {
        return None;
    }

    Some(VisualInfo {
        url: visual_url(scope, file),
        path: candidate.to_string_lossy().into_owned(),
        size,
    })
}

/// Stage an inline ` ```html ` block under `<user data>/chat-visuals/_inline/`.
pub fn prepare_inline_visual(html: &str) -> Result<VisualInfo, String> {
    prepare_inline_visual_in(&visuals_root(), html)
}

/// Testable inline staging: content-addresses `html` via SHA-256 (first 16
/// lowercase hex chars) and writes `<hash>.html` atomically under `<root>/_inline/`.
pub fn prepare_inline_visual_in(root: &Path, html: &str) -> Result<VisualInfo, String> {
    if html.trim().is_empty() {
        return Err("inline visual HTML is empty".to_string());
    }
    let bytes = html.as_bytes();
    let size = bytes.len() as u64;
    if size > MAX_VISUAL_BYTES {
        return Err(format!(
            "inline visual exceeds maximum size ({size} > {MAX_VISUAL_BYTES} bytes)"
        ));
    }

    let digest = Sha256::digest(bytes);
    let mut hash = String::with_capacity(16);
    for byte in &digest[..8] {
        let _ = write!(&mut hash, "{byte:02x}");
    }
    let file = format!("{hash}.html");

    let dir = root.join(INLINE_SCOPE);
    fs::create_dir_all(&dir)
        .map_err(|e| format!("failed to create inline visuals directory: {e}"))?;
    let path = dir.join(&file);

    if !path.is_file() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!("{hash}.tmp-{}-{seq}", std::process::id()));
        fs::write(&tmp, bytes).map_err(|e| format!("failed to write inline visual: {e}"))?;
        if fs::rename(&tmp, &path).is_err() {
            // Another concurrent request may have persisted the same hash first.
            let _ = fs::remove_file(&tmp);
            if !path.is_file() {
                fs::write(&path, bytes)
                    .map_err(|e| format!("failed to persist inline visual: {e}"))?;
            }
        }
    }

    Ok(VisualInfo {
        url: visual_url(INLINE_SCOPE, &file),
        path: path.to_string_lossy().into_owned(),
        size,
    })
}

// ---------------------------------------------------------------------------
// Host bridge injection (theme tokens, auto-height, link guard, error relay)
// ---------------------------------------------------------------------------

/// Inject the MultiTerminals visual `<style>` + `<script>` bridge into `raw_html`.
///
/// The `<style>` sets `:root` theme tokens mirrored from `src/renderer/style.css`
/// and `src/renderer/chat-visuals-parse.ts` (`visualThemeVars`), while the
/// `<script>` listens for live theme updates, reports measured body height via
/// `postMessage`, blocks non-anchor link navigation, and relays script errors.
///
/// Deliberately does NOT define, override, or freeze `window.open`: user visual
/// scripts frequently declare top-level `let open = ...` or `function open()`,
/// which throws a `SyntaxError` / `TypeError` if `window.open` was made
/// non-configurable.
pub fn inject_bridge(raw_html: &str, theme: &str, token: &str, modal: bool) -> String {
    let theme_norm = if theme.eq_ignore_ascii_case("light") {
        "light"
    } else {
        "dark"
    };
    let safe_token = if is_valid_token(token) { token } else { "" };
    let overflow_y = if modal { "auto" } else { "hidden" };

    let theme_vars = if theme_norm == "light" {
        LIGHT_THEME_CSS
    } else {
        DARK_THEME_CSS
    };

    let bridge = format!(
        concat!(
            "<style data-mt-visual-bridge>\n",
            ":root {{\n",
            "  color-scheme: {theme};\n",
            "{vars}",
            "}}\n",
            "*, *::before, *::after {{ box-sizing: border-box; }}\n",
            "html, body {{ margin: 0; overflow-x: auto; overflow-y: {overflow_y}; }}\n",
            "body {{ background: var(--background); color: var(--foreground); font-family: var(--font-sans); }}\n",
            "</style>\n",
            "<script data-mt-visual-bridge>\n",
            "(function () {{\n",
            "  'use strict';\n",
            "  var TOKEN = \"{token}\";\n",
            "  function post(payload) {{\n",
            "    try {{\n",
            "      if (window.parent && window.parent !== window) {{\n",
            "        window.parent.postMessage(payload, '*');\n",
            "      }}\n",
            "    }} catch (_) {{}}\n",
            "  }}\n",
            "  window.addEventListener('message', function (ev) {{\n",
            "    try {{\n",
            "      var data = ev && ev.data;\n",
            "      if (!data || typeof data !== 'object' || data.type !== 'mt-visual-theme') return;\n",
            "      if (!TOKEN || data.token !== TOKEN) return;\n",
            "      var nextTheme = data.theme === 'light' ? 'light' : 'dark';\n",
            "      var root = document.documentElement;\n",
            "      if (root) {{\n",
            "        root.style.colorScheme = nextTheme;\n",
            "        if (data.vars && typeof data.vars === 'object') {{\n",
            "          var keys = Object.keys(data.vars);\n",
            "          for (var i = 0; i < keys.length; i++) {{\n",
            "            var k = keys[i];\n",
            "            var v = data.vars[k];\n",
            "            if (typeof k === 'string' && k.indexOf('--') === 0 && typeof v === 'string') {{\n",
            "              root.style.setProperty(k, v);\n",
            "            }}\n",
            "          }}\n",
            "        }}\n",
            "      }}\n",
            "      window.dispatchEvent(new CustomEvent('mt-theme-change', {{ detail: {{ theme: nextTheme }} }}));\n",
            "    }} catch (_) {{}}\n",
            "  }});\n",
            "  var lastHeight = -1;\n",
            "  var rafId = 0;\n",
            "  function measure() {{\n",
            "    rafId = 0;\n",
            "    try {{\n",
            "      var body = document.body;\n",
            "      var h = body\n",
            "        ? Math.ceil(Math.max(body.scrollHeight || 0, body.offsetHeight || 0))\n",
            "        : (document.documentElement ? Math.ceil(document.documentElement.scrollHeight || 0) : 0);\n",
            "      if (h > 0 && h !== lastHeight) {{\n",
            "        lastHeight = h;\n",
            "        post({{ type: 'mt-visual-height', token: TOKEN, height: h }});\n",
            "      }}\n",
            "    }} catch (_) {{}}\n",
            "  }}\n",
            "  function scheduleMeasure() {{\n",
            "    if (rafId) return;\n",
            "    rafId = typeof window.requestAnimationFrame === 'function'\n",
            "      ? window.requestAnimationFrame(measure)\n",
            "      : window.setTimeout(measure, 16);\n",
            "  }}\n",
            "  var observing = false;\n",
            "  function attachObservers() {{\n",
            "    if (observing || !document.body) return;\n",
            "    observing = true;\n",
            "    try {{\n",
            "      if (typeof ResizeObserver === 'function') {{\n",
            "        var ro = new ResizeObserver(scheduleMeasure);\n",
            "        ro.observe(document.body);\n",
            "      }}\n",
            "    }} catch (_) {{}}\n",
            "    try {{\n",
            "      if (typeof MutationObserver === 'function') {{\n",
            "        var mo = new MutationObserver(scheduleMeasure);\n",
            "        mo.observe(document.body, {{ childList: true, subtree: true, attributes: true, characterData: true }});\n",
            "      }}\n",
            "    }} catch (_) {{}}\n",
            "    scheduleMeasure();\n",
            "  }}\n",
            "  if (document.readyState === 'loading') {{\n",
            "    document.addEventListener('DOMContentLoaded', attachObservers, {{ once: true }});\n",
            "  }} else {{\n",
            "    attachObservers();\n",
            "  }}\n",
            "  window.addEventListener('load', function () {{\n",
            "    attachObservers();\n",
            "    scheduleMeasure();\n",
            "  }});\n",
            "  document.addEventListener('click', function (ev) {{\n",
            "    try {{\n",
            "      var target = ev.target;\n",
            "      var anchor = target && target.closest ? target.closest('a[href]') : null;\n",
            "      if (!anchor) return;\n",
            "      var href = (anchor.getAttribute('href') || '').trim();\n",
            "      if (href.charAt(0) === '#') return;\n",
            "      ev.preventDefault();\n",
            "      ev.stopPropagation();\n",
            "    }} catch (_) {{}}\n",
            "  }}, true);\n",
            "  window.addEventListener('error', function (ev) {{\n",
            "    try {{\n",
            "      var msg = (ev && (ev.message || (ev.error && ev.error.message))) || 'Visual script error';\n",
            "      post({{ type: 'mt-visual-error', token: TOKEN, message: String(msg) }});\n",
            "    }} catch (_) {{}}\n",
            "  }});\n",
            "  window.addEventListener('unhandledrejection', function (ev) {{\n",
            "    try {{\n",
            "      var reason = ev && ev.reason;\n",
            "      var msg = (reason && reason.message) ? reason.message : String(reason || 'Unhandled promise rejection');\n",
            "      post({{ type: 'mt-visual-error', token: TOKEN, message: String(msg) }});\n",
            "    }} catch (_) {{}}\n",
            "  }});\n",
            "}})();\n",
            "</script>\n"
        ),
        theme = theme_norm,
        vars = theme_vars,
        overflow_y = overflow_y,
        token = safe_token,
    );

    let insert_at = find_tag_end(raw_html, "<head")
        .or_else(|| find_tag_end(raw_html, "<html"))
        .or_else(|| find_tag_end(raw_html, "<!doctype"))
        .unwrap_or(0);

    let mut out = String::with_capacity(raw_html.len() + bridge.len());
    out.push_str(&raw_html[..insert_at]);
    out.push_str(&bridge);
    out.push_str(&raw_html[insert_at..]);
    out
}

/// Find the byte offset immediately after the closing `>` of the first HTML tag
/// whose lowercase ASCII prefix matches `needle` (`<head`, `<html`, `<!doctype`).
///
/// Requires a tag delimiter (`>`, `/`, or ASCII whitespace) immediately after
/// `needle` so `<header>` is never mistaken for `<head>`.
fn find_tag_end(html: &str, needle: &str) -> Option<usize> {
    // ASCII lowercasing preserves byte length and offsets 1-to-1 for every UTF-8 string.
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut search_from = 0;

    while let Some(rel) = lower[search_from..].find(needle) {
        let start = search_from + rel;
        let after = start + needle.len();
        let boundary_ok = match bytes.get(after) {
            Some(b'>') | Some(b'/') => true,
            Some(b) if b.is_ascii_whitespace() => true,
            _ => false,
        };
        if boundary_ok {
            if let Some(end) = find_closing_gt(bytes, after) {
                return Some(end + 1);
            }
            return None;
        }
        search_from = after;
    }

    None
}

/// Scan forward from `from` for the tag's closing `>`, respecting quoted attribute
/// values so an attribute containing `>` does not split the tag prematurely.
fn find_closing_gt(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => return Some(i),
                _ => {}
            },
        }
        i += 1;
    }
    None
}

// Mirrored verbatim from `visualThemeVars` in `src/renderer/chat-visuals-parse.ts`
// so the initial SSR paint matches live `mt-visual-theme` updates without flicker.
const DARK_THEME_CSS: &str = concat!(
    "  --background: #101114;\n",
    "  --foreground: #d6d6da;\n",
    "  --card: #18191c;\n",
    "  --card-foreground: #d6d6da;\n",
    "  --popover: #22242b;\n",
    "  --popover-foreground: #d6d6da;\n",
    "  --primary: #86a9ed;\n",
    "  --primary-foreground: #101114;\n",
    "  --secondary: #22242b;\n",
    "  --secondary-foreground: #d6d6da;\n",
    "  --muted: #1e2026;\n",
    "  --muted-foreground: #9297a3;\n",
    "  --accent: #292e39;\n",
    "  --accent-foreground: #e4e6ec;\n",
    "  --destructive: #e06c6c;\n",
    "  --destructive-foreground: #101114;\n",
    "  --border: #2a2c33;\n",
    "  --input: #343740;\n",
    "  --ring: #86a9ed;\n",
    "  --radius: 4px;\n",
    "  --font-sans: 'Segoe UI Variable Text', 'Segoe UI', -apple-system, BlinkMacSystemFont, 'Microsoft YaHei UI', 'PingFang SC', 'Hiragino Sans GB', 'Noto Sans CJK SC', sans-serif;\n",
    "  --font-mono: 'Cascadia Mono', 'Consolas', ui-monospace, monospace;\n",
    "  --chart-1: #86a9ed;\n",
    "  --chart-2: #6bbf73;\n",
    "  --chart-3: #d4a751;\n",
    "  --chart-4: #e06c6c;\n",
    "  --chart-5: #b993f2;\n",
);

const LIGHT_THEME_CSS: &str = concat!(
    "  --background: #f2f2f4;\n",
    "  --foreground: #2e2e33;\n",
    "  --card: #fafafa;\n",
    "  --card-foreground: #2e2e33;\n",
    "  --popover: #ffffff;\n",
    "  --popover-foreground: #2e2e33;\n",
    "  --primary: #2f5fd0;\n",
    "  --primary-foreground: #fafafa;\n",
    "  --secondary: #e6e7ec;\n",
    "  --secondary-foreground: #2e2e33;\n",
    "  --muted: #e8e8ed;\n",
    "  --muted-foreground: #676770;\n",
    "  --accent: #dde3f2;\n",
    "  --accent-foreground: #1f3f8f;\n",
    "  --destructive: #c0392f;\n",
    "  --destructive-foreground: #fafafa;\n",
    "  --border: #d8d8de;\n",
    "  --input: #c8c8d0;\n",
    "  --ring: #2f5fd0;\n",
    "  --radius: 4px;\n",
    "  --font-sans: 'Segoe UI Variable Text', 'Segoe UI', -apple-system, BlinkMacSystemFont, 'Microsoft YaHei UI', 'PingFang SC', 'Hiragino Sans GB', 'Noto Sans CJK SC', sans-serif;\n",
    "  --font-mono: 'Cascadia Mono', 'Consolas', ui-monospace, monospace;\n",
    "  --chart-1: #2f5fd0;\n",
    "  --chart-2: #2a7a38;\n",
    "  --chart-3: #8c5e0d;\n",
    "  --chart-4: #c0392f;\n",
    "  --chart-5: #7a46c4;\n",
);

// ---------------------------------------------------------------------------
// Custom URI scheme protocol handler (`mtvisual`)
// ---------------------------------------------------------------------------

/// Serve a request on the `mtvisual` protocol from [`visuals_root`].
pub fn handle_protocol_request(request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    handle_protocol_request_in(&visuals_root(), request)
}

/// Testable protocol handler serving `/v/<scope>/<file>` from `root`.
pub fn handle_protocol_request_in(root: &Path, request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    if request.method() != Method::GET {
        return text_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }

    let uri = request.uri();
    let Some((scope, file)) = parse_visual_path(uri.path()) else {
        return text_response(StatusCode::BAD_REQUEST, "invalid visual path");
    };

    if !(scope == INLINE_SCOPE || is_valid_scope(scope)) || !is_valid_filename(file) {
        return text_response(StatusCode::BAD_REQUEST, "invalid visual scope or filename");
    }

    let (theme, token, modal) = parse_query_params(uri.query().unwrap_or(""));

    let scope_dir = root.join(scope);
    match fs::symlink_metadata(&scope_dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => return text_response(StatusCode::BAD_REQUEST, "invalid visual scope"),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return text_response(StatusCode::NOT_FOUND, "visual not found");
        }
        Err(_) => return text_response(StatusCode::NOT_FOUND, "visual not found"),
    }

    let candidate = scope_dir.join(file);
    let file_meta = match fs::symlink_metadata(&candidate) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return text_response(StatusCode::NOT_FOUND, "visual not found");
        }
        Err(_) => return text_response(StatusCode::NOT_FOUND, "visual not found"),
    };

    if !file_meta.file_type().is_file() {
        return text_response(StatusCode::BAD_REQUEST, "visual target is not a regular file");
    }

    let (Ok(canon_root), Ok(canon_candidate)) = (fs::canonicalize(root), fs::canonicalize(&candidate))
    else {
        return text_response(StatusCode::BAD_REQUEST, "visual path resolution failed");
    };
    if !canon_candidate.starts_with(&canon_root) {
        return text_response(StatusCode::BAD_REQUEST, "visual path escapes root");
    }

    if file_meta.len() > MAX_VISUAL_BYTES {
        return text_response(StatusCode::PAYLOAD_TOO_LARGE, "visual exceeds 512 KiB limit");
    }

    let bytes = match fs::read(&candidate) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return text_response(StatusCode::NOT_FOUND, "visual not found");
        }
        Err(_) => return text_response(StatusCode::NOT_FOUND, "visual could not be read"),
    };
    if bytes.len() as u64 > MAX_VISUAL_BYTES {
        return text_response(StatusCode::PAYLOAD_TOO_LARGE, "visual exceeds 512 KiB limit");
    }

    let raw_html = String::from_utf8_lossy(&bytes);
    let injected = inject_bridge(&raw_html, &theme, &token, modal);

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .header("Content-Security-Policy", VISUAL_CSP)
        .body(injected.into_bytes())
        .unwrap_or_else(|_| text_response(StatusCode::INTERNAL_SERVER_ERROR, "response build error"))
}

fn parse_visual_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/v/")?;
    let (scope, file) = rest.split_once('/')?;
    if scope.is_empty() || file.is_empty() || file.contains('/') {
        return None;
    }
    Some((scope, file))
}

fn parse_query_params(query: &str) -> (String, String, bool) {
    let mut theme = String::from("dark");
    let mut token = String::new();
    let mut modal = false;

    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, val) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        match key {
            "theme" => theme = val.to_string(),
            "token" => token = val.to_string(),
            "mode" => modal = val.eq_ignore_ascii_case("modal"),
            _ => {}
        }
    }

    (theme, token, modal)
}

fn text_response(status: StatusCode, body: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .body(body.as_bytes().to_vec())
        .unwrap_or_else(|_| Response::new(body.as_bytes().to_vec()))
}

// ---------------------------------------------------------------------------
// Agent guidance that is text rather than an extension
// ---------------------------------------------------------------------------

// `pi-visuals.ts` is deployed, and loaded, by `pi_ext.rs` with the rest of this app's
// pi extensions; what stays here is the guidance an agent takes as text.

/// The visuals guidance for an agent that takes its guidance as text: one line naming
/// the directory to save into.
///
/// Deliberately avoids double quotes, newlines, and `cmd.exe` metacharacters
/// (`%`, `!`, `&`, `|`, `<`, `>`, `^`) so it survives launch through an npm
/// `.cmd` shim on Windows while matching `pi-visuals.ts`'s rules.
fn visuals_prompt(visuals_dir: &Path) -> String {
    let dir = visuals_dir.display();
    format!(
        "Inline HTML Visuals: save a complete single-file .html (max 512 KB) directly in MT_CHAT_VISUALS_DIR ({dir}) using a new filename each time (letters, digits, ., _, -, ending in .html, e.g. latency-by-region-7c1e.html). \
Inline styles, scripts, and data; prefer lightweight inline SVG/CSS. External libraries and fonts may load only from cdn.jsdelivr.net, unpkg.com, cdnjs.cloudflare.com, esm.sh, fonts.googleapis.com, fonts.gstatic.com. \
No fetch/XHR/WS requests and no audio/video elements. Never size to 100vh because the frame auto-fits content height. \
Use host theme tokens (--background, --foreground, --card, --card-foreground, --muted, --muted-foreground, --primary, --primary-foreground, --accent, --accent-foreground, --border, --radius, --font-sans, --font-mono, --chart-1..--chart-5) with browser-readable fallbacks and never redefine them on :root. \
Embed on its own line outside code blocks: ::visual{{file='latency-by-region-7c1e.html' title='Latency by region'}} (bare filename, optional title, max 8 per reply)."
    )
}

/// Inline HTML Visuals guidance for a session that takes its guidance as text, naming the
/// directory it saves into — the same text for every such agent: Claude's
/// `--append-system-prompt` and Codex's `developerInstructions` both carry exactly this.
///
/// `None` when the session has no directory of its own to name.
pub fn agent_system_prompt(session_id: &str) -> Option<String> {
    let dir = session_dir_in(&visuals_root(), session_id, None)?;
    Some(visuals_prompt(&dir))
}

/// [`agent_system_prompt`] under the name of the agent it was written for: Claude takes
/// it as `--append-system-prompt`, which is why it stays `cmd.exe`-safe.
pub fn claude_system_prompt(session_id: &str) -> Option<String> {
    agent_system_prompt(session_id)
}

/// The "ask in cards, not in prose" rule for a chat whose owner is a person, written
/// the way `pi-visuals.ts` writes `## Asking the Owner` for pi. One line, and as free
/// of quotes/newlines/`cmd.exe` metacharacters as [`visuals_prompt`], because it rides
/// the same `--append-system-prompt` / `developerInstructions` argument.
///
/// Bot chats skip it: their preamble carries the full rule plus the `mt-bot item ask`
/// approval half.
pub fn asking_prompt() -> &'static str {
    "Asking the owner: when a decision is the owner's to make, use the question tool (AskUserQuestion or requestUserInput) if it is available, so the answer arrives as clickable option cards with the recommended option first; ask the whole set at once and never write a/b/c or Option 1/2/3 lists as chat text."
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-chat-visuals-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp visuals root");
        dir
    }

    #[test]
    fn scope_and_filename_validation_rejects_traversal_and_bad_names() {
        assert!(is_valid_scope("tab_1"));
        assert!(is_valid_scope("conv-0196-abcd"));
        assert!(is_valid_scope("_inline"));
        assert!(!is_valid_scope(""));
        assert!(!is_valid_scope(&"a".repeat(129)));
        assert!(!is_valid_scope("../escape"));
        assert!(!is_valid_scope("a/b"));
        assert!(!is_valid_scope("a\\b"));
        assert!(!is_valid_scope("a.b"));
        assert!(!is_valid_scope("tab 1"));

        assert!(is_valid_filename("latency-by-region-7c1e.html"));
        assert!(is_valid_filename("a.b_c-1.html"));
        assert!(!is_valid_filename(""));
        assert!(!is_valid_filename(".html"));
        assert!(!is_valid_filename(".hidden.html"));
        assert!(!is_valid_filename("a..b.html"));
        assert!(!is_valid_filename("../evil.html"));
        assert!(!is_valid_filename("dir/file.html"));
        assert!(!is_valid_filename("dir\\file.html"));
        assert!(!is_valid_filename("chart.HTML"));
        assert!(!is_valid_filename("chart.htm"));
        assert!(!is_valid_filename("chart.svg"));
        assert!(!is_valid_filename("with space.html"));
        assert!(!is_valid_filename(&format!("{}.html", "x".repeat(156))));

        assert_eq!(sanitize_scope("  tab-1  ").as_deref(), Some("tab-1"));
        assert_eq!(
            sanitize_scope("conv:123/abc").as_deref(),
            Some("conv_123_abc")
        );
        assert_eq!(sanitize_scope(""), None);
        assert_eq!(sanitize_scope("   "), None);
        assert_eq!(sanitize_scope(".."), None);
        assert_eq!(sanitize_scope("///"), None);
        assert_eq!(sanitize_scope("_inline"), None);
        assert_eq!(sanitize_scope(&"a".repeat(129)), None);
    }

    #[test]
    fn session_dir_prefers_conversation_id_and_falls_back_to_tab_id() {
        let root = Path::new("C:\\visuals");
        assert_eq!(
            session_dir_in(root, "tab-1", Some("conv-9")),
            Some(root.join("conv-9"))
        );
        assert_eq!(
            session_dir_in(root, "tab-1", None),
            Some(root.join("tab-1"))
        );
        assert_eq!(
            session_dir_in(root, "tab-1", Some("../bad")),
            Some(root.join("tab-1"))
        );
        assert_eq!(
            session_dir_in(root, "tab-1", Some("_inline")),
            Some(root.join("tab-1"))
        );
        assert_eq!(session_dir_in(root, "../bad", None), None);
        assert_eq!(session_dir_in(root, "_inline", None), None);
    }

    #[test]
    fn resolve_visual_follows_search_order_and_cross_tab_fallback() {
        let root = temp_root("resolve");

        let tab_dir = root.join("tab-1");
        let conv_dir = root.join("conv-1");
        let old_dir = root.join("old-tab");
        let inline_dir = root.join(INLINE_SCOPE);
        fs::create_dir_all(&tab_dir).unwrap();
        fs::create_dir_all(&conv_dir).unwrap();
        fs::create_dir_all(&old_dir).unwrap();
        fs::create_dir_all(&inline_dir).unwrap();

        fs::write(tab_dir.join("shared.html"), "<p>from tab</p>").unwrap();
        fs::write(conv_dir.join("shared.html"), "<p>from conv</p>").unwrap();
        fs::write(conv_dir.join("conv-only.html"), "<p>conv</p>").unwrap();
        fs::write(old_dir.join("resumed.html"), "<p>old</p>").unwrap();
        fs::write(inline_dir.join("inline-only.html"), "<p>inline</p>").unwrap();
        fs::write(tab_dir.join("empty.html"), "").unwrap();
        fs::write(
            tab_dir.join("too-big.html"),
            vec![b'a'; (MAX_VISUAL_BYTES + 1) as usize],
        )
        .unwrap();

        // 1. tab_id wins over conversation_id when both contain the file.
        let hit = resolve_visual_in(&root, "tab-1", Some("conv-1"), "shared.html").unwrap();
        assert_eq!(hit.url, "http://mtvisual.localhost/v/tab-1/shared.html");
        assert_eq!(hit.size, "<p>from tab</p>".len() as u64);

        // 2. conversation_id resolves when tab_id does not have the file.
        let hit = resolve_visual_in(&root, "tab-1", Some("conv-1"), "conv-only.html").unwrap();
        assert_eq!(hit.url, "http://mtvisual.localhost/v/conv-1/conv-only.html");

        // 3. Cross-tab fallback locates visuals from another valid scope dir.
        let hit = resolve_visual_in(&root, "tab-new", Some("conv-new"), "resumed.html").unwrap();
        assert_eq!(hit.url, "http://mtvisual.localhost/v/old-tab/resumed.html");

        // `_inline` is skipped during cross-tab fallback.
        assert_eq!(
            resolve_visual_in(&root, "tab-new", Some("conv-new"), "inline-only.html"),
            None
        );

        // Empty, oversized, and traversal filenames are rejected.
        assert_eq!(resolve_visual_in(&root, "tab-1", None, "empty.html"), None);
        assert_eq!(resolve_visual_in(&root, "tab-1", None, "too-big.html"), None);
        assert_eq!(
            resolve_visual_in(&root, "tab-1", None, "../old-tab/resumed.html"),
            None
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_inline_visual_deduplicates_and_enforces_size_limit() {
        let root = temp_root("inline");

        let html = "<!doctype html><html><body><div>Chart</div></body></html>";
        let first = prepare_inline_visual_in(&root, html).unwrap();
        let second = prepare_inline_visual_in(&root, html).unwrap();
        assert_eq!(first, second);
        assert!(first.url.starts_with("http://mtvisual.localhost/v/_inline/"));
        assert!(first.url.ends_with(".html"));
        assert_eq!(first.size, html.len() as u64);
        assert!(Path::new(&first.path).is_file());

        // Filename is 16 lowercase hex chars + `.html`.
        let fname = Path::new(&first.path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap();
        assert_eq!(fname.len(), 16 + 5);
        assert!(is_valid_filename(fname));

        assert!(prepare_inline_visual_in(&root, "   ").is_err());

        let oversized = "x".repeat((MAX_VISUAL_BYTES + 1) as usize);
        assert!(prepare_inline_visual_in(&root, &oversized).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inject_bridge_places_correctly_and_does_not_lock_window_open() {
        // 1. After <head> (case-insensitive, with attributes), not confused by <header>.
        let with_head = "<!DOCTYPE html><html><HEAD lang=\"en\"><title>T</title></HEAD><body><header>H</header></body></html>";
        let out = inject_bridge(with_head, "light", "tok_123", false);
        let head_end = with_head.find("<title>").unwrap();
        assert!(out[..head_end].eq_ignore_ascii_case(&with_head[..head_end]));
        assert!(out[head_end..].starts_with("<style data-mt-visual-bridge>"));
        assert!(out.contains("color-scheme: light;"));
        assert!(out.contains("overflow-y: hidden;"));
        assert!(out.contains("var TOKEN = \"tok_123\";"));
        assert!(out.contains("mt-visual-height"));
        assert!(out.contains("mt-visual-error"));
        assert!(out.contains("mt-visual-theme"));
        assert!(out.contains("mt-theme-change"));
        assert!(out.contains("ResizeObserver"));
        assert!(out.contains("MutationObserver"));
        assert!(
            !out.contains("window.open"),
            "bridge must never define or freeze window.open"
        );

        // 2. No <head> (only <header>), falls back to after <html>.
        let with_html_only = "<!doctype html><html class=\"x\"><body><header>Hi</header></body></html>";
        let out2 = inject_bridge(with_html_only, "dark", "bad\"token", true);
        let html_end = with_html_only.find("<body>").unwrap();
        assert!(out2[html_end..].starts_with("<style data-mt-visual-bridge>"));
        assert!(out2.contains("color-scheme: dark;"));
        assert!(out2.contains("overflow-y: auto;"));
        assert!(out2.contains("var TOKEN = \"\";"));

        // 3. Only <!doctype ...>, inserts after doctype.
        let doctype_only = "<!DOCTYPE html><div>Hello</div>";
        let out3 = inject_bridge(doctype_only, "unknown", "t-1", false);
        let dt_end = doctype_only.find("<div>").unwrap();
        assert!(out3[dt_end..].starts_with("<style data-mt-visual-bridge>"));
        assert!(out3.contains("color-scheme: dark;"));

        // 4. Plain fragment, prepends to start.
        let fragment = "<header>Top</header><p>Body</p>";
        let out4 = inject_bridge(fragment, "dark", "t-2", false);
        assert!(out4.starts_with("<style data-mt-visual-bridge>"));
        assert!(out4.ends_with(fragment));
    }

    #[test]
    fn protocol_handler_status_codes_and_security_headers() {
        let root = temp_root("protocol");
        let scope_dir = root.join("tab-1");
        let inline_dir = root.join(INLINE_SCOPE);
        fs::create_dir_all(&scope_dir).unwrap();
        fs::create_dir_all(&inline_dir).unwrap();
        fs::write(
            scope_dir.join("chart.html"),
            "<!doctype html><html><head></head><body><h1>OK</h1></body></html>",
        )
        .unwrap();
        fs::write(
            inline_dir.join("0123456789abcdef.html"),
            "<div>inline</div>",
        )
        .unwrap();
        fs::write(
            scope_dir.join("huge.html"),
            vec![b'x'; (MAX_VISUAL_BYTES + 1) as usize],
        )
        .unwrap();

        // 200 OK with CSP, no-store, nosniff, and injected bridge.
        let req = Request::builder()
            .method(Method::GET)
            .uri("http://mtvisual.localhost/v/tab-1/chart.html?theme=light&token=abc_9&mode=modal")
            .body(Vec::new())
            .unwrap();
        let res = handle_protocol_request_in(&root, req);
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/html; charset=utf-8"
        );
        assert_eq!(res.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
        assert_eq!(res.headers().get("X-Content-Type-Options").unwrap(), "nosniff");
        assert_eq!(res.headers().get("Content-Security-Policy").unwrap(), VISUAL_CSP);
        let body = String::from_utf8(res.into_body()).unwrap();
        assert!(body.contains("data-mt-visual-bridge"));
        assert!(body.contains("color-scheme: light;"));
        assert!(body.contains("overflow-y: auto;"));
        assert!(body.contains("var TOKEN = \"abc_9\";"));

        // 200 OK for `_inline` scope.
        let req = Request::builder()
            .method(Method::GET)
            .uri("http://mtvisual.localhost/v/_inline/0123456789abcdef.html?theme=dark&token=t1")
            .body(Vec::new())
            .unwrap();
        assert_eq!(handle_protocol_request_in(&root, req).status(), StatusCode::OK);

        // 405 Method Not Allowed.
        let req = Request::builder()
            .method(Method::POST)
            .uri("http://mtvisual.localhost/v/tab-1/chart.html")
            .body(Vec::new())
            .unwrap();
        assert_eq!(
            handle_protocol_request_in(&root, req).status(),
            StatusCode::METHOD_NOT_ALLOWED
        );

        // 400 Bad Request on invalid path / traversal / bad filename.
        for bad_uri in [
            "http://mtvisual.localhost/other/tab-1/chart.html",
            "http://mtvisual.localhost/v/tab-1/../secret.html",
            "http://mtvisual.localhost/v/tab-1/%2e%2e.html",
            "http://mtvisual.localhost/v/tab-1/chart.js",
            "http://mtvisual.localhost/v/bad.scope/chart.html",
        ] {
            let req = Request::builder()
                .method(Method::GET)
                .uri(bad_uri)
                .body(Vec::new())
                .unwrap();
            let res = handle_protocol_request_in(&root, req);
            assert_eq!(res.status(), StatusCode::BAD_REQUEST, "expected 400 for {bad_uri}");
            assert_eq!(
                res.headers().get(header::CONTENT_TYPE).unwrap(),
                "text/plain; charset=utf-8"
            );
        }

        // 404 Not Found.
        let req = Request::builder()
            .method(Method::GET)
            .uri("http://mtvisual.localhost/v/tab-1/missing.html")
            .body(Vec::new())
            .unwrap();
        assert_eq!(
            handle_protocol_request_in(&root, req).status(),
            StatusCode::NOT_FOUND
        );

        // 413 Payload Too Large.
        let req = Request::builder()
            .method(Method::GET)
            .uri("http://mtvisual.localhost/v/tab-1/huge.html")
            .body(Vec::new())
            .unwrap();
        assert_eq!(
            handle_protocol_request_in(&root, req).status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cleanup_before_deletes_old_html_and_prunes_empty_subdirs() {
        let root = temp_root("cleanup");
        let stale_dir = root.join("old-session");
        let mixed_dir = root.join("active-session");
        fs::create_dir_all(&stale_dir).unwrap();
        fs::create_dir_all(&mixed_dir).unwrap();

        let old_file = stale_dir.join("a.html");
        let keep_non_html = mixed_dir.join("notes.txt");
        let fresh_file = mixed_dir.join("b.html");
        fs::write(&old_file, "<p>old</p>").unwrap();
        fs::write(&keep_non_html, "keep").unwrap();
        fs::write(&fresh_file, "<p>fresh</p>").unwrap();

        // Future cutoff deletes every `.html` file created just now; `notes.txt`
        // keeps `mixed_dir` non-empty while `stale_dir` is pruned.
        let future = SystemTime::now() + Duration::from_secs(60);
        let removed = cleanup_before(&root, future);
        assert_eq!(removed, 2);
        assert!(!stale_dir.exists(), "empty subdir should be removed");
        assert!(mixed_dir.exists(), "non-empty subdir should remain");
        assert!(keep_non_html.exists(), "non-.html file should remain");
        assert!(!fresh_file.exists());

        // Past cutoff removes nothing.
        fs::create_dir_all(&stale_dir).unwrap();
        fs::write(&old_file, "<p>new</p>").unwrap();
        let past = SystemTime::now() - Duration::from_secs(60);
        assert_eq!(cleanup_before(&root, past), 0);
        assert!(old_file.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_claude_prompt_is_well_formed_and_one_line() {
        let root = temp_root("prompt");
        let prompt = visuals_prompt(&root.join("sess-1"));
        assert!(prompt.contains("MT_CHAT_VISUALS_DIR"));
        assert!(prompt.contains("::visual{"));
        assert!(prompt.contains("100vh"));
        assert!(!prompt.contains('\n'));
        for bad in ['"', '%', '!', '&', '|', '<', '>', '^'] {
            assert!(
                !prompt.contains(bad),
                "claude prompt should stay cmd.exe-safe (found {bad:?})"
            );
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn claude_and_codex_read_the_same_guidance_for_a_session_of_their_own() {
        let prompt = agent_system_prompt("sess-1").expect("a session scope gets guidance");
        assert_eq!(
            prompt,
            visuals_prompt(&session_dir_in(&visuals_root(), "sess-1", None).unwrap())
        );
        assert_eq!(claude_system_prompt("sess-1"), Some(prompt));
        // Guidance names a folder to save into; with no valid folder there is none.
        for bad in ["", "../bad", "a/b", INLINE_SCOPE] {
            assert_eq!(agent_system_prompt(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_asking_prompt_names_the_tool_and_stays_cmd_safe() {
        let prompt = asking_prompt();
        // The same names the renderer turns into option cards.
        assert!(prompt.contains("AskUserQuestion"));
        assert!(prompt.contains("requestUserInput"));
        assert!(prompt.contains("option cards"));
        assert!(prompt.contains("recommended option first"));
        assert!(!prompt.contains('\n'));
        for bad in ['"', '%', '!', '&', '|', '<', '>', '^'] {
            assert!(
                !prompt.contains(bad),
                "asking prompt should stay cmd.exe-safe (found {bad:?})"
            );
        }
    }
}
