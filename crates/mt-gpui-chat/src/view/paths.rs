//! Turn settled chat prose into Markdown with clickable file paths and URLs.

use regex::Regex;
use std::sync::LazyLock;

use mt_workspace_model::file_links::resolve_file_links;

use super::links::encode_path_link;

static URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"https?://[^\s<>"'`]+"#).unwrap_or_else(|e| panic!("invalid URL regex: {e}"))
});

/// Rewrite resolved file paths and bare URLs into Markdown links.
pub fn linkify_markdown_paths(source: &str, cwd: &str, home: Option<&str>) -> String {
    if source.is_empty() { return source.to_string(); }
    let mut out = String::with_capacity(source.len() + 64);
    let mut fence: Option<(char, usize)> = None;
    for line in source.split_inclusive('\n') {
        let body_len = line.trim_end_matches(['\n', '\r']).len();
        let (body, ending) = (&line[..body_len], &line[body_len..]);
        if let Some((ch, len)) = fence {
            out.push_str(body);
            if is_fence_close(body, ch, len) { fence = None; }
        } else if let Some(open) = fence_open(body) {
            fence = Some(open);
            out.push_str(body);
        } else {
            out.push_str(&linkify_line(body, cwd, home));
        }
        out.push_str(ending);
    }
    out
}

fn fence_open(body: &str) -> Option<(char, usize)> {
    let indent = body.len() - body.trim_start_matches(' ').len();
    if indent > 3 { return None; }
    let rest = &body[indent..];
    let ch = rest.chars().next().filter(|&c| c == '`' || c == '~')?;
    let run = rest.chars().take_while(|&c| c == ch).count();
    (run >= 3).then_some((ch, run))
}

fn is_fence_close(body: &str, ch: char, len: usize) -> bool {
    let indent = body.len() - body.trim_start_matches(' ').len();
    if indent > 3 { return false; }
    let rest = &body[indent..];
    let run = rest.chars().take_while(|&c| c == ch).count();
    run >= len && rest[run * ch.len_utf8()..].trim().is_empty()
}

fn linkify_line(line: &str, cwd: &str, home: Option<&str>) -> String {
    let bytes = line.as_bytes();
    let (mut out, mut seg_start, mut i) = (String::with_capacity(line.len() + 32), 0usize, 0usize);
    while i < bytes.len() {
        if let Some(end) = protected_markdown_link_end(line, i) {
            if seg_start < i { out.push_str(&linkify_plain_segment(&line[seg_start..i], cwd, home)); }
            out.push_str(&line[i..end]);
            (i, seg_start) = (end, end);
            continue;
        }
        if bytes[i] == b'`' {
            if let Some(end) = inline_code_span_end(line, i) {
                if seg_start < i { out.push_str(&linkify_plain_segment(&line[seg_start..i], cwd, home)); }
                let span = &line[i..end];
                out.push_str(linkify_code_span(span, cwd, home).as_deref().unwrap_or(span));
                (i, seg_start) = (end, end);
                continue;
            }
        }
        let Some(ch) = line[i..].chars().next() else { break };
        i += ch.len_utf8();
    }
    if seg_start < line.len() { out.push_str(&linkify_plain_segment(&line[seg_start..], cwd, home)); }
    out
}

fn protected_markdown_link_end(line: &str, start: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let rest = &line[start..];
    let open = if rest.starts_with("![") { 2 } else if rest.starts_with('[') { 1 } else { return None };
    let (mut i, mut depth) = (start + open, 1usize);
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = (i + 2).min(bytes.len()),
            b'[' => { depth += 1; i += 1; }
            b']' => { depth -= 1; if depth == 0 { break; } i += 1; }
            _ => i += 1,
        }
    }
    if depth != 0 || bytes.get(i + 1) != Some(&b'(') { return None; }
    let (mut j, mut parens) = (i + 2, 1usize);
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j = (j + 2).min(bytes.len()),
            b'(' => { parens += 1; j += 1; }
            b')' => { parens -= 1; if parens == 0 { return Some(j + 1); } j += 1; }
            _ => j += 1,
        }
    }
    None
}

fn inline_code_span_end(line: &str, start: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let run = bytes[start..].iter().take_while(|&&b| b == b'`').count();
    if run == 0 { return None; }
    let mut i = start + run;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let close = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            if close == run { return Some(i + close); }
            i += close;
        } else {
            i += 1;
        }
    }
    None
}

