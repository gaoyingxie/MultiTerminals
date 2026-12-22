//! Bot mascot / emoji / initials avatar parsing (shared via [`mt_gpui_ui::avatar`]),
//! plus Bots-specific SOUL.md summary extraction and avatar upload cropping.

pub use mt_gpui_ui::avatar::{
    bot_fallback_initials, bot_initials, hash_mascot_id, is_bot_mascot_id, mascot_avatar,
    parse_bot_avatar, pickable_mascot_ids, random_mascot_avatar,
    resolve_avatar as resolve_bot_display_avatar, template_default_avatar,
    template_default_mascot, ParsedBotAvatar, ResolvedAvatar as ResolvedBotAvatar, BOT_MASCOT_IDS,
    RETIRED_MASCOTS,
};

/// First non-heading prose paragraph of SOUL.md for the chat empty state.
pub fn extract_soul_description(markdown: Option<&str>, max_chars: usize) -> Option<String> {
    let markdown = markdown?;
    let normalized = markdown.replace("\r\n", "\n");
    let mut paragraph: Vec<String> = Vec::new();
    let mut in_code_fence = false;
    for raw_line in normalized.lines() {
        let line = raw_line.trim();
        if line.starts_with("```") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence {
            continue;
        }
        if line.is_empty() {
            if !paragraph.is_empty() {
                break;
            }
            continue;
        }
        if line.starts_with('#') || line.starts_with("---") || line.starts_with('>') {
            if !paragraph.is_empty() {
                break;
            }
            continue;
        }
        let stripped = strip_markdown_decorations(line);
        if !stripped.is_empty() {
            paragraph.push(stripped);
        }
    }
    let joined = paragraph.join(" ");
    let joined = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.is_empty() {
        return None;
    }
    if joined.chars().count() <= max_chars {
        return Some(joined);
    }
    let truncated: String = joined.chars().take(max_chars.saturating_sub(1)).collect();
    Some(format!("{}…", truncated.trim_end()))
}

fn strip_markdown_decorations(line: &str) -> String {
    let mut s = line;
    for prefix in ["- ", "* ", "+ "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
            break;
        }
    }
    let mut out = String::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            if let Some(close) = chars[i + 1..].iter().position(|c| *c == ']') {
                let close_idx = i + 1 + close;
                if chars.get(close_idx + 1) == Some(&'(') {
                    if let Some(paren) = chars[close_idx + 2..].iter().position(|c| *c == ')') {
                        out.extend(&chars[i + 1..close_idx]);
                        i = close_idx + 2 + paren + 1;
                        continue;
                    }
                }
            }
        }
        if matches!(chars[i], '*' | '_' | '`') {
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.trim().to_string()
}

/// Maximum source image file size accepted by the avatar uploader (old
/// `MAX_SOURCE_BYTES` in bots/avatar.ts).
pub const AVATAR_MAX_SOURCE_BYTES: usize = 8 * 1024 * 1024;
/// Output avatar square edge in pixels (old `TARGET_AVATAR_PX`).
pub const AVATAR_TARGET_PX: u32 = 256;
/// If the lossless WebP data URL stays under this length it is used; otherwise
/// the uploader falls back to PNG (old 140,000-char WebP threshold).
const AVATAR_WEBP_MAX_DATA_URL_LEN: usize = 140_000;

fn allowed_avatar_format(format: image::ImageFormat) -> bool {
    matches!(
        format,
        image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::WebP
            | image::ImageFormat::Gif
            | image::ImageFormat::Avif
            | image::ImageFormat::Bmp
    )
}

/// Center-crop an image to a square and resize it to 256x256, returning a
/// WebP (or PNG fallback) data URL. Mirrors old `cropImageFileToDataUrl`:
/// square side = min(width, height), centered with floor offsets, high-quality
/// resample, WebP preferred while under 140k data-URL chars else PNG.
pub fn crop_avatar_bytes(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > AVATAR_MAX_SOURCE_BYTES {
        return Err("Image is too large (max 8 MB).".into());
    }
    let format = image::guess_format(bytes).map_err(|_| "Could not read that image file.")?;
    if !allowed_avatar_format(format) {
        return Err("Use a PNG, JPEG, WebP, GIF, AVIF, or BMP image.".into());
    }
    let decoded = image::load_from_memory_with_format(bytes, format)
        .map_err(|_| "Could not read that image file.")?;
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return Err("Invalid image dimensions.".into());
    }
    let side = width.min(height);
    let sx = (width - side) / 2;
    let sy = (height - side) / 2;
    let cropped = decoded
        .crop_imm(sx, sy, side, side)
        .resize_exact(AVATAR_TARGET_PX, AVATAR_TARGET_PX, image::imageops::FilterType::Lanczos3)
        .to_rgba8();

    use base64::Engine as _;
    use image::ImageEncoder as _;
    let mut webp = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
        .encode(
            cropped.as_raw(),
            AVATAR_TARGET_PX,
            AVATAR_TARGET_PX,
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|_| "Could not encode that image.".to_string())?;
    let webp_url = format!(
        "data:image/webp;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&webp)
    );
    if webp_url.len() < AVATAR_WEBP_MAX_DATA_URL_LEN {
        return Ok(webp_url);
    }
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            cropped.as_raw(),
            AVATAR_TARGET_PX,
            AVATAR_TARGET_PX,
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|_| "Could not encode that image.".to_string())?;
    Ok(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&png)
    ))
}

