//! Inline HTML visual directives (`::visual{...}` / `::orca-visual{...}`).
//!
//! Ported from `src/renderer/chat-visuals-parse.ts` and the visual extension in
//! `chat-markdown.ts`: the renderer only ever sees a bare filename validated
//! here, never a path, so traversal or non-HTML targets cannot reach a preview.

/// Hard cap on how many visuals a single assistant message may render.
pub const MAX_VISUALS_PER_MESSAGE: usize = 8;

const MAX_FILENAME_LENGTH: usize = 160;

/// One parsed inline visual directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualDirective {
    /// Validated bare `.html` filename.
    pub file: String,
    /// Optional title from the directive; empty when absent.
    pub title: String,
    /// The original trimmed directive line (used when a directive is capped).
    pub raw: String,
}

impl VisualDirective {
    /// Title to show on the summary card: explicit title, else the filename.
    pub fn display_title(&self) -> &str {
        if self.title.is_empty() {
            &self.file
        } else {
            &self.title
        }
    }
}

/// Validate a visual filename referenced by a directive.
///
/// Mirrors `isValidVisualFilename`: no path separators, no leading dot, no
/// `..`, ASCII only, ends in `.html`.
pub fn is_valid_visual_filename(file: &str) -> bool {
    if file.is_empty() || file.len() > MAX_FILENAME_LENGTH {
        return false;
    }
    if file.starts_with('.') || file.contains("..") || !file.ends_with(".html") {
        return false;
    }
    file.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Parse a standalone `::visual{...}` or `::orca-visual{...}` directive line.
///
/// Hand-scanned like the TS parser so quoted attribute values can contain `}`,
/// spaces or escaped quotes while unquoted garbage is rejected.
pub fn parse_visual_directive_line(line: &str) -> Option<VisualDirective> {
    if line.contains('\n') || line.contains('\r') {
        return None;
    }
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    let rest = &line[i..];
    let prefix_len = if rest.starts_with("::orca-visual{") {
        "::orca-visual{".len()
    } else if rest.starts_with("::visual{") {
        "::visual{".len()
    } else {
        return None;
    };
    i += prefix_len;

    let mut attrs: Vec<(String, String)> = Vec::new();
    let mut found_close = false;
    while i < bytes.len() {
        let ws_start = i;
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] == b'}' {
            i += 1;
            found_close = true;
            break;
        }
        if !attrs.is_empty() && i == ws_start {
            return None;
        }
        let key_start = i;
        let first = bytes[i];
        if !(first.is_ascii_alphabetic() || first == b'_') {
            return None;
        }
        i += 1;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
        {
            i += 1;
        }
        let key = line[key_start..i].to_string();
        if i >= bytes.len() || bytes[i] != b'=' {
            return None;
        }
        i += 1;
        if i >= bytes.len() {
            return None;
        }
        let quote = bytes[i];
        if quote != b'"' && quote != b'\'' {
            return None;
        }
        i += 1;
        let mut value = String::new();
        let mut closed = false;
        while i < bytes.len() {
            let ch = bytes[i];
            if ch == b'\\' {
                if i + 1 >= bytes.len() {
                    return None;
                }
                let next = bytes[i + 1];
                if next == b'"' || next == b'\'' || next == b'\\' {
                    value.push(next as char);
                } else {
                    value.push('\\');
                    value.push(next as char);
                }
                i += 2;
                continue;
            }
            if ch == quote {
                i += 1;
                closed = true;
                break;
            }
            // Filenames/titles are short; decode the byte via UTF-8 slice below.
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i] & 0b1100_0000) == 0b1000_0000 {
                i += 1;
            }
            value.push_str(&line[start..i]);
        }
        if !closed {
            return None;
        }
        attrs.push((key, value));
    }
    if !found_close {
        return None;
    }
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if i != bytes.len() {
        return None;
    }

    let file = attrs
        .iter()
        .find(|(key, _)| key == "file")
        .map(|(_, value)| value.clone())?;
    if !is_valid_visual_filename(&file) {
        return None;
    }
    let title = attrs
        .iter()
        .find(|(key, _)| key == "title")
        .map(|(_, value)| value.trim().to_string())
        .unwrap_or_default();
    Some(VisualDirective {
        file,
        title,
        raw: line.trim().to_string(),
    })
}

/// Scan text for standalone visual directive lines (no markdown parsing).
pub fn parse_visual_directives(text: &str) -> Vec<VisualDirective> {
    text.lines()
        .filter_map(parse_visual_directive_line)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_bare_html_filenames_only() {
        assert!(is_valid_visual_filename("latency-7c1e.html"));
        assert!(!is_valid_visual_filename(".hidden.html"));
        assert!(!is_valid_visual_filename("../x.html"));
        assert!(!is_valid_visual_filename("dir/x.html"));
        assert!(!is_valid_visual_filename("x.svg"));
        assert!(!is_valid_visual_filename("héllo.html"));
    }

    #[test]
    fn parses_visual_and_orca_visual_with_title_and_escapes() {
        let v = parse_visual_directive_line(
            "  ::visual{file=\"chart.html\" title=\"Latency \\\"p95\\\"\"}  ",
        )
        .unwrap();
        assert_eq!(v.file, "chart.html");
        assert_eq!(v.title, "Latency \"p95\"");
        assert_eq!(v.raw, "::visual{file=\"chart.html\" title=\"Latency \\\"p95\\\"\"}");

        let w = parse_visual_directive_line("::orca-visual{file='a.html'}").unwrap();
        assert_eq!(w.file, "a.html");
        assert_eq!(w.title, "");
        assert_eq!(w.display_title(), "a.html");
    }

    #[test]
    fn rejects_broken_or_unsafe_directives() {
        assert!(parse_visual_directive_line("::visual{file=\"../x.html\"}").is_none());
        assert!(parse_visual_directive_line("::visual{file=\"x.svg\"}").is_none());
        assert!(parse_visual_directive_line("::visual{file=\"x.html\"title=\"t\"}").is_none());
        assert!(parse_visual_directive_line("::visual{file=\"x.html\"} trailing").is_none());
        assert!(parse_visual_directive_line("::visual{file='x.html}").is_none());
        assert!(parse_visual_directive_line("plain text").is_none());
        assert!(parse_visual_directive_line("::visual{file=\"x.html\"}\n::visual{file=\"y.html\"}").is_none());
    }

    #[test]
    fn scans_multiple_directive_lines() {
        let text = "intro\n::visual{file=\"a.html\" title=\"A\"}\n\n::visual{file=\"b.html\"}";
        let found = parse_visual_directives(text);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].file, "a.html");
        assert_eq!(found[1].title, "");
    }
}
