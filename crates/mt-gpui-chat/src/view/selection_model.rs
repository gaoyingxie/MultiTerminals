//! Pure selection-quote model, plain-text markdown escaping and visual directive splitting.

use std::collections::BTreeMap;

use crate::model::quote::QuoteSource;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SelectionRowKind { User, Assistant, Reasoning, Tool, System, Subagent }

impl SelectionRowKind {
    pub fn label(self) -> &'static str {
        match self {
            SelectionRowKind::User => "Your message",
            SelectionRowKind::Assistant => "Assistant reply",
            SelectionRowKind::Reasoning => "Reasoning",
            SelectionRowKind::Tool => "Tool output",
            SelectionRowKind::System => "System notice",
            SelectionRowKind::Subagent => "Subagent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionQuote {
    pub text: String,
    pub source: QuoteSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RowSelection {
    kind: SelectionRowKind,
    timestamp_ms: Option<i64>,
    text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectionQuoteModel {
    rows: BTreeMap<usize, RowSelection>,
}

impl SelectionQuoteModel {
    pub fn new() -> Self { Self::default() }

    pub fn set_row(&mut self, row_index: usize, kind: SelectionRowKind, timestamp_ms: Option<i64>, text: Option<&str>) {
        match text.map(str::trim).filter(|t| !t.is_empty()) {
            Some(t) => { self.rows.insert(row_index, RowSelection { kind, timestamp_ms, text: t.to_string() }); }
            None => { self.rows.remove(&row_index); }
        }
    }

    pub fn clear(&mut self) { self.rows.clear(); }
    pub fn is_empty(&self) -> bool { self.rows.is_empty() }
    pub fn row_count(&self) -> usize { self.rows.len() }
    pub fn text(&self) -> Option<&str> { self.rows.values().next().map(|r| r.text.as_str()) }

    pub fn quote(&self) -> Option<SelectionQuote> {
        let first = self.rows.values().next()?;
        let text = self.rows.values().map(|r| r.text.as_str()).collect::<Vec<_>>().join("\n\n");
        let source = if self.rows.len() == 1 {
            QuoteSource::new(first.kind.label(), first.timestamp_ms)
        } else {
            QuoteSource::new("Selection", None)
        };
        Some(SelectionQuote { text, source })
    }
}

pub fn compose_row_selection<'a>(parts: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut text = String::new();
    for part in parts {
        let cleaned = part.trim().replace('\u{a0}', " ");
        if cleaned.is_empty() { continue; }
        if !text.is_empty() { text.push('\n'); }
        text.push_str(&cleaned);
    }
    (!text.is_empty()).then_some(text)
}

pub fn escape_plain_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut at_line_start = true;
    for ch in text.chars() {
        match ch {
            '\n' => { out.push_str("  \n"); at_line_start = true; }
            ' ' if at_line_start => out.push_str("&nbsp;"),
            '\t' if at_line_start => out.push_str("&nbsp;&nbsp;&nbsp;&nbsp;"),
            '\t' => out.push('\t'),
            '\\' | '*' | '_' | '`' | '[' | ']' | '(' | ')' | '#' | '+' | '-' | '.' | '!' | '|' | '~' | '>' | '<' | '&' => {
                out.push('\\');
                out.push(ch);
                at_line_start = false;
            }
            _ => { out.push(ch); at_line_start = false; }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessagePart {
    Text(String),
    Visual(crate::view::visual::VisualDirective),
}

pub fn split_visual_parts(source: &str, max_visuals: usize) -> Vec<MessagePart> {
    let (mut parts, mut text, mut fence, mut visuals) = (Vec::new(), String::new(), None::<(char, usize)>, 0usize);
    let flush = |text: &mut String, parts: &mut Vec<MessagePart>| {
        if text.trim().is_empty() { text.clear(); } else { parts.push(MessagePart::Text(std::mem::take(text))); }
    };
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\n', '\r']).trim();
        let marker = trimmed.chars().next().filter(|&c| (c == '`' && trimmed.starts_with("```")) || (c == '~' && trimmed.starts_with("~~~")));
        if let Some((f_ch, f_len)) = fence {
            text.push_str(line);
            if marker == Some(f_ch) {
                let len = trimmed.chars().take_while(|&c| c == f_ch).count();
                if len >= f_len && trimmed[len..].trim().is_empty() { fence = None; }
            }
            continue;
        }
        if let Some(ch) = marker {
            fence = Some((ch, trimmed.chars().take_while(|&c| c == ch).count()));
            text.push_str(line);
            continue;
        }
        if !trimmed.is_empty() && visuals < max_visuals {
            if let Some(visual) = crate::view::visual::parse_visual_directive_line(trimmed) {
                visuals += 1;
                while text.ends_with("\n\n") { text.pop(); }
                if !text.is_empty() && !text.ends_with('\n') { text.push('\n'); }
                flush(&mut text, &mut parts);
                parts.push(MessagePart::Visual(visual));
                continue;
            }
        }
        text.push_str(line);
    }
    flush(&mut text, &mut parts);
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_model_attributes_single_row_to_its_kind_and_clock() {
        let mut model = SelectionQuoteModel::new();
        model.set_row(2, SelectionRowKind::Tool, Some(1_700_000_000_000), Some("  hello\nworld  "));
        let quote = model.quote().unwrap();
        assert_eq!(quote.text, "hello\nworld");
        assert_eq!(quote.source.label, "Tool output");
        assert_eq!(quote.source.at, Some(1_700_000_000_000));
        assert_eq!(model.row_count(), 1);
    }

    #[test]
    fn selection_model_falls_back_to_generic_label_across_rows() {
        let mut model = SelectionQuoteModel::new();
        model.set_row(3, SelectionRowKind::Assistant, Some(123), Some("answer words"));
        model.set_row(1, SelectionRowKind::User, Some(100), Some("question words"));
        let quote = model.quote().unwrap();
        assert_eq!(quote.text, "question words\n\nanswer words");
        assert_eq!(quote.source.label, "Selection");
        assert_eq!(quote.source.at, None);
        assert_eq!(model.row_count(), 2);
    }

    #[test]
    fn selection_model_clears_and_ignores_blank_text() {
        let mut model = SelectionQuoteModel::new();
        assert!(model.quote().is_none());
        model.set_row(0, SelectionRowKind::User, None, Some("   "));
        assert!(model.is_empty());
        model.set_row(0, SelectionRowKind::User, None, Some("kept"));
        model.set_row(1, SelectionRowKind::Assistant, None, Some("also kept"));
        model.set_row(0, SelectionRowKind::User, None, None);
        assert_eq!(model.quote().unwrap().text, "also kept");
        assert_eq!(model.quote().unwrap().source.label, "Assistant reply");
        model.clear();
        assert!(model.is_empty());
        assert!(model.quote().is_none());
    }

    #[test]
    fn selection_model_labels_cover_every_row_kind() {
        assert_eq!(SelectionRowKind::User.label(), "Your message");
        assert_eq!(SelectionRowKind::Assistant.label(), "Assistant reply");
        assert_eq!(SelectionRowKind::Tool.label(), "Tool output");
        assert_eq!(SelectionRowKind::System.label(), "System notice");
        assert_eq!(SelectionRowKind::Subagent.label(), "Subagent");
    }

    #[test]
    fn compose_row_selection_trims_skips_blanks_and_joins_parts() {
        assert_eq!(compose_row_selection(["  ", "\n"]), None);
        assert_eq!(
            compose_row_selection(["  first  ", "", "second\n"]),
            Some("first\nsecond".to_string())
        );
        assert_eq!(
            compose_row_selection(["a\u{a0}\u{a0}b"]),
            Some("a  b".to_string())
        );
    }

    #[test]
    fn escape_plain_markdown_keeps_the_rendered_words() {
        assert_eq!(escape_plain_markdown("plain words"), "plain words");
        assert_eq!(escape_plain_markdown("**bold**"), "\\*\\*bold\\*\\*");
        assert_eq!(escape_plain_markdown("a\nb"), "a  \nb");
        assert_eq!(escape_plain_markdown("# heading"), "\\# heading");
        assert_eq!(escape_plain_markdown("<tag>"), "\\<tag\\>");
        assert_eq!(escape_plain_markdown("~~mid~~ [x](y)"), "\\~\\~mid\\~\\~ \\[x\\]\\(y\\)");
        assert_eq!(escape_plain_markdown("  indented"), "&nbsp;&nbsp;indented");
        assert_eq!(escape_plain_markdown("a\n  b"), "a  \n&nbsp;&nbsp;b");
    }

    #[test]
    fn split_visual_parts_keeps_order_and_ignores_fenced_code() {
        let source = "intro\n\n::visual{file=\"chart.html\" title=\"Latency\"}\n\nafter\n\n```\n::visual{file=\"nope.html\"}\n```\n";
        let parts = split_visual_parts(source, 8);
        assert_eq!(parts.len(), 3);
        match &parts[0] {
            MessagePart::Text(text) => assert!(text.contains("intro")),
            other => panic!("expected text first, got {other:?}"),
        }
        match &parts[1] {
            MessagePart::Visual(visual) => assert_eq!(visual.file, "chart.html"),
            other => panic!("expected visual middle, got {other:?}"),
        }
        match &parts[2] {
            MessagePart::Text(text) => {
                assert!(text.contains("after"));
                assert!(text.contains("::visual{file=\"nope.html\"}"));
            }
            other => panic!("expected text last, got {other:?}"),
        }
    }

    #[test]
    fn split_visual_parts_respects_the_parser_cap() {
        let source = "::visual{file=\"a.html\"}\n::visual{file=\"b.html\"}\n::visual{file=\"c.html\"}\n";
        let parts = split_visual_parts(source, 2);
        let visuals = parts
            .iter()
            .filter(|part| matches!(part, MessagePart::Visual(_)))
            .count();
        assert_eq!(visuals, 2);
    }
}
