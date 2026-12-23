//! Design Mode injection protocol, 16-byte nonce verification, metadata parsing,
//! and Chat Markdown formatting for picked WebView2 elements.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// Nonce entropy size in bytes (16 bytes -> 32 lowercase hex characters).
pub const DESIGN_NONCE_BYTES: usize = 16;
/// Encoded hex length of a Design Mode nonce.
pub const DESIGN_NONCE_HEX_LEN: usize = DESIGN_NONCE_BYTES * 2;
/// Hard byte cap for incoming IPC messages from the page (64 KiB).
pub const MAX_IPC_PAYLOAD_BYTES: usize = 64 * 1024;
/// Maximum retained selector length in characters.
pub const MAX_SELECTOR_CHARS: usize = 512;
/// Maximum retained tag/id/class/style value length.
pub const MAX_FIELD_CHARS: usize = 128;
/// Maximum retained text excerpt length in characters.
pub const MAX_TEXT_CHARS: usize = 400;
/// Maximum retained React source file path length.
pub const MAX_SOURCE_CHARS: usize = 256;
/// Maximum number of computed style entries kept per pick.
pub const MAX_STYLE_ENTRIES: usize = 12;
/// Maximum number of classes kept per pick.
pub const MAX_CLASS_ENTRIES: usize = 12;

const IPC_CHANNEL: &str = "mt-design-mode";

const ALLOWED_STYLE_KEYS: [&str; 12] = [
    "display",
    "position",
    "color",
    "background-color",
    "font-family",
    "font-size",
    "font-weight",
    "line-height",
    "padding",
    "margin",
    "border",
    "border-radius",
];
/// Maximum length per computed style value rendered into Chat Markdown.
pub const MAX_MARKDOWN_STYLE_VALUE_CHARS: usize = 48;
const MARKDOWN_STYLE_KEYS: [&str; 5] = ["display", "color", "background-color", "font-size", "font-weight"];

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Viewport-relative CSS pixel bounds and device pixel ratio for a picked element.
#[derive(Debug, Clone, PartialEq)]
pub struct ElementRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub dpr: f64,
    pub viewport_width: f64,
    pub viewport_height: f64,
}

/// Optional React development fiber `_debugSource` location extracted from the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactDebugSource {
    pub file_name: String,
    pub line_number: Option<u32>,
    pub column_number: Option<u32>,
    pub component_name: Option<String>,
}

/// Validated, sanitized metadata for a single element picked in Design Mode.
#[derive(Debug, Clone, PartialEq)]
pub struct PickedElement {
    pub url: String,
    pub selector: String,
    pub in_shadow_dom: bool,
    pub tag: String,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub rect: ElementRect,
    pub styles: Vec<(String, String)>,
    pub text: Option<String>,
    pub react_source: Option<ReactDebugSource>,
}

/// Complete payload emitted by the browser window to the host app for Chat injection.
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserElementPick {
    pub element: PickedElement,
    pub markdown: String,
    pub png_bytes: Vec<u8>,
    pub attachment_name: String,
    pub capture_note: Option<String>,
}

/// Host callback invoked whenever Design Mode finishes capturing a picked element.
pub type PickCallback = Arc<dyn Fn(BrowserElementPick) + Send + Sync>;

/// Lightweight status banner message displayed in the browser window during Design Mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignFeedback {
    pub ok: bool,
    pub message: String,
}

/// Verified IPC messages received from the injected Design Mode script.
#[derive(Debug, Clone, PartialEq)]
pub enum DesignIpcMessage {
    Picked(PickedElement),
    Exited,
}

/// Reasons an incoming Design Mode IPC message was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesignIpcError {
    Inactive,
    PayloadTooLarge { size: usize, limit: usize },
    InvalidJson,
    InvalidNonce,
    UnknownMessageType,
    InvalidPayload(&'static str),
}

/// Generate a fresh 16-byte (32-char lowercase hex) unpredictable nonce using
/// OS-seeded `RandomState` entropy mixed with monotonic/process/timing state.
pub fn generate_design_nonce() -> String {
    let seq = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let instant_bits = Instant::now();
    let pid = std::process::id();

    let mut bytes = [0u8; DESIGN_NONCE_BYTES];
    for chunk_idx in 0..2 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(seq);
        hasher.write_u128(now_ns);
        hasher.write_u32(pid);
        hasher.write_usize(chunk_idx);
        hasher.write_u64((&instant_bits as *const Instant) as usize as u64);
        let word = hasher.finish();
        let start = chunk_idx * 8;
        bytes[start..start + 8].copy_from_slice(&word.to_le_bytes());
    }

    let mut out = String::with_capacity(DESIGN_NONCE_HEX_LEN);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Constant-time byte slice equality used for nonce verification.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&lhs, &rhs) in a.iter().zip(b.iter()) {
        diff |= lhs ^ rhs;
    }
    diff == 0
}

