//! Clipboard paste support for the GPUI terminal.
//!
//! A PTY carries text and nothing else, so rich clipboard formats cross the
//! boundary as text:
//!
//! - plain text is pasted unchanged (the view passes it through `encode_paste`,
//!   preserving bracketed paste mode);
//! - a clipboard bitmap is encoded as a real PNG and parked in the OS temp
//!   directory; the path is pasted instead (same temp-dir and filename contract
//!   as `mt_core::paste`, so both shells share one directory and one sweep);
//! - a file list (`CF_HDROP`, via arboard's `file_list`) is joined with single
//!   spaces, exactly like `src/shared/paste.ts`'s `forPrompt`. No quoting and no
//!   newlines: the agent CLI parser splits on `" "` followed by a path start,
//!   and a quote after the separator breaks that split.
//!
//! The OS clipboard read is isolated in [`read_clipboard_for_paste`]; decoding,
//! selection order, formatting, image magic detection and temp-name checks are
//! pure functions covered by unit tests.

use std::path::Path as FsPath;

use mt_workspace_model::paste::for_prompt;

/// How long a parked clipboard image is kept before `prune` removes it
/// (24h, matching `mt_core::paste`).
pub const PASTE_IMAGE_KEEP_MS: u64 = 24 * 60 * 60 * 1000;

/// Format copied/dropped paths for the terminal.
///
/// Delegates to `mt_workspace_model::paste::for_prompt`, the Rust port of
/// `src/shared/paste.ts`.
pub fn format_paste_paths<S: AsRef<str>>(paths: &[S]) -> String {
    for_prompt(paths)
}

/// The temp filename `park_png` writes. Kept pure so naming/cleanup rules are
/// testable without touching the filesystem.
pub fn temp_image_name(millis: u128, seq: u64) -> String {
    format!("paste-{millis}-{seq}.png")
}

/// Is `name` exactly one of the temp image names this app parks?
pub fn is_temp_image_name(name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix("paste-")
        .and_then(|n| n.strip_suffix(".png"))
    else {
        return false;
    };
    let mut parts = rest.split('-');
    let (Some(millis), Some(seq), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !millis.is_empty()
        && !seq.is_empty()
        && millis.bytes().all(|b| b.is_ascii_digit())
        && seq.bytes().all(|b| b.is_ascii_digit())
}

/// Whether a parked image modified at `modified_millis` is older than the keep
/// window at `now_millis`.
pub fn is_expired_temp_image(modified_millis: u64, now_millis: u64, keep_ms: u64) -> bool {
    now_millis.saturating_sub(modified_millis) > keep_ms
}

/// Magic-byte MIME detection for clipboard image bytes.
pub fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.starts_with(b"BM") {
        return Some("image/bmp");
    }
    None
}

/// File extension (without dot) for a detected image MIME type.
pub fn image_extension_for_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/bmp" => Some("bmp"),
        _ => None,
    }
}

/// Raw RGBA pixels as arboard hands them over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImagePixels {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// What a clipboard read can yield, in priority order: text, image, files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardPayload {
    Text(String),
    Image(ImagePixels),
    Files(Vec<String>),
    Empty,
}

/// Choose the payload to paste.
///
/// Order matches `read_for_paste` in the Tauri shell: non-empty text first,
/// then a bitmap, then a non-empty file list. Empty/unsupported formats fall
/// through to the next format and finally to [`ClipboardPayload::Empty`].
pub fn choose_clipboard_payload(
    text: Option<String>,
    image: Option<ImagePixels>,
    files: Option<Vec<String>>,
) -> ClipboardPayload {
    if let Some(text) = text {
        if !text.is_empty() {
            return ClipboardPayload::Text(text);
        }
    }
    if let Some(image) = image {
        return ClipboardPayload::Image(image);
    }
    if let Some(files) = files {
        if !files.is_empty() {
            return ClipboardPayload::Files(files);
        }
    }
    ClipboardPayload::Empty
}

/// Encode RGBA pixels as a real PNG (the extension is the only thing the far
/// end can judge by, so the bytes must match it).
pub fn encode_image_png(width: usize, height: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    mt_core::paste::encode_png(width, height, rgba)
}

/// Park PNG bytes in the shared temp paste directory and answer the path.
pub fn park_image_png(png: &[u8]) -> Option<String> {
    mt_core::paste::park_png(png)
}

/// Park already-encoded clipboard image bytes. Only PNG is accepted: `.png`
/// paths are the format agent CLIs attach, and mislabelling JPEG bytes would
/// be rejected downstream — callers simply fall through when this returns
/// `None`.
pub fn park_image_bytes(bytes: &[u8]) -> Option<String> {
    match detect_image_mime(bytes)? {
        "image/png" => park_image_png(bytes),
        _ => {
            let format = image::guess_format(bytes).ok()?;
            let decoded = image::load_from_memory_with_format(bytes, format).ok()?.to_rgba8();
            let png = encode_image_png(
                decoded.width() as usize,
                decoded.height() as usize,
                decoded.as_raw(),
            )?;
            park_image_png(&png)
        }
    }
}

