//! Renderer turning parsed [`Block`]s into GPUI elements using `mt-gpui-ui`.

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, px, relative, AnyElement, App, ElementId, FontStyle, FontWeight, HighlightStyle, Hsla,
    SharedString, StrikethroughStyle, StyledText, UnderlineStyle, Window,
};
use gpui_component::{Icon, IconName, Sizable};
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY, UI_FONT_FAMILY};
use mt_gpui_ui::{h_stack, v_stack, Card, EllipsisLine, Hairline, Tone};

use crate::markdown::{Alignment, Block, CodeBlock, Inline, Rgb};
use super::chrome::ICON_SM;
use crate::view::visual::VisualDirective;

type OpenVisualFn = Rc<dyn Fn(&VisualDirective, &mut Window, &mut App)>;
type OpenLinkFn = Rc<dyn Fn(&str, &mut Window, &mut App)>;
type CopyFn = Rc<dyn Fn(&str, &mut Window, &mut App)>;
pub type CopyCallback = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// Rendering options for a transcript message's markdown.
#[derive(Clone)]
pub struct MarkdownOptions {
    pub code_wrap: bool,
    pub show_visual_source: bool,
    pub on_copy: Option<CopyFn>,
}

impl Default for MarkdownOptions {
    fn default() -> Self {
        Self { code_wrap: true, show_visual_source: false, on_copy: None }
    }
}

struct RenderCtx {
    theme: GraphiteTheme,
    id_base: String,
    on_open_visual: OpenVisualFn,
    on_open_link: OpenLinkFn,
    on_copy: Option<CopyFn>,
    code_wrap: bool,
    show_visual_source: bool,
    next_id: usize,
}

impl RenderCtx {
    fn new(
        theme: GraphiteTheme,
        id_base: &str,
        on_open_visual: OpenVisualFn,
        on_open_link: OpenLinkFn,
        options: MarkdownOptions,
    ) -> Self {
        Self {
            theme,
            id_base: id_base.to_string(),
            on_open_visual,
            on_open_link,
            on_copy: options.on_copy,
            code_wrap: options.code_wrap,
            show_visual_source: options.show_visual_source,
            next_id: 0,
        }
    }

    fn id(&mut self, tag: &str) -> ElementId {
        self.next_id += 1;
        ElementId::Name(format!("{}-{tag}-{}", self.id_base, self.next_id).into())
    }
}

fn hsl(color: mt_gpui_theme::Color) -> Hsla { color.to_hsla() }
fn rgb_hsla(rgb: Rgb) -> Hsla { rgb.to_hsla().to_hsla() }

#[derive(Debug, Clone, Copy, Default)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: bool,
    muted: bool,
}

#[derive(Default)]
struct BuiltInline {
    text: String,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    mono_ranges: Vec<(Range<usize>, SharedString)>,
    links: Vec<(Range<usize>, String)>,
}

impl BuiltInline {
    fn push(&mut self, text: &str, style: InlineStyle, theme: &GraphiteTheme) {
        if text.is_empty() { return; }
        let start = self.text.len();
        self.text.push_str(text);
        let end = self.text.len();
        let mut hl = HighlightStyle::default();
        if style.bold { hl.font_weight = Some(FontWeight::BOLD); }
        if style.italic { hl.font_style = Some(FontStyle::Italic); }
        if style.strike {
            hl.strikethrough = Some(StrikethroughStyle { thickness: px(1.0), color: Some(hsl(theme.fg_faint)) });
        }
        if style.code {
            hl.background_color = Some(hsl(theme.row_solid));
            hl.color = Some(hsl(theme.fg));
            self.mono_ranges.push((start..end, SharedString::from(MONO_FONT_FAMILY)));
        }
        if style.link {
            hl.color = Some(hsl(theme.accent));
            hl.underline = Some(UnderlineStyle { thickness: px(1.0), color: Some(hsl(theme.accent)), wavy: false });
        }
        if style.muted { hl.color = Some(hsl(theme.fg_faint)); }
        if hl != HighlightStyle::default() {
            self.highlights.push((start..end, hl));
        }
    }
}

