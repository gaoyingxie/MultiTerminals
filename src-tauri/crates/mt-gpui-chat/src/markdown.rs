//! Markdown parsing, syntax highlighting and the streaming block cache.
//!
//! Splits top-level blocks on blank lines outside fenced code so streaming
//! deltas only re-parse the tail chunk; raw HTML stays literal text.

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use mt_gpui_theme::ColorScheme;
use pulldown_cmark::{
    Alignment as CmarkAlignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd,
};
use syntect::easy::HighlightLines;
use syntect::highlighting::{Style, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

use crate::view::visual::{parse_visual_directive_line, VisualDirective, MAX_VISUALS_PER_MESSAGE};

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
static THEMES: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);
static FALLBACK_THEME: LazyLock<Theme> = LazyLock::new(Theme::default);

/// Straight 8-bit sRGB colour for one highlighted token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self { Self { r, g, b } }
    pub fn to_hsla(self) -> mt_gpui_theme::Color {
        mt_gpui_theme::Color::hex((u32::from(self.r) << 16) | (u32::from(self.g) << 8) | u32::from(self.b))
    }
}

/// One styled run inside a code line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeSpan {
    pub text: String,
    pub color: Option<Rgb>,
}

/// One line of a code block; spans preserve the highlighter's colours.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CodeLine {
    pub spans: Vec<CodeSpan>,
}

impl CodeLine {
    pub fn text(&self) -> String { self.spans.iter().map(|s| s.text.as_str()).collect() }
}

/// A fenced or indented code block, highlighted when a syntax matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeBlock {
    pub lang: Option<String>,
    pub code: String,
    pub lines: Vec<CodeLine>,
    pub highlighted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alignment { None, Left, Center, Right }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    Code(String),
    Emphasis(Vec<Inline>),
    Strong(Vec<Inline>),
    Strikethrough(Vec<Inline>),
    Link { text: Vec<Inline>, href: String },
    Image { alt: String, src: String },
    SoftBreak,
    HardBreak,
    Html(String),
}

impl Inline {
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        self.push_plain(&mut out);
        out
    }

    fn push_plain(&self, out: &mut String) {
        match self {
            Inline::Text(t) | Inline::Code(t) | Inline::Html(t) => out.push_str(t),
            Inline::Emphasis(v) | Inline::Strong(v) | Inline::Strikethrough(v) | Inline::Link { text: v, .. } => {
                for item in v { item.push_plain(out); }
            }
            Inline::Image { alt, .. } => out.push_str(alt),
            Inline::SoftBreak | Inline::HardBreak => out.push(' '),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading { level: u8, inlines: Vec<Inline> },
    Paragraph { inlines: Vec<Inline> },
    List { ordered: bool, start: u64, items: Vec<Vec<Block>> },
    BlockQuote { blocks: Vec<Block> },
    Code(CodeBlock),
    Table { alignments: Vec<Alignment>, headers: Vec<Vec<Inline>>, rows: Vec<Vec<Vec<Inline>>> },
    Rule,
    Visual(VisualDirective),
    RawHtml(String),
}

impl Block {
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        self.push_plain(&mut out);
        out
    }

    fn push_plain(&self, out: &mut String) {
        match self {
            Block::Heading { inlines, .. } | Block::Paragraph { inlines } => {
                for inline in inlines { inline.push_plain(out); }
            }
            Block::List { items, .. } => {
                for item in items {
                    for block in item {
                        if !out.is_empty() && !out.ends_with('\n') { out.push('\n'); }
                        block.push_plain(out);
                    }
                }
            }
            Block::BlockQuote { blocks } => {
                for block in blocks { block.push_plain(out); out.push('\n'); }
            }
            Block::Code(code) => out.push_str(&code.code),
            Block::Table { headers, rows, .. } => {
                let push_row = |cells: &[Vec<Inline>], out: &mut String| {
                    let cols: Vec<String> = cells
                        .iter()
                        .map(|cell| {
                            let mut s = String::new();
                            for inline in cell { inline.push_plain(&mut s); }
                            s
                        })
                        .collect();
                    out.push_str(&cols.join(" | "));
                    out.push('\n');
                };
                push_row(headers, out);
                for r in rows { push_row(r, out); }
            }
            Block::Rule => out.push_str("---"),
            Block::Visual(v) => out.push_str(&v.raw),
            Block::RawHtml(html) => out.push_str(html),
        }
    }
}

