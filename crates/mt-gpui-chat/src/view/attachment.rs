//! Composer image and text attachments: base64 codec, MIME detection and size limits.

use crate::model::types::ChatImage;

pub const MAX_IMAGE_COUNT: usize = 20;
pub const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_TEXT_ATTACHMENT_BYTES: usize = 64 * 1024;
pub const MAX_TEXT_ATTACHMENT_COUNT: usize = 20;
pub const MAX_TOTAL_TEXT_ATTACHMENT_BYTES: usize = 256 * 1024;
pub const TEXT_ATTACHMENT_TRUNCATION_NOTE: &str =
    "... [truncated: total text attachment budget exceeded]";

pub const IMAGE_MIME_BY_EXTENSION: &[(&str, &str)] = &[
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentError {
    UnsupportedType,
    Empty,
    TooManyImages,
    TotalSizeExceeded,
}

impl AttachmentError {
    pub fn message(self) -> &'static str {
        match self {
            AttachmentError::UnsupportedType => "Only PNG / JPEG / GIF / WebP images are supported.",
            AttachmentError::Empty => "Image is empty.",
            AttachmentError::TooManyImages => "At most 20 images per message.",
            AttachmentError::TotalSizeExceeded => "Total image size cannot exceed 20 MB.",
        }
    }
}

impl std::fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.message()) }
}

impl std::error::Error for AttachmentError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageAttachment {
    pub name: String,
    pub image: ChatImage,
    pub bytes: usize,
}

impl ImageAttachment {
    pub fn new(name: impl Into<String>, image: ChatImage, bytes: usize) -> Self {
        Self { name: name.into(), image, bytes }
    }
    pub fn data_url(&self) -> String { self.image.data_url() }
    pub fn mime_type(&self) -> &str { &self.image.mime_type }
    pub fn chip_label(&self) -> String {
        if self.name.is_empty() { self.image.mime_type.clone() } else { format!("{} · {}", self.name, self.image.mime_type) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextAttachment {
    pub name: String,
    pub path: Option<String>,
    pub content: String,
    pub bytes: usize,
}

impl TextAttachment {
    pub fn new(name: impl Into<String>, path: Option<String>, content: impl Into<String>, bytes: usize) -> Self {
        Self { name: name.into(), path, content: content.into(), bytes }
    }
    pub fn chip_label(&self) -> String {
        if self.name.is_empty() { format!("{} · text", self.bytes) } else { format!("{} · text", self.name) }
    }
    pub fn prompt_block(&self) -> String { format!("[attachment] {}\n{}", self.name, self.content) }
}
pub fn compose_text_attachments(attachments: &[TextAttachment], max_total_bytes: usize) -> String {
    let mut out = String::new();
    for att in attachments {
        let block = att.prompt_block();
        let sep = if out.is_empty() { 0 } else { 2 };
        let remaining = max_total_bytes.saturating_sub(out.len() + sep);
        if block.len() <= remaining { if sep > 0 { out.push_str("\n\n"); } out.push_str(&block); continue; }
        let end = (0..=remaining.min(block.len())).rev().find(|&i| block.is_char_boundary(i)).unwrap_or(0);
        if sep > 0 { out.push_str("\n\n"); }
        out.push_str(block[..end].trim_end());
        out.push_str("\n\n"); out.push_str(TEXT_ATTACHMENT_TRUNCATION_NOTE);
        return out;
    }
    out
}

pub fn decode_text_attachment(name: &str, bytes: &[u8]) -> Result<String, String> {
    if bytes.is_empty() { return Err(format!("{name} is empty.")); }
    if bytes.len() > MAX_TEXT_ATTACHMENT_BYTES {
        return Err(format!("{name} is larger than {} KiB.", MAX_TEXT_ATTACHMENT_BYTES / 1024));
    }
    if bytes.contains(&0) { return Err(format!("{name} is not a text file.")); }
    String::from_utf8(bytes.to_vec()).map_err(|_| format!("{name} is not UTF-8 text."))
}

pub fn mime_for_extension(name: &str) -> Option<&'static str> {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let (_, ext) = file.rsplit_once('.')?;
    if ext.is_empty() || !ext.chars().all(|c| c.is_ascii_alphanumeric()) { return None; }
    let lower = ext.to_ascii_lowercase();
    IMAGE_MIME_BY_EXTENSION.iter().find(|(e, _)| *e == lower).map(|(_, m)| *m)
}

pub fn is_supported_image_mime(mime: &str) -> bool {
    let norm = mime.trim().to_ascii_lowercase();
    IMAGE_MIME_BY_EXTENSION.iter().any(|(_, m)| *m == norm)
}

pub fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) { return Some("image/png"); }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) { return Some("image/jpeg"); }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") { return Some("image/gif"); }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" { return Some("image/webp"); }
    None
}