/// Read and crop an image file selected by the owner (upload / drop).
pub fn crop_avatar_file(path: &std::path::Path) -> Result<String, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "avif" | "bmp") {
        return Err("Use a PNG, JPEG, WebP, GIF, AVIF, or BMP image.".into());
    }
    let meta = std::fs::metadata(path).map_err(|_| "Could not read that image file.")?;
    if meta.len() as usize > AVATAR_MAX_SOURCE_BYTES {
        return Err("Image is too large (max 8 MB).".into());
    }
    let bytes = std::fs::read(path).map_err(|_| "Could not read that image file.")?;
    crop_avatar_bytes(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mascot_catalogue_has_twenty_with_s2_retired() {
        assert_eq!(BOT_MASCOT_IDS.len(), 20);
        let pickable = pickable_mascot_ids();
        assert_eq!(pickable.len(), 19);
        assert!(!pickable.contains(&"S2"));
    }

    #[test]
    fn parse_avatar_recognizes_each_explicit_form() {
        assert_eq!(
            parse_bot_avatar("mascot:E1"),
            Some(ParsedBotAvatar::Mascot("E1".into()))
        );
        assert_eq!(parse_bot_avatar("mascot:INVALID"), None);
        assert_eq!(
            parse_bot_avatar("data:image/png;base64,AAAA"),
            Some(ParsedBotAvatar::Upload("data:image/png;base64,AAAA".into()))
        );
        assert_eq!(
            parse_bot_avatar("🤖"),
            Some(ParsedBotAvatar::Emoji("🤖".into()))
        );
        assert_eq!(parse_bot_avatar("CR"), None);
        assert_eq!(
            parse_bot_avatar("text:ab"),
            Some(ParsedBotAvatar::Initials("AB".into()))
        );
    }

    #[test]
    fn legacy_monograms_resolve_via_template_or_deterministic_mascot() {
        let tpl = resolve_bot_display_avatar(Some("bot_1"), "Code Reviewer", Some("CR"), Some("code-reviewer"));
        assert_eq!(tpl.kind, "mascot");
        assert_eq!(tpl.mascot_id.as_deref(), Some("A1"));
        let custom = resolve_bot_display_avatar(Some("bot_2"), "Custom Helper", Some(""), None);
        assert_eq!(custom.kind, "mascot");
        assert!(pickable_mascot_ids().contains(&custom.mascot_id.unwrap().as_str()));
    }

    #[test]
    fn template_defaults_are_stable_and_distinct() {
        assert_eq!(template_default_avatar(Some("release-shepherd")), "mascot:E1");
        assert_ne!(
            template_default_avatar(Some("bug-investigator")),
            template_default_avatar(Some("architecture-advisor"))
        );
    }

    #[test]
    fn soul_description_extracts_first_prose_paragraph_only() {
        let soul = "# Repo Maintainer\n\n## Identity & Purpose\nYou keep linked projects green, clean, and easy to work in.\n\nSecond paragraph ignored.";
        assert_eq!(
            extract_soul_description(Some(soul), 180).as_deref(),
            Some("You keep linked projects green, clean, and easy to work in.")
        );
        assert_eq!(extract_soul_description(Some("# Only heading\n---\n"), 180), None);
        assert_eq!(
            extract_soul_description(Some("# Heading\n- Bullet"), 180).as_deref(),
            Some("Bullet")
        );
    }

    #[test]
    fn random_mascot_never_returns_current_or_retired() {
        for _ in 0..20 {
            let next = random_mascot_avatar(Some("mascot:A1"), || 0.5);
            assert_ne!(next, "mascot:A1");
            assert_ne!(next, "mascot:S2");
        }
    }
    #[test]
    fn crop_avatar_bytes_center_crops_and_resizes_to_256() {
        use image::ImageEncoder as _;
        // 300x100 with three 100px vertical stripes: center crop must keep green.
        let mut img = image::RgbaImage::new(300, 100);
        for (x, _y, px) in img.enumerate_pixels_mut() {
            let color = match x / 100 {
                0 => image::Rgba([255, 0, 0, 255]),
                1 => image::Rgba([0, 200, 0, 255]),
                _ => image::Rgba([0, 0, 255, 255]),
            };
            *px = color;
        }
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(img.as_raw(), 300, 100, image::ExtendedColorType::Rgba8)
            .unwrap();
        let url = crop_avatar_bytes(&png).unwrap();
        assert!(url.starts_with("data:image/webp;base64,") || url.starts_with("data:image/png;base64,"));
        let (_, payload) = url.split_once(',').unwrap();
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD.decode(payload).unwrap();
        let out = image::load_from_memory(&bytes).unwrap();
        assert_eq!((out.width(), out.height()), (AVATAR_TARGET_PX, AVATAR_TARGET_PX));
        let rgba = out.to_rgba8();
        let p = rgba.get_pixel(128, 128);
        assert!(p[1] > 150 && p[0] < 60 && p[2] < 60, "center pixel {p:?}");
        assert!(parse_bot_avatar(&url).is_some());
    }

    #[test]
    fn crop_avatar_bytes_accepts_bmp_clipboard_images() {
        let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([30, 160, 90, 255]));
        let mut bmp = Vec::new();
        image::codecs::bmp::BmpEncoder::new(&mut bmp)
            .encode(img.as_raw(), 8, 8, image::ExtendedColorType::Rgba8)
            .unwrap();
        let url = crop_avatar_bytes(&bmp).unwrap();
        assert!(url.starts_with("data:image/webp;base64,") || url.starts_with("data:image/png;base64,"));
        assert!(parse_bot_avatar(&url).is_some());
    }

    #[test]
    fn crop_avatar_bytes_rejects_oversize_and_invalid_input() {
        let oversize = vec![0u8; AVATAR_MAX_SOURCE_BYTES + 1];
        assert_eq!(
            crop_avatar_bytes(&oversize).unwrap_err(),
            "Image is too large (max 8 MB)."
        );
        assert_eq!(
            crop_avatar_bytes(b"not an image").unwrap_err(),
            "Could not read that image file."
        );
    }

}