fn build_inline(inlines: &[Inline], style: InlineStyle, theme: &GraphiteTheme, out: &mut BuiltInline) {
    for inline in inlines {
        match inline {
            Inline::Text(t) | Inline::Html(t) => out.push(t, style, theme),
            Inline::Code(c) => out.push(c, InlineStyle { code: true, ..style }, theme),
            Inline::Emphasis(ch) => build_inline(ch, InlineStyle { italic: true, ..style }, theme, out),
            Inline::Strong(ch) => build_inline(ch, InlineStyle { bold: true, ..style }, theme, out),
            Inline::Strikethrough(ch) => build_inline(ch, InlineStyle { strike: true, ..style }, theme, out),
            Inline::Link { text, href } => {
                let start = out.text.len();
                build_inline(text, InlineStyle { link: true, ..style }, theme, out);
                let end = out.text.len();
                if end > start && !href.is_empty() { out.links.push((start..end, href.clone())); }
            }
            Inline::Image { alt, .. } => {
                out.push(if alt.is_empty() { "[image]" } else { alt }, InlineStyle { muted: true, ..style }, theme);
            }
            Inline::SoftBreak | Inline::HardBreak => out.push("\n", style, theme),
        }
    }
}

/// Build one inline text run (paragraph, heading, table cell...).
pub fn render_inline(inlines: &[Inline], theme: &GraphiteTheme, size: f32, color: Hsla) -> AnyElement {
    let mut built = BuiltInline::default();
    build_inline(inlines, InlineStyle::default(), theme, &mut built);
    styled_run(built.text, built.highlights, built.mono_ranges, size, color, None)
}

fn styled_run(
    text: String,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    mono_ranges: Vec<(Range<usize>, SharedString)>,
    size: f32,
    color: Hsla,
    weight: Option<FontWeight>,
) -> AnyElement {
    if text.is_empty() { return div().into_any_element(); }
    let mut run = StyledText::new(SharedString::from(text)).with_highlights(highlights);
    if !mono_ranges.is_empty() { run = run.with_font_family_overrides(mono_ranges); }
    let mut container = div().min_w_0().text_size(px(size)).line_height(relative(1.45)).text_color(color).child(run);
    if let Some(w) = weight { container = container.font_weight(w); }
    container.into_any_element()
}

fn slice_ranges<T: Clone>(items: &[(Range<usize>, T)], start: usize, end: usize) -> Vec<(Range<usize>, T)> {
    items
        .iter()
        .filter_map(|(r, v)| {
            let (from, to) = (r.start.max(start), r.end.min(end));
            (from < to).then(|| (from - start..to - start, v.clone()))
        })
        .collect()
}

fn render_inlines_with_ctx(
    inlines: &[Inline],
    ctx: &mut RenderCtx,
    size: f32,
    color: Hsla,
    weight: Option<FontWeight>,
) -> AnyElement {
    let mut built = BuiltInline::default();
    build_inline(inlines, InlineStyle::default(), &ctx.theme, &mut built);
    if built.text.is_empty() { return div().into_any_element(); }
    if built.links.is_empty() {
        return styled_run(built.text, built.highlights, built.mono_ranges, size, color, weight);
    }
    let BuiltInline { text, highlights, mono_ranges, mut links } = built;
    links.sort_by_key(|(r, _)| r.start);
    let make_seg = |a: usize, b: usize| {
        styled_run(
            text[a..b].to_string(),
            slice_ranges(&highlights, a, b),
            slice_ranges(&mono_ranges, a, b),
            size,
            color,
            weight,
        )
    };
    let mut row = h_stack(0.).flex_wrap().min_w_0();
    let mut cursor = 0usize;
    for (range, href) in links {
        let start = range.start.max(cursor).min(text.len());
        let end = range.end.max(start).min(text.len());
        if start > cursor { row = row.child(make_seg(cursor, start)); }
        if end > start {
            let (id, cb) = (ctx.id("link"), ctx.on_open_link.clone());
            row = row.child(
                div()
                    .id(id).cursor_pointer().min_w_0()
                    .on_click(move |_, window, cx| cb(&href, window, cx))
                    .child(make_seg(start, end)),
            );
        }
        cursor = end.max(cursor);
    }
    if cursor < text.len() { row = row.child(make_seg(cursor, text.len())); }
    row.into_any_element()
}