/// Drop parked clipboard images older than the keep window. Safe to call at
/// startup; only removes names this app writes.
pub fn prune_temp_images() {
    mt_core::paste::prune();
}

/// Convert a chosen payload into the text to paste. Images are encoded/parked
/// here; text and file lists are formatted purely.
pub fn payload_to_paste_text(payload: ClipboardPayload) -> Option<String> {
    match payload {
        ClipboardPayload::Text(text) => (!text.is_empty()).then_some(text),
        ClipboardPayload::Image(image) => {
            let png = encode_image_png(image.width, image.height, &image.rgba)?;
            park_image_png(&png)
        }
        ClipboardPayload::Files(paths) => {
            let text = format_paste_paths(&paths);
            (!text.is_empty()).then_some(text)
        }
        ClipboardPayload::Empty => None,
    }
}

/// Read the OS clipboard for pasting (text → image → file list).
///
/// Unsupported/empty formats return `None`; a failing decode/park falls
/// through to the next format. This is the only function in this module that
/// touches the OS clipboard.
pub fn read_clipboard_for_paste() -> Option<String> {
    let mut clipboard = arboard::Clipboard::new().ok()?;

    let text = clipboard.get_text().ok();
    let image = clipboard.get_image().ok().map(|image| ImagePixels {
        width: image.width,
        height: image.height,
        rgba: image.bytes.into_owned(),
    });
    let files = clipboard.get().file_list().ok().map(|paths| {
        paths
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    });
    payload_to_paste_text(choose_clipboard_payload(text, image, files))
}

/// Read plain text only (used as a fallback when the host's clipboard API is
/// the only available reader).
pub fn read_clipboard_text() -> Option<String> {
    let mut clipboard = arboard::Clipboard::new().ok()?;
    clipboard
        .get_text()
        .ok()
        .filter(|text| !text.is_empty())
}

