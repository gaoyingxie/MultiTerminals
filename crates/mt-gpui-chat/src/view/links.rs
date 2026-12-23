//! Markdown link targets: safe classification of `http(s)`/`mailto` URLs vs local files.

use mt_workspace_model::file_links::{extract_file_links, resolve_file_link};

use crate::view::state::ChatViewEvent;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    Url(String),
    File { path: String, line: Option<i64>, column: Option<i64> },
}

impl LinkTarget {
    pub fn into_event(self) -> ChatViewEvent {
        match self {
            LinkTarget::Url(url) => ChatViewEvent::OpenLink { url },
            LinkTarget::File { path, line, column } => ChatViewEvent::OpenFile { path, line, column },
        }
    }
    pub fn url(&self) -> Option<&str> {
        match self { LinkTarget::Url(url) => Some(url), _ => None }
    }
    pub fn file_path(&self) -> Option<&str> {
        match self { LinkTarget::File { path, .. } => Some(path), _ => None }
    }
}

fn split_scheme(href: &str) -> Option<(String, &str)> {
    let bytes = href.as_bytes();
    if !bytes.first()?.is_ascii_alphabetic() { return None; }
    for (i, &b) in bytes.iter().enumerate().skip(1) {
        if b == b':' {
            if i == 1 && matches!(bytes.get(2), Some(b'/' | b'\\')) { return None; }
            return Some((href[..i].to_ascii_lowercase(), &href[i + 1..]));
        }
        if !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-')) { return None; }
    }
    None
}

fn has_control_or_whitespace(v: &str) -> bool { v.chars().any(|c| c.is_control() || c.is_whitespace()) }

fn validate_web_url(scheme: &str, rest: &str, href: &str) -> Option<LinkTarget> {
    if has_control_or_whitespace(href) { return None; }
    match scheme {
        "http" | "https" => {
            let after = rest.strip_prefix("//")?;
            let valid = !after.is_empty()
                && !after.starts_with('/')
                && after.chars().any(|c| c.is_ascii_alphanumeric() || !c.is_ascii_punctuation());
            valid.then(|| LinkTarget::Url(href.to_string()))
        }
        "mailto" => (!rest.trim().is_empty() && rest.contains('@')).then(|| LinkTarget::Url(href.to_string())),
        _ => None,
    }
}

fn unbracket(href: &str) -> &str {
    let t = href.trim();
    t.strip_prefix('<').and_then(|s| s.strip_suffix('>')).map(str::trim).unwrap_or(t)
}

fn resolve_local_path(href: &str, cwd: &str, home: Option<&str>) -> Option<LinkTarget> {
    let full_len = href.encode_utf16().count();
    let exact = extract_file_links(href)
        .into_iter()
        .find(|p| p.start_index == 0 && p.end_index == full_len && p.display_text == href);
    if let Some(parsed) = exact {
        if let Some(r) = resolve_file_link(&parsed, cwd, home) {
            return Some(LinkTarget::File { path: r.absolute_path, line: r.line, column: r.column });
        }
        mt_workspace_model::file_links::normalize_absolute_path(href)?;
    }
    let path = mt_workspace_model::file_links::resolve_image_source(href, cwd, home)?;
    Some(LinkTarget::File { path, line: None, column: None })
}

pub(super) fn encode_path_link(path: &str, line: Option<i64>, column: Option<i64>) -> String {
    let mut out = String::from("mtpath:");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    match (line, column) {
        (Some(l), Some(c)) => out.push_str(&format!("?line={l}&column={c}")),
        (Some(l), None) => out.push_str(&format!("?line={l}")),
        (None, Some(c)) => out.push_str(&format!("?column={c}")),
        (None, None) => {}
    }
    out
}