pub fn encode_base64(bytes: &[u8]) -> String {
    const ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let triple = (u32::from(chunk[0]) << 16)
            | (u32::from(chunk.get(1).copied().unwrap_or(0)) << 8)
            | u32::from(chunk.get(2).copied().unwrap_or(0));
        out.push(ALPHA[((triple >> 18) & 0x3F) as usize] as char);
        out.push(ALPHA[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 { ALPHA[((triple >> 6) & 0x3F) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { ALPHA[(triple & 0x3F) as usize] as char } else { '=' });
    }
    out
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let compact: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !compact.len().is_multiple_of(4) { return None; }
    let mut out = Vec::with_capacity(compact.len() / 4 * 3);
    for (idx, chunk) in compact.chunks(4).enumerate() {
        let last = idx + 1 == compact.len() / 4;
        let (a, b) = (base64_value(chunk[0])?, base64_value(chunk[1])?);
        let (c, d) = match (chunk[2], chunk[3]) {
            (b'=', b'=') if last => (0, 0),
            (b'=', _) => return None,
            (bc, b'=') if last => (base64_value(bc)?, 0),
            (_, b'=') => return None,
            (bc, bd) => (base64_value(bc)?, base64_value(bd)?),
        };
        let triple = (u32::from(a) << 18) | (u32::from(b) << 12) | (u32::from(c) << 6) | u32::from(d);
        out.push(((triple >> 16) & 0xFF) as u8);
        if chunk[2] != b'=' { out.push(((triple >> 8) & 0xFF) as u8); }
        if chunk[3] != b'=' { out.push((triple & 0xFF) as u8); }
    }
    Some(out)
}

pub fn resolve_image_mime(name: &str, mime_hint: Option<&str>, bytes: &[u8]) -> Result<&'static str, AttachmentError> {
    if bytes.is_empty() { return Err(AttachmentError::Empty); }
    if let Some(hint) = mime_hint.map(|v| v.trim().to_ascii_lowercase()).filter(|v| v.starts_with("image/")) {
        return IMAGE_MIME_BY_EXTENSION
            .iter()
            .find(|(_, m)| *m == hint)
            .map(|(_, m)| *m)
            .ok_or(AttachmentError::UnsupportedType);
    }
    detect_image_mime(bytes).or_else(|| mime_for_extension(name)).ok_or(AttachmentError::UnsupportedType)
}

pub fn validate_image_add(existing_count: usize, existing_bytes: usize, new_bytes: usize) -> Result<(), AttachmentError> {
    if existing_count >= MAX_IMAGE_COUNT { return Err(AttachmentError::TooManyImages); }
    if existing_bytes.saturating_add(new_bytes) > MAX_IMAGE_BYTES { return Err(AttachmentError::TotalSizeExceeded); }
    Ok(())
}

pub fn image_attachment_from_bytes(
    name: impl Into<String>,
    mime_hint: Option<&str>,
    bytes: &[u8],
) -> Result<ImageAttachment, AttachmentError> {
    let name = name.into();
    let mime = resolve_image_mime(&name, mime_hint, bytes)?;
    Ok(ImageAttachment::new(name, ChatImage::new(encode_base64(bytes), mime), bytes.len()))
}

pub fn file_name_from_path(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).trim().to_string()
}

pub fn image_attachment_from_path_bytes(path: &str, bytes: &[u8]) -> Result<ImageAttachment, AttachmentError> {
    image_attachment_from_bytes(file_name_from_path(path), None, bytes)
}

pub fn total_image_bytes(images: &[ImageAttachment]) -> usize {
    images.iter().map(|i| i.bytes).sum()
}

