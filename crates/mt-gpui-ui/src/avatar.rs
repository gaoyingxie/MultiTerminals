//! Unified bot/user avatar resolution, embedded mascot SVG cache and circular
//! GPUI avatar rendering.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use base64::Engine as _;
use gpui::prelude::*;
use gpui::{
    div, img, px, AnyElement, App, FontWeight, Hsla, Image, ImageFormat, ImageSource, IntoElement,
    RenderOnce, SharedString, Window,
};
use mt_gpui_theme::GraphiteTheme;
use mt_host::lock::LockOrRecover;

/// Complete catalogue of embedded 0.9.9 bot mascot IDs.
pub const BOT_MASCOT_IDS: [&str; 20] = [
    "A1", "B1", "D1", "E1", "F1", "G1", "H1", "H2", "I1", "J1", "K2", "L2", "M1", "N1", "O1",
    "P3", "Q1", "R3", "S2", "T1",
];

/// Retired mascots still decoded for existing records, but excluded from new picks.
pub const RETIRED_MASCOTS: [&str; 1] = ["S2"];

pub fn pickable_mascot_ids() -> Vec<&'static str> {
    BOT_MASCOT_IDS.iter().copied().filter(|id| !RETIRED_MASCOTS.contains(id)).collect()
}

pub fn is_bot_mascot_id(value: &str) -> bool {
    BOT_MASCOT_IDS.contains(&value)
}

pub fn mascot_avatar(id: &str) -> String {
    format!("mascot:{id}")
}

/// Explicit avatar specifier parsed from a persisted avatar string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedAvatar {
    Mascot(String),
    Upload(String),
    Emoji(String),
    Initials(String),
}

/// Backwards-compatible alias used by Bots/Groups models.
pub type ParsedBotAvatar = ParsedAvatar;

fn is_emoji_avatar(value: &str) -> bool {
    value.chars().any(|c| {
        let u = c as u32;
        (0x1F000..=0x1FAFF).contains(&u)
            || (0x2600..=0x27BF).contains(&u)
            || (0x1F1E6..=0x1F1FF).contains(&u)
    })
}

pub fn parse_avatar(value: &str) -> Option<ParsedAvatar> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(id) = trimmed.strip_prefix("mascot:") {
        return is_bot_mascot_id(id).then(|| ParsedAvatar::Mascot(id.to_string()));
    }
    if trimmed.starts_with("data:image/") {
        return Some(ParsedAvatar::Upload(trimmed.to_string()));
    }
    if let Some(text) = trimmed.strip_prefix("text:") {
        let text = text.trim();
        return (!text.is_empty())
            .then(|| ParsedAvatar::Initials(text.chars().take(3).collect::<String>().to_uppercase()));
    }
    is_emoji_avatar(trimmed).then(|| ParsedAvatar::Emoji(trimmed.to_string()))
}

pub fn parse_bot_avatar(value: &str) -> Option<ParsedBotAvatar> {
    parse_avatar(value)
}

/// Deterministic FNV-1a (UTF-16) mascot assignment matching the 0.9.9 JS model.
pub fn hash_mascot_id(seed: &str) -> &'static str {
    let mut hash: u32 = 2166136261;
    for unit in seed.encode_utf16() {
        hash ^= unit as u32;
        hash = hash.wrapping_mul(16777619);
    }
    let pool = pickable_mascot_ids();
    pool[(hash as usize) % pool.len()]
}

pub fn bot_fallback_initials(name: &str, explicit_avatar: Option<&str>) -> String {
    let trimmed = explicit_avatar.unwrap_or("").trim();
    if !trimmed.is_empty() && !trimmed.starts_with("mascot:") && !trimmed.starts_with("data:image/") {
        let clean = trimmed.strip_prefix("text:").unwrap_or(trimmed).trim();
        if !clean.is_empty() {
            return clean.chars().take(3).collect();
        }
    }
    let words: Vec<&str> = name.split_whitespace().filter(|w| !w.is_empty()).collect();
    match words.as_slice() {
        [] => "B".to_string(),
        [only] => only.chars().take(2).collect::<String>().to_uppercase(),
        [a, b, ..] => {
            format!("{}{}", a.chars().next().unwrap_or('B'), b.chars().next().unwrap_or('B'))
                .to_uppercase()
        }
    }
}