/// Counters describing cache behaviour. `last_*` covers one `set_source` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ParseStats {
    pub parsed_chunks: usize,
    pub reused_chunks: usize,
    pub highlighted_blocks: usize,
    pub total_blocks: usize,
    pub last_parsed_chunks: usize,
    pub last_reused_chunks: usize,
    pub last_highlighted_blocks: usize,
}

#[derive(Debug)]
struct CachedChunk {
    source: String,
    blocks: Vec<Arc<Block>>,
}

/// Streaming markdown document with a block-level chunk cache.
#[derive(Debug)]
pub struct MarkdownDoc {
    scheme: ColorScheme,
    source: String,
    chunks: Vec<CachedChunk>,
    blocks: Vec<Arc<Block>>,
    stats: ParseStats,
}

impl Default for MarkdownDoc {
    fn default() -> Self { Self::new() }
}

impl MarkdownDoc {
    pub fn new() -> Self { Self::with_scheme(ColorScheme::Dark) }

    pub fn with_scheme(scheme: ColorScheme) -> Self {
        Self { scheme, source: String::new(), chunks: Vec::new(), blocks: Vec::new(), stats: ParseStats::default() }
    }

    pub fn source(&self) -> &str { &self.source }
    pub fn scheme(&self) -> ColorScheme { self.scheme }
    pub fn blocks(&self) -> &[Arc<Block>] { &self.blocks }
    pub fn stats(&self) -> ParseStats { self.stats }

