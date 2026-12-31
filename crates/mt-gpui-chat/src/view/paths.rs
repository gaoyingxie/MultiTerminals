//! Turn settled chat prose into Markdown with clickable file paths and URLs.
//!
//! Rendering never touches the filesystem: `linkify_markdown_paths_cached` reads
//! only an in-memory existence cache and reports cache misses. `ChatView` probes
//! misses in batches on the background executor and refreshes rows once results
//! arrive. UNC / network-share paths are never stat-probed (SMB lookups can block
//! for 20+ seconds on unreachable hosts).

use gpui::Context;
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

use mt_workspace_model::file_links::{resolve_file_links, LocatedFileLink};

use super::links::encode_path_link;
use super::ChatView;

static URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"https?://[^\s<>"'`]+"#).unwrap_or_else(|e| panic!("invalid URL regex: {e}"))
});

const MAX_EXISTENCE_CACHE_ENTRIES: usize = 4096;
const MAX_QUEUED_PROBES: usize = 512;
const PROBE_BATCH_SIZE: usize = 128;
const MAX_MISSES_PER_LINKIFY: usize = 256;

/// Bounded, view-local in-memory cache of local path existence results.
#[derive(Debug, Default)]
pub struct PathExistenceCache {
    known: HashMap<String, bool>,
}

impl PathExistenceCache {
    pub fn get(&self, path: &str) -> Option<bool> {
        self.known.get(path).copied()
    }

    pub fn insert(&mut self, path: &str, exists: bool) {
        if self.known.len() >= MAX_EXISTENCE_CACHE_ENTRIES && !self.known.contains_key(path) {
            self.known.clear();
        }
        self.known.insert(path.to_string(), exists);
    }

    pub fn len(&self) -> usize {
        self.known.len()
    }
}

/// Whether `path` may be checked with local `Path::exists`.
/// UNC (`\\server\share`, `//server/share`) and extended `\\?\` prefixes are never
/// probed: touching an unreachable network share can stall for many seconds.
pub fn should_probe_local_fs(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with("//") || trimmed.starts_with("\\\\") {
        return false;
    }
    true
}

/// Synchronous filesystem existence check for background threads only.
/// Never call this from render code; UNC paths short-circuit to `false`.
pub fn probe_local_path_now(path: &str) -> bool {
    if !should_probe_local_fs(path) {
        return false;
    }
    std::path::Path::new(path).exists()
}

fn is_unc_display(text: &str) -> bool {
    text.starts_with("//") || text.starts_with("\\\\")
}

fn is_absolute_or_home_display(display: &str) -> bool {
    if display.starts_with("~/") || display.starts_with("~\\") || display.starts_with('/') {
        return true;
    }
    if display.starts_with("\\\\") {
        return true;
    }
    let bytes = display.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

fn is_explicit_relative_display(display: &str) -> bool {
    ["./", ".\\", "../", "..\\"].iter().any(|prefix| display.starts_with(prefix))
}

fn has_file_extension(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or("");
    name.rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty())
}

/// A chat link must be path-shaped and, when it is only a plain relative path,
/// must resolve to something in `cache`. Absolute paths, `~/…` and explicit
/// `./`/`../` paths keep the 0.9.9 ergonomics without IO; UNC paths are linked
/// by extension shape only and are NEVER probed.
fn accept_chat_link(
    link: &LocatedFileLink,
    lookup: &dyn Fn(&str) -> Option<bool>,
    misses: &mut Vec<String>,
) -> bool {
    let display = link.display_text.as_str();
    if !(display.contains('/') || display.contains('\\')) {
        return false;
    }
    // UNC check comes first so is_absolute_or_home_display's `\\` branch cannot
    // bypass the network-share handling.
    if is_unc_display(display) || is_unc_display(&link.absolute_path) {
        return has_file_extension(&link.absolute_path);
    }
    if is_absolute_or_home_display(display) || is_explicit_relative_display(display) {
        return true;
    }
    if !should_probe_local_fs(&link.absolute_path) {
        return has_file_extension(&link.absolute_path);
    }
    match lookup(&link.absolute_path) {
        Some(exists) => exists,
        None => {
            if misses.len() < MAX_MISSES_PER_LINKIFY {
                misses.push(link.absolute_path.clone());
            }
            // Until background probe confirms existence, keep plain text so
            // false-positive slugs (`origin/main`, `persist.rs`) never flicker.
            false
        }
    }
}