/// Render parsed markdown blocks.
pub fn render_blocks<F>(
    blocks: &[Arc<Block>],
    theme: &GraphiteTheme,
    id_base: &str,
    on_open_visual: Rc<F>,
) -> AnyElement
where
    F: Fn(&VisualDirective, &mut Window, &mut App) + 'static,
{
    render_blocks_with_links(blocks, theme, id_base, on_open_visual, Rc::new(|_: &str, _: &mut Window, _: &mut App| {}))
}

/// Like [`render_blocks`], but markdown links invoke `on_open_link`.
pub fn render_blocks_with_links<F, L>(
    blocks: &[Arc<Block>],
    theme: &GraphiteTheme,
    id_base: &str,
    on_open_visual: Rc<F>,
    on_open_link: Rc<L>,
) -> AnyElement
where
    F: Fn(&VisualDirective, &mut Window, &mut App) + 'static,
    L: Fn(&str, &mut Window, &mut App) + 'static,
{
    render_blocks_with_options(blocks, theme, id_base, on_open_visual, on_open_link, MarkdownOptions::default())
}

/// Like [`render_blocks_with_links`], plus copy code, code wrapping and HTML source view.
pub fn render_blocks_with_options<F, L>(
    blocks: &[Arc<Block>],
    theme: &GraphiteTheme,
    id_base: &str,
    on_open_visual: Rc<F>,
    on_open_link: Rc<L>,
    options: MarkdownOptions,
) -> AnyElement
where
    F: Fn(&VisualDirective, &mut Window, &mut App) + 'static,
    L: Fn(&str, &mut Window, &mut App) + 'static,
{
    let mut ctx = RenderCtx::new(*theme, id_base, on_open_visual, on_open_link, options);
    let refs: Vec<&Block> = blocks.iter().map(Arc::as_ref).collect();
    render_block_refs(&refs, &mut ctx, 0)
}

/// Render one visual directive card.
pub fn render_visual_card_view<F>(
    visual: &VisualDirective,
    theme: &GraphiteTheme,
    show_visual_source: bool,
    on_open_visual: Rc<F>,
) -> AnyElement
where
    F: Fn(&VisualDirective, &mut Window, &mut App) + 'static,
{
    let mut ctx = RenderCtx::new(
        *theme,
        "chat-visual",
        on_open_visual,
        Rc::new(|_: &str, _, _| {}),
        MarkdownOptions { show_visual_source, ..MarkdownOptions::default() },
    );
    render_visual_card(visual, &mut ctx)
}

/// Render one highlighted code block with wrap toggle and optional copy button.
pub fn render_highlighted_code(
    code: &CodeBlock,
    theme: &GraphiteTheme,
    code_wrap: bool,
    on_copy: Option<CopyCallback>,
) -> AnyElement {
    let mut ctx = RenderCtx::new(
        *theme,
        "chat-code",
        Rc::new(|_: &VisualDirective, _, _| {}),
        Rc::new(|_: &str, _, _| {}),
        MarkdownOptions { code_wrap, on_copy, ..MarkdownOptions::default() },
    );
    render_code_block(code, &mut ctx)
}

fn render_block_refs(blocks: &[&Block], ctx: &mut RenderCtx, depth: usize) -> AnyElement {
    let mut col = v_stack(if depth == 0 { 6. } else { 0. }).min_w_0();
    for block in blocks {
        col = col.child(render_block(block, ctx, depth));
    }
    col.into_any_element()
}

fn render_owned_blocks(blocks: &[Block], ctx: &mut RenderCtx, depth: usize) -> AnyElement {
    let refs: Vec<&Block> = blocks.iter().collect();
    render_block_refs(&refs, ctx, depth)
}