fn linkify_code_span(span: &str, cwd: &str, home: Option<&str>) -> Option<String> {
    let ticks = span.bytes().take_while(|&b| b == b'`').count();
    if ticks == 0 || span.len() < ticks * 2 { return None; }
    let trimmed = span[ticks..span.len() - ticks].trim();
    if trimmed.is_empty() || !(trimmed.contains('/') || trimmed.contains('\\')) { return None; }
    let links = resolve_file_links(trimmed, cwd, home);
    let link = links.first()?;
    let whole = trimmed.chars().map(char::len_utf16).sum::<usize>();
    if links.len() != 1 || link.start_index != 0 || link.end_index != whole || link.display_text != trimmed {
        return None;
    }
    let dest = encode_path_link(&link.absolute_path, link.line, link.column);
    Some(format!("[{span}]({dest})"))
}

fn linkify_plain_segment(segment: &str, cwd: &str, home: Option<&str>) -> String {
    let (mut url_ranges, mut replacements) = (Vec::new(), Vec::new());
    for found in URL_RE.find_iter(segment) {
        let mut url = found.as_str();
        while let Some(last) = url.chars().last() {
            let trim = match last {
                '.' | ',' | ';' | ':' | '!' | '?' => true,
                ')' => url.matches(')').count() > url.matches('(').count(),
                ']' => url.matches(']').count() > url.matches('[').count(),
                '}' => url.matches('}').count() > url.matches('{').count(),
                _ => false,
            };
            if trim { url = &url[..url.len() - last.len_utf8()]; } else { break; }
        }
        if url.len() <= "https://".len() || url.contains(['<', '>', '\n']) { continue; }
        let end = found.start() + url.len();
        url_ranges.push((found.start(), end));
        replacements.push((found.start(), end, format!("[{}](<{url}>)", escape_markdown_label(url))));
    }

    for link in resolve_file_links(segment, cwd, home) {
        if !(link.display_text.contains('/') || link.display_text.contains('\\')) { continue; }
        let (start, end) = (utf16_to_byte(segment, link.start_index), utf16_to_byte(segment, link.end_index));
        if start >= end || end > segment.len() || url_ranges.iter().any(|&(s, e)| start < e && end > s) {
            continue;
        }
        let display = &segment[start..end];
        if display.contains(['\n', '\r', '<', '>']) { continue; }
        let dest = encode_path_link(&link.absolute_path, link.line, link.column);
        replacements.push((start, end, format!("[{}]({dest})", escape_markdown_label(display))));
    }
    if replacements.is_empty() { return segment.to_string(); }
    replacements.sort_by_key(|(s, e, _)| (*s, std::cmp::Reverse(*e)));
    let (mut out, mut cursor) = (String::with_capacity(segment.len() + 32), 0usize);
    for (start, end, text) in replacements {
        if start < cursor { continue; }
        out.push_str(&segment[cursor..start]);
        out.push_str(&text);
        cursor = end;
    }
    out.push_str(&segment[cursor..]);
    out
}

fn utf16_to_byte(text: &str, units: usize) -> usize {
    let mut seen = 0usize;
    for (index, ch) in text.char_indices() {
        if seen >= units { return index; }
        seen += ch.len_utf16();
        if seen > units { return index + ch.len_utf8(); }
    }
    text.len()
}