pub fn bot_initials(name: &str) -> String {
    let parts: Vec<&str> = name
        .trim()
        .split(|c: char| c.is_whitespace() || c == '_' || c == '-')
        .filter(|p| !p.is_empty())
        .collect();
    match parts.as_slice() {
        [] => "?".to_string(),
        [only] => only.chars().take(2).collect::<String>().to_uppercase(),
        [a, b, ..] => {
            format!("{}{}", a.chars().next().unwrap_or('?'), b.chars().next().unwrap_or('?'))
                .to_uppercase()
        }
    }
}

pub fn template_default_mascot(template_id: &str) -> Option<&'static str> {
    Some(match template_id {
        "code-reviewer" => "A1",
        "bug-investigator" | "build-guardian" => "B1",
        "test-guardian" | "dependency-watcher" => "F1",
        "architecture-advisor" | "docs-keeper" => "G1",
        "triage-assistant" => "D1",
        "release-shepherd" => "E1",
        "security-auditor" => "H1",
        "test-flakiness-hunter" => "I1",
        "daily-standup" => "J1",
        "research-scout" => "K2",
        "incident-responder" => "L2",
        _ => return None,
    })
}

pub fn template_default_avatar(template_id: Option<&str>) -> String {
    match template_id {
        Some(id) => mascot_avatar(template_default_mascot(id).unwrap_or_else(|| hash_mascot_id(id))),
        None => mascot_avatar("A1"),
    }
}

pub fn random_mascot_avatar(current: Option<&str>, mut random01: impl FnMut() -> f64) -> String {
    let current_mascot = match parse_avatar(current.unwrap_or("")) {
        Some(ParsedAvatar::Mascot(id)) => Some(id),
        _ => None,
    };
    let pool: Vec<&str> = pickable_mascot_ids()
        .into_iter()
        .filter(|id| Some(id.to_string()) != current_mascot)
        .collect();
    let idx = ((random01().max(0.0) * pool.len() as f64).floor() as usize)
        .min(pool.len().saturating_sub(1));
    mascot_avatar(pool.get(idx).copied().unwrap_or("A1"))
}

/// Resolved display avatar shared across Bots and Groups surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAvatar {
    pub kind: &'static str,
    pub mascot_id: Option<String>,
    pub data_url: Option<String>,
    pub emoji: Option<String>,
    pub fallback: String,
}

impl ResolvedAvatar {
    fn mascot(id: String, fallback: String) -> Self {
        Self { kind: "mascot", mascot_id: Some(id), data_url: None, emoji: None, fallback }
    }
    fn upload(url: String, fallback: String) -> Self {
        Self { kind: "upload", mascot_id: None, data_url: Some(url), emoji: None, fallback }
    }
    fn emoji(emoji: String, fallback: String) -> Self {
        Self { kind: "emoji", mascot_id: None, data_url: None, emoji: Some(emoji), fallback }
    }
    fn initials(fallback: String) -> Self {
        Self { kind: "initials", mascot_id: None, data_url: None, emoji: None, fallback }
    }
}