    pub fn visuals(&self) -> Vec<VisualDirective> {
        self.blocks
            .iter()
            .filter_map(|b| match b.as_ref() {
                Block::Visual(v) => Some(v.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn set_source(&mut self, source: &str) -> bool {
        if source == self.source {
            self.stats.last_parsed_chunks = 0;
            self.stats.last_reused_chunks = self.chunks.len();
            self.stats.last_highlighted_blocks = 0;
            return false;
        }
        self.reconcile(source, false);
        true
    }

    pub fn set_scheme(&mut self, scheme: ColorScheme) -> bool {
        if scheme == self.scheme { return false; }
        self.scheme = scheme;
        if self.source.is_empty() { return false; }
        let source = std::mem::take(&mut self.source);
        self.reconcile(&source, true);
        true
    }

    fn reconcile(&mut self, source: &str, force_reparse: bool) {
        let new_chunks = split_chunks(source);
        let common = if force_reparse {
            0
        } else {
            self.chunks.iter().zip(&new_chunks).take_while(|(a, b)| a.source == **b).count()
        };
        let scheme = self.scheme;
        let mut chunks: Vec<CachedChunk> = std::mem::take(&mut self.chunks).into_iter().take(common).collect();
        let (mut parsed, mut highlighted) = (0usize, 0usize);
        for chunk in new_chunks.into_iter().skip(common) {
            let (blocks, hl) = parse_chunk(&chunk, scheme);
            parsed += 1;
            highlighted += hl;
            chunks.push(CachedChunk { source: chunk, blocks });
        }
        self.chunks = chunks;
        self.source = source.to_string();

        let mut visual_count = 0usize;
        self.blocks = self
            .chunks
            .iter()
            .flat_map(|c| c.blocks.iter().cloned())
            .map(|block| cap_visual_block(block, &mut visual_count))
            .collect();

        self.stats.parsed_chunks += parsed;
        self.stats.reused_chunks += common;
        self.stats.highlighted_blocks += highlighted;
        self.stats.total_blocks = self.blocks.len();
        self.stats.last_parsed_chunks = parsed;
        self.stats.last_reused_chunks = common;
        self.stats.last_highlighted_blocks = highlighted;
    }
}

/// Coalesces frequent markdown repaint requests to a minimum interval.
#[derive(Debug, Clone)]
pub struct RepaintThrottle {
    interval: Duration,
    last: Option<Instant>,
}

impl RepaintThrottle {
    pub fn new(interval: Duration) -> Self { Self { interval, last: None } }

    pub fn should_update(&mut self, now: Instant) -> bool {
        if self.last.is_none_or(|prev| now.saturating_duration_since(prev) >= self.interval) {
            self.last = Some(now);
            true
        } else {
            false
        }
    }

    pub fn reset(&mut self) { self.last = None; }
}

fn split_chunks(source: &str) -> Vec<String> {
    let (mut chunks, mut current, mut fence) = (Vec::new(), Vec::new(), None::<(char, usize)>);
    for line in source.split('\n') {
        let trimmed = line.trim_start();
        if let Some((ch, len)) = fence {
            current.push(line);
            if is_fence_close(trimmed, ch, len) { fence = None; }
            continue;
        }
        if line.trim().is_empty() {
            if !current.is_empty() {
                chunks.push(current.join("\n"));
                current.clear();
            }
            continue;
        }
        if let Some(open) = fence_open(trimmed) { fence = Some(open); }
        current.push(line);
    }
    if !current.is_empty() { chunks.push(current.join("\n")); }
    chunks
}

fn fence_open(trimmed: &str) -> Option<(char, usize)> {
    let ch = trimmed.chars().next().filter(|&c| c == '`' || c == '~')?;
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    (count >= 3 && !(ch == '`' && trimmed[count..].contains('`'))).then_some((ch, count))
}

fn is_fence_close(trimmed: &str, ch: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    count >= min_len && trimmed[count..].chars().all(|c| matches!(c, ' ' | '\t' | '\r'))
}

fn parse_chunk(source: &str, scheme: ColorScheme) -> (Vec<Arc<Block>>, usize) {
    let mut b = Builder::default();
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_GFM;
    let (mut code_lang, mut code_text) = (None::<Option<String>>, String::new());
    let (mut in_html, mut html_text) = (false, String::new());

    for event in Parser::new_ext(source, opts) {
        if let Some(lang_slot) = code_lang.as_mut() {
            match event {
                Event::Text(t) => code_text.push_str(&t),
                Event::End(TagEnd::CodeBlock) => {
                    let lang = lang_slot.take();
                    let code = std::mem::take(&mut code_text);
                    code_lang = None;
                    let cb = highlight_code(lang.as_deref(), &code, scheme);
                    b.highlighted += usize::from(cb.highlighted);
                    b.push_block(Block::Code(cb));
                }
                _ => {}
            }
            continue;
        }
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                b.flush_inlines();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info.split_whitespace().next().filter(|s| !s.is_empty()).map(str::to_string),
                    CodeBlockKind::Indented => None,
                };
                code_lang = Some(lang);
                code_text.clear();
            }
            Event::Start(Tag::HtmlBlock) => { in_html = true; html_text.clear(); }
            Event::End(TagEnd::HtmlBlock) => {
                in_html = false;
                let raw = std::mem::take(&mut html_text);
                if !raw.trim().is_empty() { b.push_block(Block::RawHtml(raw)); }
            }
            Event::Html(h) | Event::InlineHtml(h) if in_html => html_text.push_str(&h),
            Event::Start(Tag::Paragraph) => b.inlines.clear(),
            Event::End(TagEnd::Paragraph) => b.flush_inlines(),
            Event::Start(Tag::Heading { level, .. }) => { b.heading = Some(heading_level(level)); b.inlines.clear(); }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(level) = b.heading.take() {
                    let inlines = std::mem::take(&mut b.inlines);
                    b.push_block(Block::Heading { level, inlines });
                }
            }
            Event::Start(Tag::BlockQuote(_)) => { b.flush_inlines(); b.containers.push(ContainerFrame::BlockQuote(Vec::new())); }
            Event::End(TagEnd::BlockQuote(_)) => {
                if let Some(ContainerFrame::BlockQuote(blocks)) = b.containers.pop() {
                    b.push_block(Block::BlockQuote { blocks });
                }
            }
            Event::Start(Tag::List(start)) => {
                b.flush_inlines();
                b.containers.push(ContainerFrame::List(ListFrame {
                    ordered: start.is_some(), start: start.unwrap_or(1), items: Vec::new(), current: Vec::new(),
                }));
            }
            Event::End(TagEnd::List(_)) => {
                if let Some(ContainerFrame::List(mut list)) = b.containers.pop() {
                    if !list.current.is_empty() { list.items.push(list.current); }
                    b.push_block(Block::List { ordered: list.ordered, start: list.start, items: list.items });
                }
            }
            Event::Start(Tag::Item) => {
                if let Some(ContainerFrame::List(l)) = b.containers.last_mut() { l.current.clear(); }
            }
            Event::End(TagEnd::Item) => {
                b.flush_inlines();
                if let Some(ContainerFrame::List(l)) = b.containers.last_mut() {
                    let item = std::mem::take(&mut l.current);
                    l.items.push(item);
                }
            }
            Event::Start(Tag::Table(aligns)) => {
                b.flush_inlines();
                b.containers.push(ContainerFrame::Table(TableFrame {
                    alignments: aligns.into_iter().map(alignment).collect(),
                    ..TableFrame::default()
                }));
            }
            Event::End(TagEnd::Table) => {
                if let Some(ContainerFrame::Table(t)) = b.containers.pop() {
                    b.push_block(Block::Table { alignments: t.alignments, headers: t.headers, rows: t.rows });
                }
            }
            Event::Start(Tag::TableHead) => {
                if let Some(t) = b.table_mut() { t.in_head = true; t.current_row.clear(); }
            }
            Event::End(TagEnd::TableHead) => {
                if let Some(t) = b.table_mut() { t.headers = std::mem::take(&mut t.current_row); t.in_head = false; }
            }
            Event::Start(Tag::TableRow) => { if let Some(t) = b.table_mut() { t.current_row.clear(); } }
            Event::End(TagEnd::TableRow) => {
                if let Some(t) = b.table_mut() {
                    let row = std::mem::take(&mut t.current_row);
                    if t.in_head { t.headers = row; } else { t.rows.push(row); }
                }
            }
            Event::Start(Tag::TableCell) => { if let Some(t) = b.table_mut() { t.current_cell.clear(); } }
            Event::End(TagEnd::TableCell) => {
                if let Some(t) = b.table_mut() {
                    let cell = std::mem::take(&mut t.current_cell);
                    t.current_row.push(cell);
                }
            }
            Event::Start(Tag::Emphasis) => b.push_frame(InlineFrameKind::Emphasis),
            Event::Start(Tag::Strong) => b.push_frame(InlineFrameKind::Strong),
            Event::Start(Tag::Strikethrough) => b.push_frame(InlineFrameKind::Strikethrough),
            Event::Start(Tag::Link { dest_url, .. }) => b.push_frame(InlineFrameKind::Link(dest_url.to_string())),
            Event::Start(Tag::Image { dest_url, .. }) => b.push_frame(InlineFrameKind::Image(dest_url.to_string())),
            Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link | TagEnd::Image) => {
                b.pop_frame();
            }
            Event::Text(t) if !t.is_empty() => b.push_inline(Inline::Text(t.to_string())),
            Event::Code(c) => b.push_inline(Inline::Code(c.to_string())),
            Event::Html(h) | Event::InlineHtml(h) => b.push_inline(Inline::Html(h.to_string())),
            Event::SoftBreak => b.push_inline(Inline::SoftBreak),
            Event::HardBreak => b.push_inline(Inline::HardBreak),
            Event::Rule => { b.flush_inlines(); b.push_block(Block::Rule); }
            Event::TaskListMarker(checked) => b.push_inline(Inline::Text(if checked { "[x] " } else { "[ ] " }.into())),
            Event::InlineMath(t) | Event::DisplayMath(t) => b.push_inline(Inline::Text(t.to_string())),
            Event::FootnoteReference(l) => b.push_inline(Inline::Text(format!("[{l}]"))),
            _ => {}
        }
    }
    b.flush_inlines();
    let hl = b.highlighted;
    (b.blocks.into_iter().map(Arc::new).collect(), hl)
}