fn escape_markdown_label(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        if matches!(ch, '\\' | '[' | ']' | '*' | '_' | '`' | '~' | '<' | '>') { out.push('\\'); }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::links::{parse_link_target, LinkTarget};

    fn href_after(output: &str) -> String {
        let start = output.find("](mtpath:").expect("mtpath link") + 2;
        let end = output[start..].find(')').expect("link close") + start;
        output[start..end].to_string()
    }

    #[test]
    fn links_absolute_paths_with_position() {
        let out = linkify_markdown_paths(
            r"See C:\work\src\main.rs:12:3 now",
            r"C:\work",
            Some(r"C:\Users\me"),
        );
        assert!(out.starts_with("See ["));
        let href = href_after(&out);
        assert_eq!(
            parse_link_target(&href, "", None),
            Some(LinkTarget::File {
                path: "C:/work/src/main.rs".to_string(),
                line: Some(12),
                column: Some(3),
            })
        );
        assert!(out.ends_with(" now"));
    }

    #[test]
    fn links_relative_paths_and_inline_code() {
        let out = linkify_markdown_paths("Edit `src/renderer/app.ts` today", "G:/repo", None);
        assert!(out.contains("[`src/renderer/app.ts`](mtpath:"));
        let href = href_after(&out);
        assert_eq!(
            parse_link_target(&href, "", None),
            Some(LinkTarget::File {
                path: "G:/repo/src/renderer/app.ts".to_string(),
                line: None,
                column: None,
            })
        );
    }

    #[test]
    fn leaves_fences_existing_links_and_non_paths_alone() {
        let source = "```\nC:\\work\\a.rs\n```\n[x](C:/keep)\nsettings.fontSize and 13.5px";
        let out = linkify_markdown_paths(source, "C:/work", None);
        assert!(out.contains("```\nC:\\work\\a.rs\n```"));
        assert!(out.contains("[x](C:/keep)"));
        assert!(!out.contains("mtpath:"));
    }

    #[test]
    fn autolinks_bare_http_urls() {
        let out = linkify_markdown_paths("See https://example.com/a_b?q=1.", "C:/work", None);
        assert!(out.contains("[https://example.com/a\\_b?q=1](<https://example.com/a_b?q=1>)"));
        assert!(out.ends_with('.'));
    }

    #[test]
    fn links_quoted_chinese_paths() {
        let out = linkify_markdown_paths(r#"打开 "src/中文文件.ts:7" 完成"#, "G:/repo", Some("C:/Users/me"));
        assert!(out.contains("[src/中文文件.ts:7](mtpath:"), "{out}");
        assert_eq!(
            parse_link_target(&href_after(&out), "", None),
            Some(LinkTarget::File {
                path: "G:/repo/src/中文文件.ts".to_string(),
                line: Some(7),
                column: None,
            })
        );
        assert!(out.starts_with("打开 \""));
        assert!(out.ends_with("\" 完成"));
    }

    #[test]
    fn links_inline_code_chinese_paths() {
        let out = linkify_markdown_paths("Edit `src/中文文件.ts` today", "G:/repo", None);
        assert!(out.contains("[`src/中文文件.ts`](mtpath:"), "{out}");
        assert_eq!(
            parse_link_target(&href_after(&out), "", None),
            Some(LinkTarget::File {
                path: "G:/repo/src/中文文件.ts".to_string(),
                line: None,
                column: None,
            })
        );
    }

    #[test]
    fn links_dotfile_preserves_windows_backslashes() {
        let out = linkify_markdown_paths(
            r"See C:\Users\gaoyingxie\.claude.json now",
            "",
            Some(r"C:\Users\gaoyingxie"),
        );
        assert!(out.contains(r"[C:\\Users\\gaoyingxie\\.claude.json](mtpath:"), "{out}");
        assert_eq!(
            parse_link_target(&href_after(&out), "", None),
            Some(LinkTarget::File {
                path: "C:/Users/gaoyingxie/.claude.json".to_string(),
                line: None,
                column: None,
            })
        );
    }

    #[test]
    fn empty_cwd_still_links_absolute_and_home_paths() {
        let plain = linkify_markdown_paths(r"See C:\work\src\main.rs now", "", Some(r"C:\Users\me"));
        assert!(plain.contains(r"[C:\\work\\src\\main.rs](mtpath:"), "{plain}");
        assert_eq!(
            parse_link_target(&href_after(&plain), "", None),
            Some(LinkTarget::File {
                path: "C:/work/src/main.rs".to_string(),
                line: None,
                column: None,
            })
        );

        let code = linkify_markdown_paths(r"Edit `C:\work\src\main.rs` now", "", None);
        assert!(code.contains(r"[`C:\work\src\main.rs`](mtpath:"), "{code}");

        let home = linkify_markdown_paths("Open ~/notes.md today", "", Some(r"C:\Users\me"));
        assert!(home.contains(r"[\~/notes.md](mtpath:"), "{home}");
        assert_eq!(
            parse_link_target(&href_after(&home), "", None),
            Some(LinkTarget::File {
                path: "C:/Users/me/notes.md".to_string(),
                line: None,
                column: None,
            })
        );

        assert_eq!(
            linkify_markdown_paths("Edit src/relative.ts today", "", None),
            "Edit src/relative.ts today"
        );
    }
}