/// Resolve a persisted avatar: explicit mascot/upload/emoji/text wins;
/// otherwise deterministic mascot from template or id/name seed.
pub fn resolve_avatar(
    id: Option<&str>,
    name: &str,
    avatar: Option<&str>,
    template_id: Option<&str>,
) -> ResolvedAvatar {
    let fallback = bot_fallback_initials(name, avatar);
    if let Some(parsed) = parse_avatar(avatar.unwrap_or("")) {
        return match parsed {
            ParsedAvatar::Mascot(id) => ResolvedAvatar::mascot(id, fallback),
            ParsedAvatar::Upload(url) => ResolvedAvatar::upload(url, fallback),
            ParsedAvatar::Emoji(emoji) => ResolvedAvatar::emoji(emoji, fallback),
            ParsedAvatar::Initials(text) => ResolvedAvatar::initials(text),
        };
    }
    if let Some(mascot) = template_id.and_then(template_default_mascot) {
        return ResolvedAvatar::mascot(mascot.to_string(), fallback);
    }
    let seed = [id, Some(name), avatar]
        .into_iter()
        .flatten()
        .find(|v| !v.trim().is_empty())
        .unwrap_or("bot")
        .trim();
    ResolvedAvatar::mascot(hash_mascot_id(seed).to_string(), fallback)
}

/// Compact text face for an avatar (emoji, mascot id, `"IMG"` or initials).
pub fn avatar_face_text(avatar: &ResolvedAvatar) -> String {
    if let Some(emoji) = &avatar.emoji {
        return emoji.clone();
    }
    match avatar.kind {
        "mascot" => avatar.mascot_id.clone().unwrap_or_else(|| avatar.fallback.clone()),
        "upload" => "IMG".to_string(),
        _ => avatar.fallback.clone(),
    }
}

/// Return the embedded sanitized SVG source for a known 0.9.9 mascot ID.
pub fn mascot_svg(id: &str) -> Option<&'static str> {
    Some(match id {
        "A1" => include_str!("../assets/mascots/A1.svg"),
        "B1" => include_str!("../assets/mascots/B1.svg"),
        "D1" => include_str!("../assets/mascots/D1.svg"),
        "E1" => include_str!("../assets/mascots/E1.svg"),
        "F1" => include_str!("../assets/mascots/F1.svg"),
        "G1" => include_str!("../assets/mascots/G1.svg"),
        "H1" => include_str!("../assets/mascots/H1.svg"),
        "H2" => include_str!("../assets/mascots/H2.svg"),
        "I1" => include_str!("../assets/mascots/I1.svg"),
        "J1" => include_str!("../assets/mascots/J1.svg"),
        "K2" => include_str!("../assets/mascots/K2.svg"),
        "L2" => include_str!("../assets/mascots/L2.svg"),
        "M1" => include_str!("../assets/mascots/M1.svg"),
        "N1" => include_str!("../assets/mascots/N1.svg"),
        "O1" => include_str!("../assets/mascots/O1.svg"),
        "P3" => include_str!("../assets/mascots/P3.svg"),
        "Q1" => include_str!("../assets/mascots/Q1.svg"),
        "R3" => include_str!("../assets/mascots/R3.svg"),
        "S2" => include_str!("../assets/mascots/S2.svg"),
        "T1" => include_str!("../assets/mascots/T1.svg"),
        _ => return None,
    })
}

/// Bounded in-memory cache of decoded mascot SVGs and uploaded data-URL bitmaps.
pub struct MascotCache {
    mascots: Mutex<HashMap<&'static str, Arc<Image>>>,
    uploads: Mutex<HashMap<String, Arc<Image>>>,
    max_uploads: usize,
}