enum InlineFrameKind { Emphasis, Strong, Strikethrough, Link(String), Image(String) }
struct InlineFrame { kind: InlineFrameKind, inlines: Vec<Inline> }
struct ListFrame { ordered: bool, start: u64, items: Vec<Vec<Block>>, current: Vec<Block> }

#[derive(Default)]
struct TableFrame {
    alignments: Vec<Alignment>,
    headers: Vec<Vec<Inline>>,
    rows: Vec<Vec<Vec<Inline>>>,
    current_row: Vec<Vec<Inline>>,
    current_cell: Vec<Inline>,
    in_head: bool,
}

enum ContainerFrame { BlockQuote(Vec<Block>), List(ListFrame), Table(TableFrame) }

#[derive(Default)]
struct Builder {
    blocks: Vec<Block>,
    containers: Vec<ContainerFrame>,
    inlines: Vec<Inline>,
    inline_frames: Vec<InlineFrame>,
    heading: Option<u8>,
    highlighted: usize,
}

impl Builder {
    fn push_block(&mut self, block: Block) {
        for frame in self.containers.iter_mut().rev() {
            match frame {
                ContainerFrame::BlockQuote(blocks) => { blocks.push(block); return; }
                ContainerFrame::List(list) => { list.current.push(block); return; }
                ContainerFrame::Table(_) => continue,
            }
        }
        self.blocks.push(block);
    }

    fn flush_inlines(&mut self) {
        while !self.inline_frames.is_empty() { self.pop_frame(); }
        let inlines = std::mem::take(&mut self.inlines);
        if inlines.is_empty() { return; }
        let block = visual_from_inlines(&inlines)
            .map(Block::Visual)
            .unwrap_or(Block::Paragraph { inlines });
        self.push_block(block);
    }