/// Validate size, JSON schema, channel, 16-byte nonce, and field bounds for
/// an incoming `window.ipc.postMessage` payload from the WebView2 page.
pub fn parse_design_ipc_message(
    raw: &str,
    expected_nonce: Option<&str>,
) -> Result<DesignIpcMessage, DesignIpcError> {
    let Some(expected) = expected_nonce else {
        return Err(DesignIpcError::Inactive);
    };
    if raw.len() > MAX_IPC_PAYLOAD_BYTES {
        return Err(DesignIpcError::PayloadTooLarge {
            size: raw.len(),
            limit: MAX_IPC_PAYLOAD_BYTES,
        });
    }
    let value: Value = serde_json::from_str(raw).map_err(|_| DesignIpcError::InvalidJson)?;
    let channel = value.get("channel").and_then(Value::as_str).unwrap_or("");
    if channel != IPC_CHANNEL {
        return Err(DesignIpcError::InvalidNonce);
    }
    let nonce = value.get("nonce").and_then(Value::as_str).unwrap_or("");
    if nonce.len() != DESIGN_NONCE_HEX_LEN
        || expected.len() != DESIGN_NONCE_HEX_LEN
        || !constant_time_eq(nonce.as_bytes(), expected.as_bytes())
    {
        return Err(DesignIpcError::InvalidNonce);
    }

    match value.get("type").and_then(Value::as_str) {
        Some("exit") => Ok(DesignIpcMessage::Exited),
        Some("pick") => parse_picked_element(&value).map(DesignIpcMessage::Picked),
        _ => Err(DesignIpcError::UnknownMessageType),
    }
}

fn parse_picked_element(root: &Value) -> Result<PickedElement, DesignIpcError> {
    let selector = root
        .get("selector")
        .and_then(Value::as_str)
        .map(|s| sanitize_single_line(s, MAX_SELECTOR_CHARS))
        .filter(|s| !s.is_empty())
        .ok_or(DesignIpcError::InvalidPayload("missing selector"))?;
    let in_shadow_dom = root.get("inShadowDom").and_then(Value::as_bool)
        .unwrap_or_else(|| selector.contains(" >> "));

    let tag = root
        .get("tag")
        .and_then(Value::as_str)
        .map(|s| sanitize_single_line(s, MAX_FIELD_CHARS).to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .ok_or(DesignIpcError::InvalidPayload("missing tag"))?;

    let url = root
        .get("url")
        .and_then(Value::as_str)
        .map(|s| sanitize_single_line(s, MAX_SELECTOR_CHARS))
        .unwrap_or_default();

    let id = root
        .get("id")
        .and_then(Value::as_str)
        .map(|s| sanitize_single_line(s, MAX_FIELD_CHARS))
        .filter(|s| !s.is_empty());

    let classes = root
        .get("classes")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| sanitize_single_line(s, MAX_FIELD_CHARS))
                .filter(|s| !s.is_empty())
                .take(MAX_CLASS_ENTRIES)
                .collect()
        })
        .unwrap_or_default();

    let rect = parse_element_rect(
        root.get("rect")
            .ok_or(DesignIpcError::InvalidPayload("missing rect"))?,
    )?;

    let styles = parse_styles(root.get("styles"));

    let text = root
        .get("text")
        .and_then(Value::as_str)
        .map(|s| collapse_and_truncate(s, MAX_TEXT_CHARS))
        .filter(|s| !s.is_empty());

    let react_source = parse_react_source(root.get("reactSource"));

    Ok(PickedElement {
        url,
        selector,
        in_shadow_dom,
        tag,
        id,
        classes,
        rect,
        styles,
        text,
        react_source,
    })
}

fn parse_element_rect(v: &Value) -> Result<ElementRect, DesignIpcError> {
    let x = finite_f64(v.get("x")).ok_or(DesignIpcError::InvalidPayload("invalid rect.x"))?;
    let y = finite_f64(v.get("y")).ok_or(DesignIpcError::InvalidPayload("invalid rect.y"))?;
    let width =
        finite_f64(v.get("width")).ok_or(DesignIpcError::InvalidPayload("invalid rect.width"))?;
    let height =
        finite_f64(v.get("height")).ok_or(DesignIpcError::InvalidPayload("invalid rect.height"))?;
    let viewport_width = finite_f64(v.get("viewportWidth"))
        .ok_or(DesignIpcError::InvalidPayload("invalid viewportWidth"))?;
    let viewport_height = finite_f64(v.get("viewportHeight"))
        .ok_or(DesignIpcError::InvalidPayload("invalid viewportHeight"))?;
    let dpr = finite_f64(v.get("dpr")).unwrap_or(1.0).clamp(0.5, 8.0);

    if width < 0.0 || height < 0.0 || viewport_width <= 0.0 || viewport_height <= 0.0 {
        return Err(DesignIpcError::InvalidPayload("non-positive rect dimensions"));
    }

    Ok(ElementRect {
        x,
        y,
        width,
        height,
        dpr,
        viewport_width,
        viewport_height,
    })
}