/// Render-safe entry point with an empty cache: zero filesystem IO, links only
/// syntax-explicit absolute / home / `./` paths and cached hits.
pub fn linkify_markdown_paths(source: &str, cwd: &str, home: Option<&str>) -> String {
    linkify_markdown_paths_cached(source, cwd, home, &PathExistenceCache::default(), &mut Vec::new())
}

/// Cache-only linkification used by the chat renderer: pure memory lookups and
/// a list of missing paths for background probing; never touches disk.
pub fn linkify_markdown_paths_cached(
    source: &str,
    cwd: &str,
    home: Option<&str>,
    cache: &PathExistenceCache,
    misses: &mut Vec<String>,
) -> String {
    linkify_with_lookup(source, cwd, home, &|path| cache.get(path), misses)
}

/// Core linkification parameterized by an existence lookup closure (in-memory
/// cache in production, explicit fixture lookup in unit tests).
pub fn linkify_with_lookup(
    source: &str,
    cwd: &str,
    home: Option<&str>,
    lookup: &dyn Fn(&str) -> Option<bool>,
    misses: &mut Vec<String>,
) -> String {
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
            out.push_str(&linkify_line(body, cwd, home, lookup, misses));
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

fn linkify_line(
    line: &str,
    cwd: &str,
    home: Option<&str>,
    lookup: &dyn Fn(&str) -> Option<bool>,
    misses: &mut Vec<String>,
) -> String {
    let bytes = line.as_bytes();
    let (mut out, mut seg_start, mut i) = (String::with_capacity(line.len() + 32), 0usize, 0usize);
    while i < bytes.len() {
        if let Some(end) = protected_markdown_link_end(line, i) {
            if seg_start < i { out.push_str(&linkify_plain_segment(&line[seg_start..i], cwd, home, lookup, misses)); }
            out.push_str(&line[i..end]);
            (i, seg_start) = (end, end);
            continue;
        }
        if bytes[i] == b'`' {
            if let Some(end) = inline_code_span_end(line, i) {
                if seg_start < i { out.push_str(&linkify_plain_segment(&line[seg_start..i], cwd, home, lookup, misses)); }
                let span = &line[i..end];
                out.push_str(linkify_code_span(span, cwd, home, lookup, misses).as_deref().unwrap_or(span));
                (i, seg_start) = (end, end);
                continue;
            }
        }
        let Some(ch) = line[i..].chars().next() else { break };
        i += ch.len_utf8();
    }
    if seg_start < line.len() { out.push_str(&linkify_plain_segment(&line[seg_start..], cwd, home, lookup, misses)); }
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

fn linkify_code_span(
    span: &str,
    cwd: &str,
    home: Option<&str>,
    lookup: &dyn Fn(&str) -> Option<bool>,
    misses: &mut Vec<String>,
) -> Option<String> {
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
    if !accept_chat_link(link, lookup, misses) {
        return None;
    }
    let dest = encode_path_link(&link.absolute_path, link.line, link.column);
    Some(format!("[{span}]({dest})"))
}

fn linkify_plain_segment(
    segment: &str,
    cwd: &str,
    home: Option<&str>,
    lookup: &dyn Fn(&str) -> Option<bool>,
    misses: &mut Vec<String>,
) -> String {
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
        if !accept_chat_link(&link, lookup, misses) { continue; }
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

impl ChatView {
    /// Queue uncached local path candidates for off-thread existence probing.
    /// Non-blocking: safe to call from render, which only queues memory items and
    /// spawns async tasks; `Path::exists` runs strictly on `background_executor`.
    pub(super) fn queue_path_probes(&mut self, candidates: Vec<String>, cx: &mut Context<Self>) {
        for path in candidates {
            if !should_probe_local_fs(&path) { continue; }
            if self.path_exists_cache.get(&path).is_some() { continue; }
            if self.path_probe_inflight.contains(&path) { continue; }
            if self.path_probe_queued.len() >= MAX_QUEUED_PROBES { break; }
            if !self.path_probe_queued.contains(&path) {
                self.path_probe_queued.push(path);
            }
        }
        self.pump_path_probes(cx);
    }

    fn pump_path_probes(&mut self, cx: &mut Context<Self>) {
        if self.path_probe_running { return; }
        let take = self.path_probe_queued.len().min(PROBE_BATCH_SIZE);
        if take == 0 { return; }
        let batch: Vec<String> = self.path_probe_queued.drain(..take).collect();
        for path in &batch {
            self.path_probe_inflight.insert(path.clone());
        }
        self.path_probe_running = true;
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            let results: Vec<(String, bool)> = cx
                .background_executor()
                .spawn(async move {
                    batch
                        .into_iter()
                        .map(|path| {
                            let exists = probe_local_path_now(&path);
                            (path, exists)
                        })
                        .collect()
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                let mut found = false;
                for (path, exists) in results {
                    found |= exists;
                    this.path_exists_cache.insert(&path, exists);
                    this.path_probe_inflight.remove(&path);
                }
                this.path_probe_running = false;
                this.path_probe_rev = this.path_probe_rev.wrapping_add(1);
                if found { this.timeline_scroll.remeasure_all(); }
                this.pump_path_probes(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::links::{parse_link_target, LinkTarget};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempWorkspace {
        root: PathBuf,
    }

    impl TempWorkspace {
        fn new(tag: &str) -> Self {
            let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "mt-chat-paths-{}-{tag}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&root).expect("create temp workspace");
            Self { root }
        }

        fn write(&self, relative: &str) {
            let path = self.root.join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create temp parent");
            }
            std::fs::write(path, b"x").expect("write temp file");
        }

        fn cwd(&self) -> String {
            let raw = self.root.to_string_lossy().replace('\\', "/");
            mt_workspace_model::file_links::normalize_absolute_path(&raw)
                .map(|p| p.normalized)
                .unwrap_or(raw)
        }

        fn absolute(&self, relative: &str) -> String {
            format!("{}/{}", self.cwd().trim_end_matches('/'), relative)
        }
    }

    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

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
        let tmp = TempWorkspace::new("relative");
        tmp.write("src/renderer/app.ts");
        let cwd = tmp.cwd();
        let out = linkify_with_lookup("Edit `src/renderer/app.ts` today", &cwd, None, &|p| Some(probe_local_path_now(p)), &mut Vec::new());
        assert!(out.contains("[`src/renderer/app.ts`](mtpath:"), "{out}");
        let href = href_after(&out);
        assert_eq!(
            parse_link_target(&href, "", None),
            Some(LinkTarget::File {
                path: tmp.absolute("src/renderer/app.ts"),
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
        let tmp = TempWorkspace::new("quoted-chinese");
        tmp.write("src/中文文件.ts");
        let cwd = tmp.cwd();
        let out = linkify_with_lookup(r#"打开 "src/中文文件.ts:7" 完成"#, &cwd, Some("C:/Users/me"), &|p| Some(probe_local_path_now(p)), &mut Vec::new());
        assert!(out.contains("[src/中文文件.ts:7](mtpath:"), "{out}");
        assert_eq!(
            parse_link_target(&href_after(&out), "", None),
            Some(LinkTarget::File {
                path: tmp.absolute("src/中文文件.ts"),
                line: Some(7),
                column: None,
            })
        );
        assert!(out.starts_with("打开 \""));
        assert!(out.ends_with("\" 完成"));
    }

    #[test]
    fn links_inline_code_chinese_paths() {
        let tmp = TempWorkspace::new("code-chinese");
        tmp.write("src/中文文件.ts");
        let cwd = tmp.cwd();
        let out = linkify_with_lookup("Edit `src/中文文件.ts` today", &cwd, None, &|p| Some(probe_local_path_now(p)), &mut Vec::new());
        assert!(out.contains("[`src/中文文件.ts`](mtpath:"), "{out}");
        assert_eq!(
            parse_link_target(&href_after(&out), "", None),
            Some(LinkTarget::File {
                path: tmp.absolute("src/中文文件.ts"),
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

    #[test]
    fn rejects_screenshot_false_positives() {
        let tmp = TempWorkspace::new("false-positives");
        let cwd = tmp.cwd();
        for sample in [
            "origin/main",
            "author/committer",
            "带引号中文/行内代码路径点击",
            "排查/修复已完成",
            "正文/图片下方",
            "Worked/Working",
            "DirectComposition/",
            "绝对/中文引号",
            "timeline_row.rs:485-499",
            "timeline_scroll.rs:312-322",
            "persist.rs",
            "pi_session.rs",
            "crates/mt-gpui-chat/src/view/timeline_row.rs:485-499",
            r"\.claude.json",
            "(20/20)",
            "release/MultiTerminals_1.0.8_x64-setup.exe",
            "linkify_markdown_paths",
            "cwd/home",
            "Worked for <1s",
        ] {
            let source = format!("验证 {sample} 完成");
            for cwd in [cwd.as_str(), "", r"C:\Users\gaoyingxie"] {
                let out = linkify_markdown_paths(&source, cwd, Some("C:/Users/gaoyingxie"));
                assert!(!out.contains("mtpath:"), "{sample:?} must stay plain: {out}");
                assert_eq!(out, source, "{sample:?} must not be rewritten: {out}");
            }
        }
    }

    #[test]
    fn links_existing_relative_paths_under_cwd() {
        let tmp = TempWorkspace::new("relative-existing");
        tmp.write("crates/mt-gpui-chat/src/view/paths.rs");
        tmp.write("release/MultiTerminals_1.0.8_x64-setup.exe");
        let cwd = tmp.cwd();

        let lookup = |p: &str| Some(probe_local_path_now(p));
        let out = linkify_with_lookup("检查 crates/mt-gpui-chat/src/view/paths.rs 完成", &cwd, None, &lookup, &mut Vec::new());
        assert_eq!(
            parse_link_target(&href_after(&out), "", None),
            Some(LinkTarget::File {
                path: tmp.absolute("crates/mt-gpui-chat/src/view/paths.rs"),
                line: None,
                column: None,
            })
        );

        let out = linkify_with_lookup("检查 `release/MultiTerminals_1.0.8_x64-setup.exe` 完成", &cwd, None, &lookup, &mut Vec::new());
        assert_eq!(
            parse_link_target(&href_after(&out), "", None),
            Some(LinkTarget::File {
                path: tmp.absolute("release/MultiTerminals_1.0.8_x64-setup.exe"),
                line: None,
                column: None,
            })
        );
    }

    #[test]
    fn preserves_quoted_and_inline_code_absolute_paths() {
        let path = r"C:\Users\gaoyingxie\Documents\高英协的笔记\H73\voxel-terrain-ppt\01-环境交互篇.pptx";
        let expected = "C:/Users/gaoyingxie/Documents/高英协的笔记/H73/voxel-terrain-ppt/01-环境交互篇.pptx";
        let quoted = linkify_markdown_paths(
            &format!("打开 \"{path}\" 完成"),
            "",
            Some(r"C:\Users\gaoyingxie"),
        );
        assert!(quoted.starts_with("打开 \""), "{quoted}");
        assert!(quoted.ends_with("\" 完成"), "{quoted}");
        assert_eq!(
            parse_link_target(&href_after(&quoted), "", None),
            Some(LinkTarget::File {
                path: expected.to_string(),
                line: None,
                column: None,
            })
        );

        let code = linkify_markdown_paths(
            &format!("打开 `{path}` 完成"),
            "",
            Some(r"C:\Users\gaoyingxie"),
        );
        assert!(code.contains(&format!("[`{path}`](mtpath:")), "{code}");
        assert_eq!(
            parse_link_target(&href_after(&code), "", None),
            Some(LinkTarget::File {
                path: expected.to_string(),
                line: None,
                column: None,
            })
        );

        let spaced = r"C:\Program Files\高英协 的笔记\01-环境交互篇.pptx";
        let spaced_expected = "C:/Program Files/高英协 的笔记/01-环境交互篇.pptx";
        let quoted_spaced = linkify_markdown_paths(
            &format!("打开 \"{spaced}\" 完成"),
            "",
            Some(r"C:\Users\me"),
        );
        assert!(quoted_spaced.starts_with("打开 \""), "{quoted_spaced}");
        assert!(quoted_spaced.ends_with("\" 完成"), "{quoted_spaced}");
        assert_eq!(
            parse_link_target(&href_after(&quoted_spaced), "", None),
            Some(LinkTarget::File {
                path: spaced_expected.to_string(),
                line: None,
                column: None,
            })
        );

        let code_spaced = linkify_markdown_paths(&format!("打开 `{spaced}` 完成"), "", None);
        assert_eq!(
            parse_link_target(&href_after(&code_spaced), "", None),
            Some(LinkTarget::File {
                path: spaced_expected.to_string(),
                line: None,
                column: None,
            })
        );
    }

    #[test]
    fn preserves_dotfile_absolute_paths_in_quotes_and_code() {
        let path = r"C:\Users\gaoyingxie\.claude.json";
        let expected = "C:/Users/gaoyingxie/.claude.json";
        for source in [
            format!("打开 \"{path}\" 完成"),
            format!("打开 `{path}` 完成"),
            format!("打开 {path} 完成"),
        ] {
            let out = linkify_markdown_paths(&source, "", Some(r"C:\Users\gaoyingxie"));
            assert_eq!(
                parse_link_target(&href_after(&out), "", None),
                Some(LinkTarget::File {
                    path: expected.to_string(),
                    line: None,
                    column: None,
                }),
                "{out}"
            );
        }

        let quoted = linkify_markdown_paths(
            &format!("打开 \"{path}\" 完成"),
            "",
            Some(r"C:\Users\gaoyingxie"),
        );
        assert!(quoted.contains(r"[C:\\Users\\gaoyingxie\\.claude.json](mtpath:"), "{quoted}");

        let code = linkify_markdown_paths(
            &format!("打开 `{path}` 完成"),
            "",
            Some(r"C:\Users\gaoyingxie"),
        );
        assert!(code.contains(&format!("[`{path}`](mtpath:")), "{code}");
    }

    #[test]
    fn leaves_explicit_markdown_file_and_http_links_unchanged() {
        let source = "[doc](file:///C:/Users/me/a.txt) and [web](http://example.com/a)";
        assert_eq!(linkify_markdown_paths(source, "G:/repo", None), source);
    }

    #[test]
    fn unc_paths_are_never_stat_probed_and_link_by_extension_shape() {
        assert!(!should_probe_local_fs(r"\\nonexistent-server-xyz\share\foo.md"));
        assert!(!should_probe_local_fs("//nonexistent-server-xyz/share"));
        assert!(!should_probe_local_fs("//?/UNC/server/share/a.md"));
        assert!(!should_probe_local_fs("\\\\?\\UNC\\server\\share\\a.md"));
        assert!(should_probe_local_fs(r"C:\work\src\main.rs"));
        assert!(should_probe_local_fs("src/main.rs"));
        assert!(!should_probe_local_fs(""));

        // Direct probe helper short-circuits without touching the network.
        assert!(!probe_local_path_now(r"\\nonexistent-server-xyz\share\foo.md"));
        assert!(!probe_local_path_now("//nonexistent-server-xyz/share"));

        // Linkification must never pass a UNC path to the existence lookup closure.
        let mut misses = Vec::new();
        let lookup = |p: &str| -> Option<bool> {
            assert!(should_probe_local_fs(p), "lookup invoked for non-local/UNC path: {p}");
            Some(false)
        };
        let unc_text = r"See \\nonexistent-server-xyz\share\foo.md and `\\nonexistent-server-xyz\share\bar.rs` here";
        let out = linkify_with_lookup(unc_text, "C:/work", None, &lookup, &mut misses);
        assert!(out.contains("mtpath:"), "UNC files with extensions still link without probing: {out}");
        assert!(misses.is_empty(), "UNC paths are never queued for probing: {misses:?}");

        // Render-facing default linkify also produces UNC links without any cache hit.
        let default_out = linkify_markdown_paths(unc_text, "C:/work", None);
        assert!(default_out.contains("mtpath:"), "{default_out}");
    }

    #[test]
    fn render_linkify_is_pure_cache_only_and_queues_background_misses_once() {
        let tmp = TempWorkspace::new("cache-only-render");
        tmp.write("src/renderer/app.ts");
        let cwd = tmp.cwd();
        let mut cache = PathExistenceCache::default();

        // First render on cold cache: real file on disk is NOT probed synchronously;
        // it renders plain text and records exactly one background probe miss.
        let mut misses = Vec::new();
        let first = linkify_markdown_paths_cached("Edit `src/renderer/app.ts` now", &cwd, None, &cache, &mut misses);
        assert!(!first.contains("mtpath:"), "cold cache must not touch disk in render: {first}");
        assert_eq!(misses.len(), 1, "missing path queued for background probe: {misses:?}");
        let abs = tmp.absolute("src/renderer/app.ts");

        // Applying background results warms the cache; next render links without misses.
        cache.insert(&abs, true);
        let mut misses_after = Vec::new();
        let second = linkify_markdown_paths_cached("Edit `src/renderer/app.ts` now", &cwd, None, &cache, &mut misses_after);
        assert!(second.contains("mtpath:"), "warm cache hit links: {second}");
        assert!(misses_after.is_empty(), "cache hit produces zero new probe requests (no render loop)");

        // Negative cache results also suppress repeat probes and stay plain text.
        cache.insert("C:/missing/rel-dir/nope.ts", false);
        let mut neg_misses = Vec::new();
        let out = linkify_with_lookup(
            "see nope-file",
            "C:/missing/rel-dir",
            None,
            &|p| cache.get(p),
            &mut neg_misses,
        );
        assert!(!out.contains("mtpath:"));
        assert!(neg_misses.is_empty());
    }

    #[test]
    fn path_existence_cache_is_bounded() {
        let mut cache = PathExistenceCache::default();
        for i in 0..(MAX_EXISTENCE_CACHE_ENTRIES + 50) {
            cache.insert(&format!("C:/p/{i}.txt"), true);
            assert!(cache.len() <= MAX_EXISTENCE_CACHE_ENTRIES);
        }
    }
}
