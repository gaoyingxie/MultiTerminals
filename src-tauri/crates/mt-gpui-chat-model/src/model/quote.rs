//! Structured chat quotes: composer cards, prompt blocks and legacy parsing.

use super::util::utc_parts;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuoteSource { pub label: String, pub at: Option<i64> }

impl QuoteSource {
    pub fn new(label: impl Into<String>, at: Option<i64>) -> Self {
        Self { label: label.into(), at }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingQuote { pub id: u64, pub source: String, pub text: String }

impl PendingQuote {
    pub fn new(id: u64, text: &str, source: &str) -> Option<Self> {
        let clean = text.trim();
        (!clean.is_empty()).then(|| Self { id, text: clean.to_string(), source: source.trim().to_string() })
    }
    pub fn token(&self) -> Option<String> { quote_token(&self.text, &self.source) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuoteBlock { pub text: String, pub source: String }

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

pub fn stamp(at_ms: i64, now_ms: i64) -> String {
    if at_ms <= 0 { return String::new(); }
    let (ay, am, ad, _, _, _, _) = utc_parts(at_ms);
    let (by, bm, bd, _, _, _, _) = utc_parts(now_ms);
    let (_, month, day, hour, minute, _, _) = utc_parts(at_ms);
    if (ay, am, ad) == (by, bm, bd) { format!("{hour:02}:{minute:02}") } else { format!("{month:02}-{day:02} {hour:02}:{minute:02}") }
}
pub fn stamp_now(at_ms: i64) -> String { stamp(at_ms, now_ms()) }

pub fn source_text_at(source: &QuoteSource, now_ms: i64) -> String {
    let when = source.at.map(|at| stamp(at, now_ms)).unwrap_or_default();
    if when.is_empty() { source.label.clone() } else { format!("{} · {}", source.label, when) }
}
pub fn source_text(source: &QuoteSource) -> String { source_text_at(source, now_ms()) }

pub fn quote_token(text: &str, source: &str) -> Option<String> {
    let clean = text.replace("\r\n", "\n");
    let clean = clean.trim();
    if clean.is_empty() { return None; }
    let quoted = clean.split('\n').map(|line| if line.is_empty() { ">".to_string() } else { format!("> {line}") }).collect::<Vec<_>>().join("\n");
    let attribution = source.trim();
    Some(if attribution.is_empty() { quoted } else { format!("{quoted}\n\n— {attribution}") })
}

pub fn compose_quoted_prompt(body: &str, quotes: &[PendingQuote]) -> String {
    if quotes.is_empty() { return body.to_string(); }
    let mut parts: Vec<String> = quotes.iter().filter_map(PendingQuote::token).collect();
    let body = body.trim();
    if !body.is_empty() { parts.push(body.to_string()); }
    parts.join("\n\n")
}

fn is_quote_line(line: &str) -> bool { line == ">" || line.starts_with("> ") }

fn push_body(body: &mut String, piece: &str) {
    let piece = piece.trim_matches('\n');
    if piece.trim().is_empty() { return; }
    if !body.is_empty() { body.push('\n'); }
    body.push_str(piece);
}

pub fn parse_quotes(text: &str) -> (String, Vec<QuoteBlock>) {
    let normalized = text.replace("\r\n", "\n");
    let input = normalized.as_str();
    let lines: Vec<&str> = input.split('\n').collect();
    let mut starts = Vec::with_capacity(lines.len());
    let mut offset = 0usize;
    for line in &lines { starts.push(offset); offset += line.len() + 1; }
    let (mut body, mut quotes, mut plain_from, mut index) = (String::new(), Vec::new(), 0usize, 0usize);
    while index < lines.len() {
        if !is_quote_line(lines[index]) { index += 1; continue; }
        let mut end = index;
        while end < lines.len() && is_quote_line(lines[end]) { end += 1; }
        let attributed = end < lines.len() && lines[end].is_empty() && lines.get(end + 1).is_some_and(|line| line.starts_with("— "));
        if !attributed { index = end.max(index + 1); continue; }
        let attribution = end + 1;
        let block_start = starts[index];
        if block_start > plain_from { push_body(&mut body, &input[plain_from..block_start]); }
        let quote_text = lines[index..end].iter().map(|line| if *line == ">" { "" } else { &line[2..] }).collect::<Vec<_>>().join("\n");
        let source = lines[attribution].trim_start_matches("— ").trim().to_string();
        quotes.push(QuoteBlock { text: quote_text, source });
        plain_from = (starts[attribution] + lines[attribution].len() + 1).min(input.len());
        index = attribution + 1;
    }
    if quotes.is_empty() { return (text.to_string(), quotes); }
    if plain_from < input.len() { push_body(&mut body, &input[plain_from..]); }
    (body, quotes)
}

pub fn replace_token(text: &str, start: usize, end: usize, replacement: &str) -> (String, usize) {
    let byte_start = floor_char_boundary(text, start);
    let byte_end = floor_char_boundary(text, end.max(start)).max(byte_start);
    let mut next = String::with_capacity(text.len() + replacement.len());
    next.push_str(&text[..byte_start]);
    next.push_str(replacement);
    next.push_str(&text[byte_end..]);
    let caret = byte_start + replacement.len();
    (next, caret)
}

fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) { index -= 1; }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_795_568_400_000; // 2026-11-25T01:00:00Z

    #[test]
    fn quote_token_formats_lines_and_attribution() {
        let block = PendingQuote::new(1, "one\n\ntwo", "Assistant reply · 01:00").unwrap();
        assert_eq!(block.token().unwrap(), "> one\n>\n> two\n\n— Assistant reply · 01:00");
        assert!(PendingQuote::new(1, "   ", "Assistant reply").is_none());
        assert_eq!(quote_token("x", "").unwrap(), "> x");
    }

    #[test]
    fn stamp_keeps_date_for_older_days() {
        let yesterday = NOW - 86_400_000;
        assert_eq!(stamp(NOW, NOW), "01:00");
        assert_eq!(stamp(yesterday, NOW), "11-24 01:00");
        assert_eq!(stamp(0, NOW), "");
        assert_eq!(stamp(-5, NOW), "");
    }

    #[test]
    fn source_text_without_time_is_label() {
        let source = QuoteSource::new("Terminal", None);
        assert_eq!(source_text_at(&source, NOW), "Terminal");
        assert_eq!(source_text_at(&QuoteSource::new("Assistant reply", Some(NOW)), NOW), "Assistant reply · 01:00");
    }

    #[test]
    fn compose_and_parse_round_trip_multiple_quotes() {
        let a = PendingQuote::new(1, "hello", "Your message · 01:00").unwrap();
        let b = PendingQuote::new(2, "line one\nline two", "Assistant reply · 01:00").unwrap();
        let prompt = compose_quoted_prompt("  my answer  ", &[a, b]);
        let (body, quotes) = parse_quotes(&prompt);
        assert_eq!(body, "my answer");
        assert_eq!(quotes.len(), 2);
        assert_eq!(quotes[0].text, "hello");
        assert_eq!(quotes[0].source, "Your message · 01:00");
        assert_eq!(quotes[1].text, "line one\nline two");
        assert_eq!(quotes[1].source, "Assistant reply · 01:00");
        assert_eq!(compose_quoted_prompt("plain", &[]), "plain");
    }

    #[test]
    fn parse_accepts_legacy_drafts_and_quote_only_messages() {
        let legacy = "please explain\n> line one\n> line two\n\n— Assistant reply · 14:32\n";
        let (body, quotes) = parse_quotes(legacy);
        assert_eq!(body, "please explain");
        assert_eq!(quotes.len(), 1);
        assert_eq!(quotes[0].text, "line one\nline two");
        assert_eq!(quotes[0].source, "Assistant reply · 14:32");

        let only = "> just this\n\n— Assistant reply";
        let (body, quotes) = parse_quotes(only);
        assert_eq!(body, "");
        assert_eq!(quotes.len(), 1);
        assert_eq!(quotes[0].source, "Assistant reply");
    }

    #[test]
    fn hand_typed_markdown_is_not_misparsed() {
        for draft in [
            "> just my words\n\nnext",
            ">hi\n\n— Assistant reply",
            "**bold** and `code`\n\n- item",
        ] {
            let (body, quotes) = parse_quotes(draft);
            assert!(quotes.is_empty(), "{draft:?}");
            assert_eq!(body, draft);
        }
    }

    #[test]
    fn parse_handles_crlf_and_body_around_quotes() {
        let draft = "before\r\n> quoted\r\n\r\n— Assistant reply\r\nafter";
        let (body, quotes) = parse_quotes(draft);
        assert_eq!(body, "before\nafter");
        assert_eq!(quotes.len(), 1);
        assert_eq!(quotes[0].text, "quoted");
        assert_eq!(quotes[0].source, "Assistant reply");
    }

    #[test]
    fn replace_token_swaps_command_or_file_token() {
        let (text, caret) = replace_token("/comp", 0, 5, "/compact ");
        assert_eq!(text, "/compact ");
        assert_eq!(caret, text.len());
        let (text, caret) = replace_token("look at @src/ap", 8, 15, "@src/app.rs ");
        assert_eq!(text, "look at @src/app.rs ");
        assert_eq!(caret, text.len());
    }
}
