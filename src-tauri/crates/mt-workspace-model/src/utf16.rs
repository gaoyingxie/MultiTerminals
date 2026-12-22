//! UTF-16 index helpers.
//!
//! The JavaScript originals use `string.length` and `slice`, which count
//! UTF-16 code units. Ranges stored on returned values (`startIndex`,
//! `endIndex`, logical-row `startIndex`) therefore stay in UTF-16 units so the
//! Rust model round-trips the exact same numbers as the renderer did.

pub(crate) fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Byte offset of a UTF-16 offset, or `None` when the offset splits a
/// surrogate pair or falls outside the string.
pub(crate) fn utf16_byte_index(s: &str, utf16_idx: usize) -> Option<usize> {
    let mut units = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if units == utf16_idx {
            return Some(byte_idx);
        }
        if units > utf16_idx {
            return None;
        }
        units += ch.len_utf16();
    }
    if units == utf16_idx {
        Some(s.len())
    } else {
        None
    }
}

/// `String.prototype.slice(start, end)` in UTF-16 units. Returns an empty
/// string when an offset splits a surrogate pair (callers only pass boundaries
/// derived from regex matches or ASCII trimming).
pub(crate) fn utf16_slice(s: &str, start: usize, end: usize) -> String {
    if start > end {
        return String::new();
    }
    match (utf16_byte_index(s, start), utf16_byte_index(s, end)) {
        (Some(a), Some(b)) if a <= b => s[a..b].to_string(),
        _ => String::new(),
    }
}

/// `String.prototype.slice(start)` in UTF-16 units.
pub(crate) fn utf16_slice_from(s: &str, start: usize) -> &str {
    match utf16_byte_index(s, start) {
        Some(a) => &s[a..],
        None => "",
    }
}

/// Byte offset -> UTF-16 offset. Non-boundary input is clamped to the text end.
pub(crate) fn byte_to_utf16(s: &str, byte_idx: usize) -> usize {
    match s.get(..byte_idx) {
        Some(prefix) => prefix.encode_utf16().count(),
        None => utf16_len(s),
    }
}

/// The ECMAScript `\s` character set as regex character-class contents.
/// (Rust's `\s` / `char::is_whitespace` additionally includes U+0085 and omits
/// U+FEFF, while JS does the reverse.)
pub(crate) const JS_WS_CLASS_INNER: &str = r"\x09\x0A\x0B\x0C\x0D \x{00A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

pub(crate) fn js_ws_class() -> String {
    format!("[{JS_WS_CLASS_INNER}]")
}

/// JS `\s` (whitespace as the ECMAScript regex engine defines it).
pub(crate) fn is_js_whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// `text.trim()` / `trimEnd()` with JS whitespace semantics.
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

pub(crate) fn js_trim_end(s: &str) -> &str {
    s.trim_end_matches(is_js_whitespace)
}