fn decode_path_link(href: &str) -> Option<LinkTarget> {
    let rest = href.strip_prefix("mtpath:")?;
    let (encoded, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (raw, mut bytes, mut i) = (encoded.as_bytes(), Vec::with_capacity(encoded.len()), 0usize);
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            let hex = std::str::from_utf8(&raw[i + 1..i + 3]).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(bytes).ok().filter(|p| !p.is_empty())?;
    let (mut line, mut column) = (None, None);
    for pair in query.split('&') {
        if let Some(v) = pair.strip_prefix("line=") { line = v.parse::<i64>().ok().filter(|&n| n > 0); }
        else if let Some(v) = pair.strip_prefix("column=") { column = v.parse::<i64>().ok().filter(|&n| n > 0); }
    }
    Some(LinkTarget::File { path, line, column })
}

pub fn parse_link_target(href: &str, cwd: &str, home: Option<&str>) -> Option<LinkTarget> {
    let raw = unbracket(href);
    if raw.starts_with("mtpath:") { return decode_path_link(raw); }
    if raw.is_empty() || raw.starts_with('#') || raw.contains('\0') { return None; }
    if let Some((scheme, rest)) = split_scheme(raw) {
        return match scheme.as_str() {
            "http" | "https" | "mailto" => validate_web_url(&scheme, rest, raw),
            "file" => resolve_local_path(raw, cwd, home),
            _ => None,
        };
    }
    resolve_local_path(raw, cwd, home)
}

pub fn is_safe_link(href: &str, cwd: &str, home: Option<&str>) -> bool {
    parse_link_target(href, cwd, home).is_some()
}

pub fn link_click_event(href: &str, cwd: &str, home: Option<&str>) -> Option<ChatViewEvent> {
    parse_link_target(href, cwd, home).map(LinkTarget::into_event)
}

pub fn file_link_label(path: &str, line: Option<i64>, column: Option<i64>) -> String {
    match (line, column) {
        (Some(l), Some(c)) => format!("{path}:{l}:{c}"),
        (Some(l), None) => format!("{path}:{l}"),
        (None, _) => path.to_string(),
    }
}

pub(crate) fn click_event(target: LinkTarget, x: i32, y: i32, modifiers: gpui::Modifiers) -> ChatViewEvent {
    match target {
        LinkTarget::File { path, line, column } => ChatViewEvent::OpenFileMenu {
            path, line, column, x, y,
            ctrl: modifiers.control || modifiers.platform,
            shift: modifiers.shift,
        },
        other => other.into_event(),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    const CWD: &str = "C:\\Users\\alice\\projects\\MultiTerminals";
    const HOME: &str = "C:\\Users\\me";

    fn parse(href: &str) -> Option<LinkTarget> {
        parse_link_target(href, CWD, Some(HOME))
    }

    #[test]
    fn accepts_http_https_and_mailto_urls() {
        assert_eq!(
            parse("https://example.com/a?b=1#c"),
            Some(LinkTarget::Url("https://example.com/a?b=1#c".into()))
        );
        assert_eq!(
            parse("http://localhost:3000/x"),
            Some(LinkTarget::Url("http://localhost:3000/x".into()))
        );
        assert_eq!(
            parse("mailto:someone@example.com"),
            Some(LinkTarget::Url("mailto:someone@example.com".into()))
        );
        assert_eq!(
            parse("HTTPS://Example.com"),
            Some(LinkTarget::Url("HTTPS://Example.com".into())),
            "scheme check is case-insensitive, spelling kept"
        );
    }

    #[test]
    fn rejects_dangerous_and_unknown_schemes() {
        for href in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "vbscript:msgbox(1)",
            "ftp://example.com/x",
            "ssh://host/x",
            "tel:123",
            "http://",
            "http:///x",
            "https://exa mple.com",
            "mailto:",
            "mailto:no-at-sign",
        ] {
            assert_eq!(parse(href), None, "should reject {href:?}");
        }
    }

    #[test]
    fn rejects_empty_and_fragment_targets() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("   "), None);
        assert_eq!(parse("#section"), None);
        assert_eq!(parse_target_owned("#"), None);
    }

    fn parse_target_owned(href: &str) -> Option<LinkTarget> {
        parse_link_target(href, CWD, None)
    }

    #[test]
    fn resolves_windows_and_posix_paths_from_cwd() {
        assert_eq!(
            parse("C:\\shots\\a.png"),
            Some(LinkTarget::File {
                path: "C:/shots/a.png".into(),
                line: None,
                column: None,
            })
        );
        assert_eq!(
            parse("src/main.rs"),
            Some(LinkTarget::File {
                path: "C:/Users/alice/projects/MultiTerminals/src/main.rs".into(),
                line: None,
                column: None,
            })
        );
        assert_eq!(
            parse("./README.md"),
            Some(LinkTarget::File {
                path: "C:/Users/alice/projects/MultiTerminals/README.md".into(),
                line: None,
                column: None,
            })
        );
        assert_eq!(
            parse("C:/a b/c.png"),
            Some(LinkTarget::File {
                path: "C:/a b/c.png".into(),
                line: None,
                column: None,
            })
        );
    }

    #[test]
    fn resolves_file_urls_and_path_locations() {
        assert_eq!(
            parse("file:///C:/Users/me/card.png"),
            Some(LinkTarget::File {
                path: "C:/Users/me/card.png".into(),
                line: None,
                column: None,
            })
        );
        assert_eq!(
            parse("file://localhost/tmp/a.png"),
            Some(LinkTarget::File {
                path: "/tmp/a.png".into(),
                line: None,
                column: None,
            })
        );
        assert_eq!(
            parse("src/main.rs:12:5"),
            Some(LinkTarget::File {
                path: "C:/Users/alice/projects/MultiTerminals/src/main.rs".into(),
                line: Some(12),
                column: Some(5),
            })
        );
        assert_eq!(
            parse("~/pics/a.png"),
            Some(LinkTarget::File {
                path: "C:/Users/me/pics/a.png".into(),
                line: None,
                column: None,
            })
        );
    }

    #[test]
    fn relative_paths_without_cwd_are_rejected_but_absolute_survive() {
        assert_eq!(
            parse_link_target("src/main.rs", "", Some(HOME)),
            None
        );
        assert_eq!(
            parse_link_target("C:/shots/a.png", "", Some(HOME)),
            Some(LinkTarget::File {
                path: "C:/shots/a.png".into(),
                line: None,
                column: None,
            })
        );
        assert_eq!(
            parse_link_target("file:///C:/a.png", "", None),
            Some(LinkTarget::File {
                path: "C:/a.png".into(),
                line: None,
                column: None,
            })
        );
    }

    #[test]
    fn click_event_emits_open_link_or_open_file() {
        assert_eq!(
            link_click_event("https://example.com", CWD, Some(HOME)),
            Some(ChatViewEvent::OpenLink {
                url: "https://example.com".into()
            })
        );
        assert_eq!(
            link_click_event("src/lib.rs:7", CWD, Some(HOME)),
            Some(ChatViewEvent::OpenFile {
                path: "C:/Users/alice/projects/MultiTerminals/src/lib.rs".into(),
                line: Some(7),
                column: None,
            })
        );
        assert_eq!(
            link_click_event("javascript:alert(1)", CWD, Some(HOME)),
            None
        );
    }

    #[test]
    fn target_accessors_and_file_label() {
        let url = LinkTarget::Url("https://x.y".into());
        assert_eq!(url.url(), Some("https://x.y"));
        assert_eq!(url.file_path(), None);
        let file = LinkTarget::File {
            path: "C:/a/b.rs".into(),
            line: Some(3),
            column: Some(9),
        };
        assert_eq!(file.url(), None);
        assert_eq!(file.file_path(), Some("C:/a/b.rs"));
        assert_eq!(file_link_label("C:/a/b.rs", Some(3), Some(9)), "C:/a/b.rs:3:9");
        assert_eq!(file_link_label("C:/a/b.rs", Some(3), None), "C:/a/b.rs:3");
        assert_eq!(file_link_label("C:/a/b.rs", None, Some(9)), "C:/a/b.rs");
    }

    #[test]
    fn angle_bracketed_destination_is_unwrapped() {
        assert_eq!(
            parse("<C:\\my shots\\a.png>"),
            Some(LinkTarget::File {
                path: "C:/my shots/a.png".into(),
                line: None,
                column: None,
            })
        );
        assert!(is_safe_link("<https://example.com>", CWD, Some(HOME)));
    }
}