    fn push_frame(&mut self, kind: InlineFrameKind) {
        self.inline_frames.push(InlineFrame { kind, inlines: Vec::new() });
    }

    fn pop_frame(&mut self) {
        let Some(frame) = self.inline_frames.pop() else { return };
        let wrapped = match frame.kind {
            InlineFrameKind::Emphasis => Inline::Emphasis(frame.inlines),
            InlineFrameKind::Strong => Inline::Strong(frame.inlines),
            InlineFrameKind::Strikethrough => Inline::Strikethrough(frame.inlines),
            InlineFrameKind::Link(href) => Inline::Link { text: frame.inlines, href },
            InlineFrameKind::Image(src) => {
                let alt = frame.inlines.iter().map(Inline::plain_text).collect::<String>();
                Inline::Image { alt, src }
            }
        };
        self.push_inline(wrapped);
    }

    fn push_inline(&mut self, inline: Inline) {
        if let Some(frame) = self.inline_frames.last_mut() {
            frame.inlines.push(inline);
        } else if let Some(table) = self.table_mut() {
            table.current_cell.push(inline);
        } else {
            self.inlines.push(inline);
        }
    }

    fn table_mut(&mut self) -> Option<&mut TableFrame> {
        match self.containers.last_mut() {
            Some(ContainerFrame::Table(t)) => Some(t),
            _ => None,
        }
    }
}

fn visual_from_inlines(inlines: &[Inline]) -> Option<VisualDirective> {
    if inlines.iter().any(|i| !matches!(i, Inline::Text(_) | Inline::SoftBreak | Inline::Html(_))) {
        return None;
    }
    let text: String = inlines.iter().map(Inline::plain_text).collect();
    let trimmed = text.trim();
    (!trimmed.contains('\n')).then(|| parse_visual_directive_line(trimmed)).flatten()
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1, HeadingLevel::H2 => 2, HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4, HeadingLevel::H5 => 5, HeadingLevel::H6 => 6,
    }
}

fn alignment(a: CmarkAlignment) -> Alignment {
    match a {
        CmarkAlignment::None => Alignment::None, CmarkAlignment::Left => Alignment::Left,
        CmarkAlignment::Center => Alignment::Center, CmarkAlignment::Right => Alignment::Right,
    }
}

fn cap_visual_block(block: Arc<Block>, count: &mut usize) -> Arc<Block> {
    if let Block::Visual(v) = block.as_ref() {
        *count += 1;
        if *count > MAX_VISUALS_PER_MESSAGE {
            return Arc::new(Block::Paragraph { inlines: vec![Inline::Text(v.raw.clone())] });
        }
    }
    block
}

fn code_theme(theme_set: &ThemeSet, scheme: ColorScheme) -> &Theme {
    let key = match scheme {
        ColorScheme::Dark => "base16-ocean.dark",
        ColorScheme::Light => "base16-ocean.light",
    };
    theme_set
        .themes
        .get(key)
        .or_else(|| theme_set.themes.get("base16-ocean.dark"))
        .or_else(|| theme_set.themes.values().next())
        .unwrap_or(&FALLBACK_THEME)
}

fn resolve_syntax(lang: &str) -> Option<&'static SyntaxReference> {
    let syntaxes = &*SYNTAXES;
    let lower = lang.trim().to_ascii_lowercase();
    if lower.is_empty() { return None; }
    if let Some(s) = syntaxes.find_syntax_by_token(&lower).or_else(|| syntaxes.find_syntax_by_extension(&lower)) {
        return Some(s);
    }
    let alias = match lower.as_str() {
        "sh" | "shell" | "zsh" => "bash",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "ts" | "tsx" => "typescript",
        "py" => "python",
        "yml" | "yaml" => "yaml",
        "md" => "markdown",
        "rb" => "ruby",
        "rs" => "rust",
        "ps1" | "pwsh" => "powershell",
        "c++" | "cc" | "hpp" => "cpp",
        "c#" | "cs" => "csharp",
        _ => return None,
    };
    syntaxes.find_syntax_by_token(alias).or_else(|| syntaxes.find_syntax_by_extension(alias))
}

/// Highlight one code block with syntect; unknown languages degrade to plain spans.
pub fn highlight_code(lang: Option<&str>, code: &str, scheme: ColorScheme) -> CodeBlock {
    let lang_clean = lang
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.split_whitespace().next().unwrap_or(s).to_string());
    let mut lines = Vec::new();
    let mut highlighted = false;

    if let Some(syntax) = lang_clean.as_deref().and_then(resolve_syntax) {
        let mut hl = HighlightLines::new(syntax, code_theme(&THEMES, scheme));
        for line in LinesWithEndings::from(code) {
            match hl.highlight_line(line, &SYNTAXES) {
                Ok(ranges) => { highlighted = true; lines.push(code_line_from_ranges(ranges)); }
                Err(_) => lines.push(plain_code_line(line)),
            }
        }
    } else {
        lines.extend(LinesWithEndings::from(code).map(plain_code_line));
    }
    CodeBlock { lang: lang_clean, code: code.to_string(), lines, highlighted }
}