impl MascotCache {
    pub fn new(max_uploads: usize) -> Self {
        Self {
            mascots: Mutex::new(HashMap::new()),
            uploads: Mutex::new(HashMap::new()),
            max_uploads: max_uploads.max(1),
        }
    }

    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<MascotCache> = OnceLock::new();
        GLOBAL.get_or_init(|| MascotCache::new(64))
    }

    pub fn mascot_image(&self, id: &str) -> Option<Arc<Image>> {
        let canonical = BOT_MASCOT_IDS.iter().copied().find(|&m| m == id)?;
        if let Some(existing) = self.mascots.lock_or_recover().get(canonical).cloned() {
            return Some(existing);
        }
        let svg = mascot_svg(canonical)?;
        let image = Arc::new(Image::from_bytes(ImageFormat::Svg, svg.as_bytes().to_vec()));
        let mut guard = self.mascots.lock_or_recover();
        Some(guard.entry(canonical).or_insert(image).clone())
    }

    pub fn decode_upload(&self, data_url: &str) -> Option<Arc<Image>> {
        if let Some(existing) = self.uploads.lock_or_recover().get(data_url).cloned() {
            return Some(existing);
        }
        let (meta, data) = data_url.strip_prefix("data:image/")?.split_once(',')?;
        let (mime_sub, _) = meta.split_once(';')?;
        let format = match mime_sub.trim().to_ascii_lowercase().as_str() {
            "png" => ImageFormat::Png,
            "jpeg" | "jpg" => ImageFormat::Jpeg,
            "gif" => ImageFormat::Gif,
            "webp" => ImageFormat::Webp,
            "svg+xml" => ImageFormat::Svg,
            _ => return None,
        };
        let cleaned: String = data.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        let bytes = base64::engine::general_purpose::STANDARD.decode(cleaned.as_bytes()).ok()?;
        if bytes.is_empty() {
            return None;
        }
        let image = Arc::new(Image::from_bytes(format, bytes));
        let mut guard = self.uploads.lock_or_recover();
        if guard.len() >= self.max_uploads {
            guard.clear();
        }
        guard.insert(data_url.to_string(), image.clone());
        Some(image)
    }
}

pub fn mascot_image(id: &str) -> Option<Arc<Image>> {
    MascotCache::global().mascot_image(id)
}

pub fn decode_upload_avatar_image(data_url: &str) -> Option<Arc<Image>> {
    MascotCache::global().decode_upload(data_url)
}

/// Circular avatar: mascot SVG or uploaded bitmap, falling back to emoji or initials.
#[derive(Clone, IntoElement)]
pub struct AvatarCircle {
    theme: GraphiteTheme,
    avatar: ResolvedAvatar,
    accent: Hsla,
    size: f32,
}

impl AvatarCircle {
    pub fn new(theme: GraphiteTheme, avatar: ResolvedAvatar, accent: Hsla, size_px: f32) -> Self {
        Self { theme, avatar, accent, size: size_px.max(14.0) }
    }
}

fn image_circle(image: Arc<Image>, size: f32, border: Hsla) -> AnyElement {
    div()
        .flex_none()
        .size(px(size))
        .rounded(px(size / 2.0))
        .overflow_hidden()
        .border_1()
        .border_color(border)
        .child(img(ImageSource::Image(image)).size(px(size)))
        .into_any_element()
}

impl RenderOnce for AvatarCircle {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let (size, accent) = (self.size, self.accent);
        if self.avatar.kind == "mascot" {
            if let Some(image) = self.avatar.mascot_id.as_deref().and_then(mascot_image) {
                return image_circle(image, size, accent.opacity(0.38));
            }
        } else if self.avatar.kind == "upload" {
            if let Some(image) = self.avatar.data_url.as_deref().and_then(decode_upload_avatar_image) {
                return image_circle(image, size, accent.opacity(0.42));
            }
        }
        let text = if matches!(self.avatar.kind, "mascot" | "upload") {
            self.avatar.fallback.clone()
        } else {
            avatar_face_text(&self.avatar)
        };
        let font_size = if self.avatar.kind == "emoji" {
            size * 0.55
        } else if size >= 24.0 {
            (size * 0.36).max(self.theme.type_scale.micro)
        } else {
            (size * 0.4).max(8.5)
        };
        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(size))
            .rounded(px(size / 2.0))
            .bg(accent.opacity(0.16))
            .border_1()
            .border_color(accent.opacity(0.38))
            .overflow_hidden()
            .text_size(px(font_size))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(accent)
            .child(SharedString::from(text))
            .into_any_element()
    }
}