pub fn format_pasted_paths<S: AsRef<str>>(paths: &[S]) -> String {
    mt_workspace_model::paste::for_prompt(paths)
}

pub fn join_pasted_text(existing: &str, pasted: &str) -> String {
    if pasted.is_empty() { return existing.to_string(); }
    if existing.trim().is_empty() { return pasted.to_string(); }
    if existing.chars().last().is_some_and(char::is_whitespace) {
        format!("{existing}{pasted}")
    } else {
        format!("{existing} {pasted}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];
    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 4, 5];
    const GIF: &[u8] = b"GIF89a\x01\x00";
    const WEBP: &[u8] = b"RIFF\x10\x00\x00\x00WEBPVP8 ";

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode_base64(&[0xFF, 0x00, 0x80]), "/wCA");
    }

    #[test]
    fn base64_round_trips_and_rejects_garbage() {
        let source = b"hello image bytes \x00\xff";
        let encoded = encode_base64(source);
        assert_eq!(decode_base64(&encoded).as_deref(), Some(&source[..]));
        assert_eq!(decode_base64(" Zm9v\n"), Some(b"foo".to_vec()));
        assert_eq!(decode_base64("Zm9"), None);
        assert_eq!(decode_base64("Zg=a"), None);
        assert_eq!(decode_base64("!!!!"), None);
    }

    #[test]
    fn detects_mime_from_magic_bytes() {
        assert_eq!(detect_image_mime(PNG), Some("image/png"));
        assert_eq!(detect_image_mime(JPEG), Some("image/jpeg"));
        assert_eq!(detect_image_mime(GIF), Some("image/gif"));
        assert_eq!(detect_image_mime(WEBP), Some("image/webp"));
        assert_eq!(detect_image_mime(b"BM\x00\x00"), None);
        assert_eq!(detect_image_mime(b""), None);
    }

    #[test]
    fn extension_mime_is_case_insensitive_and_ignores_dot_mid_name() {
        assert_eq!(mime_for_extension("shot.PNG"), Some("image/png"));
        assert_eq!(mime_for_extension("C:/shots/a.jpeg"), Some("image/jpeg"));
        assert_eq!(mime_for_extension("a.jpg"), Some("image/jpeg"));
        assert_eq!(mime_for_extension("anim.gif"), Some("image/gif"));
        assert_eq!(mime_for_extension("a.webp"), Some("image/webp"));
        assert_eq!(mime_for_extension("a.png/notes.txt"), None);
        assert_eq!(mime_for_extension("README.md"), None);
        assert_eq!(mime_for_extension("images"), None);
        assert_eq!(mime_for_extension("a.bmp"), None);
    }

    #[test]
    fn builds_attachment_from_bytes_with_data_url() {
        let attachment = image_attachment_from_bytes("shot.png", None, PNG).unwrap();
        assert_eq!(attachment.name, "shot.png");
        assert_eq!(attachment.bytes, PNG.len());
        assert_eq!(attachment.mime_type(), "image/png");
        assert_eq!(attachment.image.kind, "image");
        assert_eq!(attachment.image.data, encode_base64(PNG));
        assert_eq!(
            attachment.data_url(),
            format!("data:image/png;base64,{}", encode_base64(PNG))
        );
        assert_eq!(attachment.chip_label(), "shot.png · image/png");
    }

    #[test]
    fn clipboard_empty_mime_trusts_magic_or_extension() {
        let no_hint = image_attachment_from_bytes("image", Some(""), JPEG).unwrap();
        assert_eq!(no_hint.mime_type(), "image/jpeg");
        let ext_fallback =
            image_attachment_from_bytes("clip.png", Some("application/octet-stream"), PNG).unwrap();
        assert_eq!(ext_fallback.mime_type(), "image/png");
        let gif_path =
            image_attachment_from_path_bytes("C:\\shots\\anim.gif", GIF).unwrap();
        assert_eq!(gif_path.name, "anim.gif");
        assert_eq!(gif_path.mime_type(), "image/gif");
    }

    #[test]
    fn rejects_unsupported_mime_empty_and_bad_bytes() {
        assert_eq!(
            image_attachment_from_bytes("a.png", Some("image/bmp"), PNG),
            Err(AttachmentError::UnsupportedType)
        );
        assert_eq!(
            image_attachment_from_bytes("a.png", None, &[]),
            Err(AttachmentError::Empty)
        );
        assert_eq!(
            image_attachment_from_bytes("a.txt", None, b"hello"),
            Err(AttachmentError::UnsupportedType)
        );
        assert_eq!(
            AttachmentError::UnsupportedType.message(),
            "Only PNG / JPEG / GIF / WebP images are supported."
        );
        assert_eq!(
            AttachmentError::TooManyImages.message(),
            "At most 20 images per message."
        );
        assert_eq!(
            AttachmentError::TotalSizeExceeded.message(),
            "Total image size cannot exceed 20 MB."
        );
    }

    #[test]
    fn enforces_count_and_total_size_limits() {
        assert_eq!(validate_image_add(0, 0, 10), Ok(()));
        assert_eq!(
            validate_image_add(MAX_IMAGE_COUNT, 0, 1),
            Err(AttachmentError::TooManyImages)
        );
        assert_eq!(
            validate_image_add(1, MAX_IMAGE_BYTES - 5, 6),
            Err(AttachmentError::TotalSizeExceeded)
        );
        assert_eq!(validate_image_add(1, MAX_IMAGE_BYTES - 5, 5), Ok(()));
    }

    #[test]
    fn text_attachment_total_budget_truncates_once_and_keeps_valid_utf8() {
        let first = TextAttachment::new("a.txt", None, "a".repeat(100), 100);
        let second = TextAttachment::new("b.txt", None, "é".repeat(100), 200);
        let first_block = first.prompt_block();
        let exact = compose_text_attachments(std::slice::from_ref(&first), first_block.len());
        assert_eq!(exact, first_block);
        assert!(!exact.contains(TEXT_ATTACHMENT_TRUNCATION_NOTE));

        let budget = first_block.len() + 20;
        let truncated = compose_text_attachments(&[first.clone(), second.clone()], budget);
        assert!(truncated.starts_with(&first_block));
        assert!(truncated.ends_with(TEXT_ATTACHMENT_TRUNCATION_NOTE));
        assert_eq!(truncated.matches(TEXT_ATTACHMENT_TRUNCATION_NOTE).count(), 1);
        let note = format!("\n\n{TEXT_ATTACHMENT_TRUNCATION_NOTE}");
        let body = truncated.trim_end_matches(note.as_str());
        assert!(body.len() <= budget);

        let skipped = compose_text_attachments(
            &[
                TextAttachment::new("one.txt", None, "x".repeat(20), 20),
                TextAttachment::new("two.txt", None, "y".repeat(20), 20),
                TextAttachment::new("three.txt", None, "z".repeat(20), 20),
            ],
            TextAttachment::new("one.txt", None, "x".repeat(20), 20).prompt_block().len(),
        );
        assert!(skipped.contains("[attachment] one.txt"));
        assert!(!skipped.contains("[attachment] two.txt"));
        assert!(skipped.ends_with(TEXT_ATTACHMENT_TRUNCATION_NOTE));
    }

    #[test]
    fn pasted_paths_are_space_separated_and_bare() {
        assert_eq!(
            format_pasted_paths(&["C:\\a b\\one.png", "/tmp/two.txt", "three"]),
            "C:\\a b\\one.png /tmp/two.txt three"
        );
        assert_eq!(format_pasted_paths::<&str>(&[]), "");
        assert_eq!(
            format_pasted_paths(&["a b", "c"]),
            "a b c",
            "no quoting: quotes break the far-end splitter"
        );
    }

    #[test]
    fn paste_join_keeps_tokens_separated() {
        assert_eq!(join_pasted_text("", "a b"), "a b");
        assert_eq!(join_pasted_text("  ", "a"), "a");
        assert_eq!(join_pasted_text("look", "C:/a.png"), "look C:/a.png");
        assert_eq!(join_pasted_text("look\n", "C:/a.png"), "look\nC:/a.png");
        assert_eq!(join_pasted_text("look ", "C:/a.png"), "look C:/a.png");
        assert_eq!(join_pasted_text("look", ""), "look");
    }
}
