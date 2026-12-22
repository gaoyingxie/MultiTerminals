//! Markdown rendering for workflow step/run summaries and artifact previews.
//!
//! Reuses the chat crate's pulldown-cmark parser and theme-aware block
//! renderer (headings, lists, code blocks, tables, blockquotes, links), which
//! matches the old `renderMarkdown` behaviour in the 0.9.9 workflows view.

use std::rc::Rc;

use gpui::{AnyElement, App, Window};
use mt_gpui_chat::markdown::MarkdownDoc;
use mt_gpui_chat::view::markdown_view::render_blocks_with_links;
use mt_gpui_chat::view::visual::VisualDirective;
use mt_gpui_theme::{ColorScheme, GraphiteTheme};

/// Parse markdown into renderable blocks (pure helper, used by tests).
pub fn parse_blocks(source: &str, scheme: ColorScheme) -> Vec<std::sync::Arc<mt_gpui_chat::markdown::Block>> {
    let mut doc = MarkdownDoc::with_scheme(scheme);
    doc.set_source(source);
    doc.blocks().to_vec()
}

/// Render workflow markdown with an optional link callback.
pub fn render_markdown_with_links<L>(
    source: &str,
    theme: &GraphiteTheme,
    id_base: &str,
    on_open_link: Rc<L>,
) -> AnyElement
where
    L: Fn(&str, &mut Window, &mut App) + 'static,
{
    let mut doc = MarkdownDoc::with_scheme(theme.scheme);
    doc.set_source(source);
    let on_open_visual = Rc::new(|_visual: &VisualDirective, _window: &mut Window, _app: &mut App| {});
    render_blocks_with_links(doc.blocks(), theme, id_base, on_open_visual, on_open_link)
}

/// Render workflow markdown with non-interactive links.
pub fn render_markdown(source: &str, theme: &GraphiteTheme, id_base: &str) -> AnyElement {
    render_markdown_with_links(
        source,
        theme,
        id_base,
        Rc::new(|_: &str, _: &mut Window, _: &mut App| {}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_gpui_chat::markdown::Block;

    #[test]
    fn parses_headings_lists_code_and_links() {
        let source = "# Step Output\n\n- one\n- two\n\n```rust\nfn main() {}\n```\n\n[Docs](https://example.com)";
        let blocks = parse_blocks(source, ColorScheme::Dark);
        assert!(blocks.iter().any(|b| matches!(b.as_ref(), Block::Heading { .. })));
        assert!(blocks.iter().any(|b| matches!(b.as_ref(), Block::List { .. })));
        assert!(blocks
            .iter()
            .any(|b| matches!(b.as_ref(), Block::Code(code) if code.code.contains("fn main"))));
        let text = blocks
            .iter()
            .map(|b| b.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Docs"));
        assert!(text.contains("one"));
    }

    #[test]
    fn raw_html_is_not_interpreted_as_markup() {
        let blocks = parse_blocks("<script>alert(1)</script>", ColorScheme::Dark);
        let text = blocks
            .iter()
            .map(|b| b.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("<script>alert(1)</script>"));
    }
}