fn parse_styles(value: Option<&Value>) -> Vec<(String, String)> {
    let Some(obj) = value.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for key in ALLOWED_STYLE_KEYS {
        if out.len() >= MAX_STYLE_ENTRIES {
            break;
        }
        if let Some(raw) = obj.get(key).and_then(Value::as_str) {
            let cleaned = sanitize_single_line(raw, MAX_FIELD_CHARS);
            if !cleaned.is_empty() {
                out.push((key.to_string(), cleaned));
            }
        }
    }
    out
}

fn parse_react_source(value: Option<&Value>) -> Option<ReactDebugSource> {
    let obj = value?.as_object()?;
    let file_name = obj
        .get("fileName")
        .and_then(Value::as_str)
        .map(|s| sanitize_single_line(s, MAX_SOURCE_CHARS))
        .filter(|s| !s.is_empty())?;
    let line_number = obj
        .get("lineNumber")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n > 0);
    let column_number = obj
        .get("columnNumber")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n > 0);
    let component_name = obj
        .get("componentName")
        .and_then(Value::as_str)
        .map(|s| sanitize_single_line(s, MAX_FIELD_CHARS))
        .filter(|s| !s.is_empty());
    Some(ReactDebugSource {
        file_name,
        line_number,
        column_number,
        component_name,
    })
}

fn finite_f64(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|n| n.is_finite())
}

fn sanitize_single_line(input: &str, max_chars: usize) -> String {
    let collapsed = collapse_whitespace(input);
    truncate_chars(&collapsed, max_chars)
}

fn collapse_and_truncate(input: &str, max_chars: usize) -> String {
    let collapsed = collapse_whitespace(input);
    truncate_chars(&collapsed, max_chars)
}

fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(MAX_TEXT_CHARS + 32));
    let mut prev_space = true;
    for ch in input.chars() {
        if ch.is_control() && !ch.is_whitespace() {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = input.chars().count();
    if count <= max_chars {
        return input.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = input.chars().take(keep).collect();
    out.push('…');
    out
}

/// Format an inline code span resilient to embedded backticks.
fn inline_code(text: &str) -> String {
    let mut longest_run = 0usize;
    let mut current_run = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            current_run += 1;
            longest_run = longest_run.max(current_run);
        } else {
            current_run = 0;
        }
    }
    let fence = "`".repeat(longest_run + 1);
    let pad = if text.starts_with('`') || text.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{text}{pad}{fence}")
}

/// Format a picked element into a concise, readable Markdown block for the Chat composer.
pub fn format_element_markdown(element: &PickedElement) -> String {
    let mut lines = Vec::with_capacity(8);
    let w = element.rect.width.round().max(0.0) as u64;
    let h = element.rect.height.round().max(0.0) as u64;
    lines.push(format!("### Browser Element (`<{}>`, {w}×{h}px)", element.tag));

    if !element.url.is_empty() {
        lines.push(format!("- **URL**: {}", inline_code(&element.url)));
    }
    let shadow_note = if element.in_shadow_dom { " (inside shadow DOM)" } else { "" };
    lines.push(format!("- **Selector**: {}{shadow_note}", inline_code(&element.selector)));

    if let Some(src) = &element.react_source {
        let loc = match (src.line_number, src.column_number) {
            (Some(line), Some(col)) => format!("{}:{line}:{col}", src.file_name),
            (Some(line), None) => format!("{}:{line}", src.file_name),
            _ => src.file_name.clone(),
        };
        if let Some(comp) = &src.component_name {
            lines.push(format!(
                "- **Source**: {} ({})",
                inline_code(comp),
                inline_code(&loc)
            ));
        } else {
            lines.push(format!("- **Source**: {}", inline_code(&loc)));
        }
    }

    let summary = element
        .styles
        .iter()
        .filter(|(k, _)| MARKDOWN_STYLE_KEYS.contains(&k.as_str()))
        .map(|(k, v)| format!("{k}: {}", truncate_chars(v, MAX_MARKDOWN_STYLE_VALUE_CHARS)))
        .collect::<Vec<_>>()
        .join("; ");
    if !summary.is_empty() {
        lines.push(format!("- **Styles**: {}", inline_code(&summary)));
    }

    if let Some(text) = &element.text {
        let escaped = text.replace('\n', " ");
        lines.push(format!("- **Text**: {}", inline_code(&escaped)));
    }

    lines.join("\n")
}

/// Build a sanitized `.png` attachment filename for a picked element.
pub fn build_attachment_name(element: &PickedElement) -> String {
    let tag: String = element
        .tag
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(24)
        .collect();
    let tag = if tag.is_empty() { "element" } else { &tag };
    let w = element.rect.width.round().max(0.0) as u64;
    let h = element.rect.height.round().max(0.0) as u64;
    format!("browser-{tag}-{w}x{h}.png")
}

pub use crate::design_mode_script::{
    build_disable_script, build_enable_script, build_set_overlay_visible_script,
};

#[cfg(test)]
#[path = "design_mode_tests.rs"]
mod tests;