fn render_block(block: &Block, ctx: &mut RenderCtx, depth: usize) -> AnyElement {
    let theme = ctx.theme;
    match block {
        Block::Heading { level, inlines } => {
            let size = match level {
                1 => 20.0, 2 => 18.0, 3 => 16.0, 4 => 14.5, 5 => theme.type_scale.body,
                _ => theme.type_scale.base_lg,
            };
            let el = render_inlines_with_ctx(inlines, ctx, size, hsl(theme.fg), Some(FontWeight::SEMIBOLD));
            if depth == 0 { div().pt(px(6.)).child(el).into_any_element() } else { el }
        }
        Block::Paragraph { inlines } => render_inlines_with_ctx(inlines, ctx, theme.type_scale.body, hsl(theme.fg), None),
        Block::BlockQuote { blocks } => v_stack(4.)
            .pl(px(10.)).border_l_2().border_color(hsl(theme.rule_strong)).text_color(hsl(theme.fg_dim))
            .child(render_owned_blocks(blocks, ctx, depth + 1))
            .into_any_element(),
        Block::List { ordered, start, items } => {
            let mut list = v_stack(3.).pl(px(4.));
            for (index, item) in items.iter().enumerate() {
                let marker = if *ordered { format!("{}.", start + index as u64) } else { "•".to_string() };
                let body = match item.as_slice() {
                    [Block::Paragraph { inlines }] => render_inlines_with_ctx(inlines, ctx, theme.type_scale.body, hsl(theme.fg), None),
                    [only] => render_block(only, ctx, depth + 1),
                    many => render_owned_blocks(many, ctx, depth + 1),
                };
                list = list.child(
                    div().flex().flex_row().items_start().gap(px(6.))
                        .child(
                            div().w(px(18.)).flex_none().text_size(px(theme.type_scale.body))
                                .line_height(relative(1.45)).text_color(hsl(theme.fg_faint)).child(marker),
                        )
                        .child(div().flex_1().min_w_0().child(body)),
                );
            }
            list.into_any_element()
        }
        Block::Code(code) => render_code_block(code, ctx),
        Block::Table { alignments, headers, rows } => {
            let mut table = v_stack(0.)
                .border_1().border_color(hsl(theme.rule))
                .rounded(px(theme.metrics.radius)).overflow_hidden();
            if !headers.is_empty() { table = table.child(render_table_row(headers, alignments, ctx, true)); }
            for row in rows { table = table.child(render_table_row(row, alignments, ctx, false)); }
            table.into_any_element()
        }
        Block::Rule => div().my(px(4.)).w_full().child(Hairline::new(theme)).into_any_element(),
        Block::RawHtml(html) => div()
            .font_family(SharedString::from(MONO_FONT_FAMILY))
            .text_size(px(theme.type_scale.base_sm)).line_height(relative(1.4))
            .text_color(hsl(theme.fg_faint))
            .child(SharedString::from(html.trim_end().to_string()))
            .into_any_element(),
        Block::Visual(visual) => render_visual_card(visual, ctx),
    }
}

fn render_table_row(cells: &[Vec<Inline>], alignments: &[Alignment], ctx: &mut RenderCtx, header: bool) -> AnyElement {
    let theme = ctx.theme;
    let color = hsl(if header { theme.fg } else { theme.fg_dim });
    let weight = header.then_some(FontWeight::SEMIBOLD);
    let mut row = div()
        .flex().flex_row().w_full().border_b_1().border_color(hsl(theme.rule))
        .when(header, |r| r.bg(hsl(theme.surface)));
    for (index, cell) in cells.iter().enumerate() {
        let mut container = div()
            .flex_1().min_w_0().px(px(8.)).py(px(5.))
            .text_size(px(theme.type_scale.base_md)).text_color(color)
            .when(header, |c| c.font_weight(FontWeight::SEMIBOLD));
        container = match alignments.get(index).copied().unwrap_or(Alignment::None) {
            Alignment::Center => container.text_center(),
            Alignment::Right => container.text_right(),
            _ => container,
        };
        let body = render_inlines_with_ctx(cell, ctx, theme.type_scale.base_md, color, weight);
        row = row.child(container.child(body));
    }
    row.into_any_element()
}