/// True when the path points at a parked clipboard image this module owns.
pub fn is_parked_image_path(path: &str) -> bool {
    FsPath::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_temp_image_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_bytes() -> Vec<u8> {
        encode_image_png(1, 1, &[10, 20, 30, 255]).unwrap()
    }

    #[test]
    fn formats_paths_bare_and_space_separated() {
        let paths = [
            "C:\\Temp\\a file with spaces.png",
            "C:\\Temp\\中文 截图.png",
        ];
        let formatted = format_paste_paths(&paths);
        assert_eq!(
            formatted,
            "C:\\Temp\\a file with spaces.png C:\\Temp\\中文 截图.png"
        );
        assert!(!formatted.contains('"'));
        assert!(!formatted.contains('\n'));
        assert_eq!(formatted, mt_workspace_model::paste::for_prompt(&paths));
    }

    #[test]
    fn formats_empty_paths_as_empty_string() {
        let empty: [&str; 0] = [];
        assert_eq!(format_paste_paths(&empty), "");
        assert_eq!(format_paste_paths(&["C:\\Temp\\only.png"]), "C:\\Temp\\only.png");
    }

    #[test]
    fn temp_image_names_are_unique_and_match_the_parked_pattern() {
        assert_eq!(temp_image_name(1_700_000_000_000, 0), "paste-1700000000000-0.png");
        assert_ne!(temp_image_name(1, 0), temp_image_name(1, 1));
        assert!(is_temp_image_name(&temp_image_name(42, 7)));
    }

    #[test]
    fn temp_image_name_check_rejects_near_misses() {
        for good in ["paste-1700000000000-0.png", "paste-1-12.png"] {
            assert!(is_temp_image_name(good), "{good}");
        }
        for bad in [
            "paste-.png",
            "paste-1.png",
            "paste-a-b.png",
            "paste-1-2-3.png",
            "other-1-2.png",
            "paste-1-2.PNG",
            "paste-1-2.png.exe",
        ] {
            assert!(!is_temp_image_name(bad), "{bad}");
        }
    }

    #[test]
    fn temp_image_expiry_uses_the_keep_window() {
        assert!(!is_expired_temp_image(1_000, 2_000, 5_000));
        assert!(!is_expired_temp_image(1_000, 6_000, 5_000));
        assert!(is_expired_temp_image(1_000, 6_001, 5_000));
        assert!(is_expired_temp_image(0, PASTE_IMAGE_KEEP_MS + 1, PASTE_IMAGE_KEEP_MS));
        // A clock that moved backwards never expires a fresh image.
        assert!(!is_expired_temp_image(10_000, 5_000, 1_000));
    }

    #[test]
    fn detects_common_image_magic_bytes() {
        assert_eq!(detect_image_mime(&png_bytes()), Some("image/png"));
        assert_eq!(detect_image_mime(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
        assert_eq!(detect_image_mime(b"GIF89a...."), Some("image/gif"));
        assert_eq!(detect_image_mime(b"GIF87a...."), Some("image/gif"));
        assert_eq!(detect_image_mime(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(detect_image_mime(b"BM\0\0\0\0"), Some("image/bmp"));
    }

    #[test]
    fn rejects_unknown_and_truncated_image_bytes() {
        assert_eq!(detect_image_mime(&[]), None);
        assert_eq!(detect_image_mime(b"not an image"), None);
        assert_eq!(detect_image_mime(&[0x89, b'P', b'N', b'G']), None);
        assert_eq!(detect_image_mime(b"RIFF1234"), None);
        assert_eq!(detect_image_mime(b"GIF89"), None);
    }

    #[test]
    fn image_extension_mapping_covers_supported_mimes_only() {
        assert_eq!(image_extension_for_mime("image/png"), Some("png"));
        assert_eq!(image_extension_for_mime("image/jpeg"), Some("jpg"));
        assert_eq!(image_extension_for_mime("image/gif"), Some("gif"));
        assert_eq!(image_extension_for_mime("image/webp"), Some("webp"));
        assert_eq!(image_extension_for_mime("image/bmp"), Some("bmp"));
        assert_eq!(image_extension_for_mime("image/tiff"), None);
        assert_eq!(image_extension_for_mime("text/plain"), None);
    }

    #[test]
    fn clipboard_priority_is_text_then_image_then_files() {
        let image = ImagePixels {
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
        };
        assert_eq!(
            choose_clipboard_payload(Some("hi".into()), Some(image.clone()), Some(vec!["f".into()])),
            ClipboardPayload::Text("hi".into())
        );
        assert_eq!(
            choose_clipboard_payload(Some(String::new()), Some(image.clone()), Some(vec!["f".into()])),
            ClipboardPayload::Image(image.clone())
        );
        assert_eq!(
            choose_clipboard_payload(None, None, Some(vec!["a".into(), "b".into()])),
            ClipboardPayload::Files(vec!["a".into(), "b".into()])
        );
    }

    #[test]
    fn clipboard_unsupported_formats_fall_through_to_empty() {
        assert_eq!(choose_clipboard_payload(None, None, None), ClipboardPayload::Empty);
        assert_eq!(
            choose_clipboard_payload(Some(String::new()), None, Some(Vec::new())),
            ClipboardPayload::Empty
        );
    }

    #[test]
    fn clipboard_payload_text_falls_back_for_empty_and_formats_files() {
        assert_eq!(payload_to_paste_text(ClipboardPayload::Empty), None);
        assert_eq!(payload_to_paste_text(ClipboardPayload::Text(String::new())), None);
        assert_eq!(
            payload_to_paste_text(ClipboardPayload::Text("echo ok".into())),
            Some("echo ok".into())
        );
        assert_eq!(
            payload_to_paste_text(ClipboardPayload::Files(vec![
                "C:\\Temp\\a b.png".into(),
                "C:\\Temp\\中文.png".into()
            ])),
            Some("C:\\Temp\\a b.png C:\\Temp\\中文.png".into())
        );
    }

    #[test]
    fn rgba_clipboard_image_encodes_to_real_png() {
        let rgba = [
            255u8, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 9, 9, 9, 255,
        ];
        let png = encode_image_png(2, 2, &rgba).unwrap();
        assert_eq!(detect_image_mime(&png), Some("image/png"));
        assert!(mt_core::paste::is_png(&png));
        assert!(encode_image_png(4, 4, &[0, 0, 0, 255]).is_none());
        assert!(encode_image_png(0, 0, &[]).is_none());
    }

    #[test]
    fn parking_an_image_uses_the_shared_temp_name_and_png_only() {
        let png = png_bytes();
        let parked = park_image_bytes(&png).expect("PNG bytes should park");
        assert!(is_parked_image_path(&parked), "{parked}");
        let name = FsPath::new(&parked)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(is_temp_image_name(&name), "{name}");
        assert_eq!(std::fs::read(&parked).unwrap(), png);
        std::fs::remove_file(&parked).ok();

        // Non-PNG bytes are refused rather than mislabelled as .png.
        assert!(park_image_bytes(&[0xff, 0xd8, 0xff, 0xe0]).is_none());
        assert!(park_image_bytes(b"not an image").is_none());
    }

    #[test]
    fn parking_a_bmp_clipboard_image_encodes_real_png() {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([200, 40, 80, 255]));
        let mut bmp = Vec::new();
        image::codecs::bmp::BmpEncoder::new(&mut bmp)
            .encode(img.as_raw(), 2, 2, image::ExtendedColorType::Rgba8)
            .unwrap();
        let parked = park_image_bytes(&bmp).expect("BMP bytes should convert and park");
        let bytes = std::fs::read(&parked).unwrap();
        assert_eq!(detect_image_mime(&bytes), Some("image/png"));
        assert!(mt_core::paste::is_png(&bytes));
        std::fs::remove_file(&parked).ok();
    }
}