fn plain_code_line(line: &str) -> CodeLine {
    let text = line.trim_end_matches(['\r', '\n']);
    if text.is_empty() {
        CodeLine::default()
    } else {
        CodeLine { spans: vec![CodeSpan { text: text.to_string(), color: None }] }
    }
}

fn code_line_from_ranges(ranges: Vec<(Style, &str)>) -> CodeLine {
    let mut spans: Vec<CodeSpan> = Vec::new();
    for (style, text) in ranges {
        let text = text.trim_end_matches(['\r', '\n']);
        if text.is_empty() { continue; }
        let color = Some(Rgb::new(style.foreground.r, style.foreground.g, style.foreground.b));
        if let Some(last) = spans.last_mut().filter(|s| s.color == color) {
            last.text.push_str(text);
        } else {
            spans.push(CodeSpan { text: text.to_string(), color });
        }
    }
    CodeLine { spans }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(source: &str) -> Vec<Block> {
        let mut doc = MarkdownDoc::new();
        doc.set_source(source);
        doc.blocks().iter().map(|b| (**b).clone()).collect()
    }

    #[test]
    fn parses_heading_levels_and_inline_styles() {
        let blocks = parse("# Title\n\nSome **bold** *em* ~~gone~~ `code` [link](https://example.com)");
        assert_eq!(
            blocks[0],
            Block::Heading {
                level: 1,
                inlines: vec![Inline::Text("Title".into())]
            }
        );
        let Block::Paragraph { inlines } = &blocks[1] else {
            panic!("expected paragraph");
        };
        assert!(inlines.iter().any(|i| matches!(i, Inline::Strong(_))));
        assert!(inlines.iter().any(|i| matches!(i, Inline::Emphasis(_))));
        assert!(inlines.iter().any(|i| matches!(i, Inline::Strikethrough(_))));
        assert!(inlines.iter().any(|i| matches!(i, Inline::Code(c) if c == "code")));
        assert!(inlines.iter().any(|i| matches!(i, Inline::Link { href, .. } if href == "https://example.com")));
    }

    #[test]
    fn parses_unordered_and_ordered_lists() {
        let blocks = parse("- one\n- two\n\n3. three\n4. four");
        let Block::List { ordered, start, items } = &blocks[0] else {
            panic!("expected list");
        };
        assert!(!ordered);
        assert_eq!(*start, 1);
        assert_eq!(items.len(), 2);
        let Block::List { ordered, start, items } = &blocks[1] else {
            panic!("expected ordered list, got {:?}", blocks);
        };
        assert!(ordered);
        assert_eq!(*start, 3);
        assert_eq!(items.len(), 2);
        assert_eq!(blocks[1].plain_text(), "three\nfour");
    }

    #[test]
    fn parses_blockquotes_and_nested_blocks() {
        let blocks = parse("> quoted **text**\n>\n> second paragraph");
        let Block::BlockQuote { blocks: inner } = &blocks[0] else {
            panic!("expected blockquote");
        };
        assert_eq!(inner.len(), 2);
        assert!(matches!(inner[0], Block::Paragraph { .. }));
    }

    #[test]
    fn parses_fenced_code_with_language_and_highlighting() {
        let blocks = parse("```rust\nfn main() {\n    let x = 1;\n}\n```");
        let Block::Code(code) = &blocks[0] else {
            panic!("expected code block");
        };
        assert_eq!(code.lang.as_deref(), Some("rust"));
        assert!(code.highlighted, "rust should be a default syntect syntax");
        assert_eq!(code.lines.len(), 3);
        assert_eq!(code.lines[1].text(), "    let x = 1;");
        let distinct: std::collections::HashSet<_> = code
            .lines
            .iter()
            .flat_map(|line| line.spans.iter().filter_map(|span| span.color))
            .collect();
        assert!(distinct.len() > 1, "syntect should produce multiple token colours");
    }

    #[test]
    fn unknown_language_degrades_to_plain_code() {
        let blocks = parse("```nonsense-lang\nhello <world>\n```");
        let Block::Code(code) = &blocks[0] else {
            panic!("expected code block");
        };
        assert!(!code.highlighted);
        assert_eq!(code.lines.len(), 1);
        assert_eq!(code.lines[0].text(), "hello <world>");
        assert_eq!(code.lines[0].spans[0].color, None);
    }

    #[test]
    fn dark_and_light_schemes_highlight_differently() {
        let dark = highlight_code(Some("rust"), "fn main() {}", ColorScheme::Dark);
        let light = highlight_code(Some("rust"), "fn main() {}", ColorScheme::Light);
        assert!(dark.highlighted && light.highlighted);
        let dark_colors: Vec<_> = dark
            .lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.color))
            .collect();
        let light_colors: Vec<_> = light
            .lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.color))
            .collect();
        assert_ne!(dark_colors, light_colors);
    }

    #[test]
    fn raw_html_blocks_and_inline_html_stay_literal_text() {
        let blocks = parse("<script>alert(1)</script>\n\nhello <b>world</b>");
        assert!(matches!(&blocks[0], Block::RawHtml(html) if html.contains("<script>")));
        let Block::Paragraph { inlines } = &blocks[1] else {
            panic!("expected paragraph");
        };
        assert!(inlines
            .iter()
            .any(|inline| matches!(inline, Inline::Html(html) if html == "<b>")));
        assert_eq!(blocks[0].plain_text(), "<script>alert(1)</script>");
        assert_eq!(blocks[1].plain_text(), "hello <b>world</b>");
    }

    #[test]
    fn parses_tables_with_alignments() {
        let blocks = parse("| A | B |\n|:--|--:|\n| 1 | 2 |\n| 3 | 4 |");
        let Block::Table {
            alignments,
            headers,
            rows,
        } = &blocks[0]
        else {
            panic!("expected table, got {:?}", blocks);
        };
        assert_eq!(alignments, &vec![Alignment::Left, Alignment::Right]);
        assert_eq!(headers.len(), 2);
        assert_eq!(rows.len(), 2);
        assert_eq!(blocks[0].plain_text(), "A | B\n1 | 2\n3 | 4\n");
    }

    #[test]
    fn horizontal_rule_and_task_list_marker() {
        let blocks = parse("---\n\n- [x] done\n- [ ] todo");
        assert_eq!(blocks[0], Block::Rule);
        let Block::List { items, .. } = &blocks[1] else {
            panic!("expected list, got {:?}", blocks);
        };
        assert!(blocks[1].plain_text().contains("[x] done"), "plain={:?}", blocks[1].plain_text());
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn soft_and_hard_breaks_and_inline_code_plain_text() {
        let blocks = parse("a\nb\n\nc  \nd");
        let Block::Paragraph { inlines } = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert!(inlines.iter().any(|i| matches!(i, Inline::SoftBreak)));
        let Block::Paragraph { inlines } = &blocks[1] else {
            panic!("expected second paragraph");
        };
        assert!(inlines.iter().any(|i| matches!(i, Inline::HardBreak)));
        assert_eq!(blocks[0].plain_text(), "a b");
    }

    #[test]
    fn visual_directive_paragraph_becomes_visual_block() {
        let blocks = parse("intro\n\n::visual{file=\"chart.html\" title=\"Latency\"}");
        assert_eq!(blocks.len(), 2);
        let Block::Visual(visual) = &blocks[1] else {
            panic!("expected visual block, got {:?}", blocks[1]);
        };
        assert_eq!(visual.file, "chart.html");
        assert_eq!(visual.title, "Latency");
        let mut doc = MarkdownDoc::new();
        doc.set_source("::visual{file=\"chart.html\"}");
        assert_eq!(doc.visuals().len(), 1);
    }

    #[test]
    fn invalid_visual_directive_remains_a_paragraph() {
        let blocks = parse("::visual{file=\"../evil.html\"}");
        assert!(matches!(&blocks[0], Block::Paragraph { .. }));
    }

    #[test]
    fn visual_directives_are_capped_per_message() {
        let mut source = String::new();
        for index in 0..10 {
            source.push_str(&format!("::visual{{file=\"v{index}.html\"}}\n\n"));
        }
        let doc = {
            let mut doc = MarkdownDoc::new();
            doc.set_source(&source);
            doc
        };
        assert_eq!(doc.visuals().len(), MAX_VISUALS_PER_MESSAGE);
        let last = doc.blocks().last().unwrap();
        assert!(matches!(last.as_ref(), Block::Paragraph { .. }));
    }

    #[test]
    fn streaming_delta_reuses_complete_chunks_and_highlighting() {
        let mut doc = MarkdownDoc::new();
        doc.set_source("para one\n\n```rust\nfn a() {}\n```\n\nfirst");
        assert_eq!(doc.stats().last_parsed_chunks, 3);
        assert_eq!(doc.stats().highlighted_blocks, 1);
        assert_eq!(doc.blocks().len(), 3);

        // Appending to the last paragraph must only reparse that chunk.
        let before_highlighted = doc.stats().highlighted_blocks;
        doc.set_source("para one\n\n```rust\nfn a() {}\n```\n\nfirst and more");
        let stats = doc.stats();
        assert_eq!(stats.last_parsed_chunks, 1);
        assert_eq!(stats.last_reused_chunks, 2);
        assert_eq!(stats.highlighted_blocks, before_highlighted);
        assert_eq!(stats.last_highlighted_blocks, 0);
        assert_eq!(doc.blocks().len(), 3);
        let Block::Paragraph { inlines } = doc.blocks()[2].as_ref() else {
            panic!("expected paragraph");
        };
        assert_eq!(inlines[0].plain_text(), "first and more");
    }

    #[test]
    fn streaming_inside_code_block_reuses_earlier_blocks() {
        let mut doc = MarkdownDoc::new();
        doc.set_source("intro\n\n```python\ndef a():\n    return 1\n```");
        let highlight_count = doc.stats().highlighted_blocks;
        assert_eq!(highlight_count, 1);

        doc.set_source("intro\n\n```python\ndef a():\n    return 1\n    # more\n```");
        let stats = doc.stats();
        assert_eq!(stats.last_reused_chunks, 1);
        assert_eq!(stats.last_parsed_chunks, 1);
        // Only the open code chunk re-highlights; the intro is untouched.
        assert_eq!(stats.highlighted_blocks, highlight_count + 1);
        let Block::Code(code) = doc.blocks()[1].as_ref() else {
            panic!("expected code block");
        };
        assert_eq!(code.lines.len(), 3);
    }

    #[test]
    fn blank_lines_inside_fences_do_not_split_chunks() {
        let mut doc = MarkdownDoc::new();
        doc.set_source("```rust\nfn a() {}\n\nfn b() {}\n```");
        assert_eq!(doc.stats().last_parsed_chunks, 1);
        let Block::Code(code) = doc.blocks()[0].as_ref() else {
            panic!("expected single code block");
        };
        assert_eq!(code.lines.len(), 3);
        assert_eq!(code.lines[1].text(), "");
    }

    #[test]
    fn unchanged_source_is_a_noop() {
        let mut doc = MarkdownDoc::new();
        doc.set_source("hello");
        assert!(!doc.set_source("hello"));
        let stats = doc.stats();
        assert_eq!(stats.last_parsed_chunks, 0);
        assert_eq!(stats.last_reused_chunks, doc.chunks.len());
        assert_eq!(stats.highlighted_blocks, 0);
    }

    #[test]
    fn empty_document_has_no_blocks() {
        let doc = MarkdownDoc::new();
        assert!(doc.blocks().is_empty());
        assert_eq!(doc.source(), "");
        assert!(doc.visuals().is_empty());
    }

    #[test]
    fn scheme_change_rehighlights_existing_code() {
        let mut doc = MarkdownDoc::new();
        doc.set_source("```rust\nfn a() {}\n```");
        let dark = format!("{:?}", doc.blocks()[0]);
        assert!(doc.set_scheme(ColorScheme::Light));
        let light = format!("{:?}", doc.blocks()[0]);
        assert_ne!(dark, light);
        assert!(!doc.set_scheme(ColorScheme::Light));
    }

    #[test]
    fn throttle_coalesces_updates() {
        let mut throttle = RepaintThrottle::new(Duration::from_millis(50));
        let start = Instant::now();
        assert!(throttle.should_update(start));
        assert!(!throttle.should_update(start + Duration::from_millis(10)));
        assert!(!throttle.should_update(start + Duration::from_millis(49)));
        assert!(throttle.should_update(start + Duration::from_millis(50)));
        throttle.reset();
        assert!(throttle.should_update(start + Duration::from_millis(51)));
    }

    #[test]
    fn images_and_links_flatten_to_alt_text() {
        let blocks = parse("![diagram](shot.png) and [docs](https://x.y)");
        assert_eq!(blocks[0].plain_text(), "diagram and docs");
        let Block::Paragraph { inlines } = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert!(inlines
            .iter()
            .any(|inline| matches!(inline, Inline::Image { alt, src } if alt == "diagram" && src == "shot.png")));
    }
}