fn render_code_block(code: &CodeBlock, ctx: &mut RenderCtx) -> AnyElement {
    let theme = ctx.theme;
    let mut header = h_stack(6.).justify_between();
    if let Some(lang) = &code.lang {
        header = header.child(
            div().text_size(px(theme.type_scale.micro)).font_family(SharedString::from(UI_FONT_FAMILY))
                .text_color(hsl(theme.fg_faint)).child(SharedString::from(lang.clone())),
        );
    }
    if let Some(on_copy) = ctx.on_copy.clone() {
        let source = code.lines.iter().map(|l| l.text()).collect::<Vec<_>>().join("\n");
        let id = ctx.id("code-copy");
        header = header.child(
            h_stack(4.)
                .id(id).flex_none().h(px(20.)).px(px(6.)).rounded(px(4.))
                .border_1().border_color(hsl(theme.rule))
                .text_size(px(theme.type_scale.micro)).text_color(hsl(theme.fg_dim))
                .cursor_pointer().hover(move |s| s.bg(hsl(theme.row_hover)))
                .child(Icon::new(IconName::Copy).with_size(px(ICON_SM)).text_color(hsl(theme.fg_dim)))
                .child("Copy")
                .on_click(move |_, window, cx| on_copy(&source, window, cx)),
        );
    }

    let mut lines = v_stack(0.)
        .font_family(SharedString::from(MONO_FONT_FAMILY))
        .text_size(px(theme.type_scale.base_sm)).line_height(relative(1.4))
        .text_color(hsl(theme.term_fg))
        .when(!ctx.code_wrap, |l| l.whitespace_nowrap());
    if code.lines.is_empty() { lines = lines.child(div().child(" ")); }
    for line in &code.lines {
        let text = line.text();
        let (mut highlights, mut offset) = (Vec::new(), 0usize);
        for span in &line.spans {
            let len = span.text.len();
            if let Some(c) = span.color {
                highlights.push((offset..offset + len, HighlightStyle { color: Some(rgb_hsla(c)), ..Default::default() }));
            }
            offset += len;
        }
        let content = if highlights.is_empty() {
            StyledText::new(SharedString::from(text))
        } else {
            StyledText::new(SharedString::from(text)).with_highlights(highlights)
        };
        lines = lines.child(div().min_h(px(1.)).child(content));
    }

    v_stack(4.)
        .rounded(px(theme.metrics.radius_lg)).border_1().border_color(hsl(theme.rule))
        .bg(hsl(theme.surface)).px(px(10.)).py(px(8.)).overflow_hidden()
        .child(header)
        .child(lines)
        .into_any_element()
}

fn render_visual_card(visual: &VisualDirective, ctx: &mut RenderCtx) -> AnyElement {
    let theme = ctx.theme;
    if ctx.show_visual_source {
        return Card::new(theme)
            .padding(10.0)
            .gap(4.0)
            .child(
                div().text_size(px(theme.type_scale.micro)).font_weight(FontWeight::MEDIUM)
                    .text_color(hsl(theme.fg_faint)).child("HTML source"),
            )
            .child(
                div().font_family(SharedString::from(MONO_FONT_FAMILY)).text_size(px(theme.type_scale.micro))
                    .text_color(hsl(theme.fg_dim)).whitespace_normal().child(SharedString::from(visual.raw.clone())),
            )
            .into_any_element();
    }
    let (id, directive, cb) = (ctx.id("visual-open"), visual.clone(), ctx.on_open_visual.clone());
    let btn = mt_gpui_ui::ActionChip::new(theme, id, "Open preview")
        .tone(Tone::Accent)
        .active(true)
        .on_click(move |_, window, cx| cb(&directive, window, cx));

    Card::new(theme)
        .padding(10.0)
        .gap(6.0)
        .child(
            h_stack(6.)
                .child(
                    div().text_size(px(theme.type_scale.micro)).font_weight(FontWeight::MEDIUM)
                        .text_color(hsl(theme.fg_faint)).child("Visual"),
                )
                .child(
                    div().flex_1().min_w_0().child(
                        EllipsisLine::new(visual.display_title().to_string(), theme.type_scale.body, hsl(theme.fg)).semibold(),
                    ),
                ),
        )
        .child(
            h_stack(8.)
                .justify_between()
                .child(
                    div().min_w_0().font_family(SharedString::from(MONO_FONT_FAMILY)).child(
                        EllipsisLine::new(visual.file.clone(), theme.type_scale.micro, hsl(theme.fg_faint)),
                    ),
                )
                .child(btn),
        )
        .into_any_element()
}
