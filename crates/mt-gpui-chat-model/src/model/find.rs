//! Ctrl+F find state and visible row text decoding.

use super::quote::{parse_quotes, QuoteBlock};
use super::reply::{decode_reply, ChatReplyRef};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleRow { pub text: String, pub reply: Option<ChatReplyRef>, pub quotes: Vec<QuoteBlock> }

pub fn visible_row(kind: &str, text: &str) -> VisibleRow {
    if kind != "user" { return VisibleRow { text: text.into(), reply: None, quotes: Vec::new() }; }
    let d = decode_reply(text);
    let (text, quotes) = parse_quotes(&d.text);
    VisibleRow { text, reply: d.reply, quotes }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FindMatch { pub row: usize, pub start: usize, pub end: usize }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindRow { pub text: String, pub hidden: bool }
impl FindRow { pub fn visible(text: impl Into<String>) -> Self { Self { text: text.into(), hidden: false } } }

#[cfg(test)]
pub fn find_matches(rows: &[FindRow], query: &str) -> Vec<FindMatch> { find_matches_case(rows, query, false) }

pub fn find_matches_case(rows: &[FindRow], query: &str, case_sensitive: bool) -> Vec<FindMatch> {
    let q = query.trim();
    if q.is_empty() { return Vec::new(); }
    let needle: Vec<char> = if case_sensitive { q.chars().collect() } else { q.to_lowercase().chars().collect() };
    if needle.is_empty() { return Vec::new(); }
    let mut out = Vec::new();
    for (row, r) in rows.iter().enumerate().filter(|(_, r)| !r.hidden) {
        let hay: Vec<char> = if case_sensitive { r.text.chars().collect() } else { r.text.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect() };
        let mut at = 0;
        while at + needle.len() <= hay.len() {
            if hay[at..at + needle.len()] == *needle {
                out.push(FindMatch { row, start: at, end: at + needle.len() });
                at += needle.len();
            } else { at += 1; }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindSegment { pub text: String, pub matched: bool, pub active: bool }

pub fn highlight_segments(text: &str, matches: &[FindMatch], row: usize, _query: &str, active: Option<usize>) -> Vec<FindSegment> {
    let chars: Vec<char> = text.chars().collect();
    let mut rm: Vec<_> = matches.iter().enumerate().filter(|(_, m)| m.row == row).map(|(i, m)| (m.start, m.end, i)).collect();
    rm.sort_by_key(|m| m.0);
    let (mut out, mut cursor) = (Vec::new(), 0usize);
    for (start, end, idx) in rm {
        let start = start.min(chars.len());
        let end = end.min(chars.len()).max(start);
        if start > cursor { out.push(FindSegment { text: chars[cursor..start].iter().collect(), matched: false, active: false }); }
        out.push(FindSegment { text: chars[start..end].iter().collect(), matched: true, active: active == Some(idx) });
        cursor = end;
    }
    if cursor < chars.len() { out.push(FindSegment { text: chars[cursor..].iter().collect(), matched: false, active: false }); }
    out
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FindState { open: bool, query: String, matches: Vec<FindMatch>, index: i64, case_sensitive: bool }

impl FindState {
    pub fn new() -> Self { Self::default() }
    pub fn is_open(&self) -> bool { self.open }
    pub fn query(&self) -> &str { &self.query }
    pub fn matches(&self) -> &[FindMatch] { &self.matches }
    pub fn index(&self) -> Option<usize> { (self.index >= 0 && (self.index as usize) < self.matches.len()).then_some(self.index as usize) }
    pub fn current(&self) -> Option<FindMatch> { self.index().and_then(|i| self.matches.get(i).copied()) }
    pub fn current_row(&self) -> Option<usize> { self.current().map(|m| m.row) }
    pub fn count_label(&self) -> String {
        if self.query.trim().is_empty() { String::new() }
        else if self.matches.is_empty() { "0 / 0".into() }
        else { format!("{} / {}", self.index.max(0) as usize + 1, self.matches.len()) }
    }
    pub fn open(&mut self) { self.open = true; self.query.clear(); self.matches.clear(); self.index = -1; }
    pub fn close(&mut self) { self.open = false; self.query.clear(); self.matches.clear(); self.index = -1; }
    pub fn refresh(&mut self, rows: &[FindRow], query: &str, jump: bool) {
        self.query = query.into();
        self.matches = find_matches_case(rows, query, self.case_sensitive);
        self.index = if self.matches.is_empty() { -1 }
            else if jump || self.index < 0 || self.index as usize >= self.matches.len() { 0 }
            else { self.index };
    }
    pub fn is_case_sensitive(&self) -> bool { self.case_sensitive }
    pub fn set_case_sensitive(&mut self, case_sensitive: bool) { self.case_sensitive = case_sensitive; }
    pub fn step(&mut self, delta: i64) -> Option<FindMatch> {
        let count = self.matches.len() as i64;
        if count == 0 { return None; }
        self.index = (self.index.max(0) + delta).rem_euclid(count);
        self.current()
    }
    pub fn reapply(&mut self, rows: &[FindRow]) {
        if !self.open { return; }
        self.matches = find_matches_case(rows, &self.query, self.case_sensitive);
        self.index = if self.matches.is_empty() { -1 }
            else if self.index < 0 || self.index as usize >= self.matches.len() { 0 }
            else { self.index };
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::reply::{with_reply, ChatReplyRole};

    fn rows(texts: &[&str]) -> Vec<FindRow> {
        texts.iter().map(|t| FindRow::visible(*t)).collect()
    }

    #[test]
    fn visible_row_decodes_user_envelope_only() {
        let reference = crate::model::reply::make_reply_ref(ChatReplyRole::User, "quoted", None).unwrap();
        let raw = with_reply("answer", Some(&reference));
        let shown = visible_row("user", &raw);
        assert_eq!(shown.text, "answer");
        assert_eq!(shown.reply.as_ref(), Some(&reference));
        let assistant = visible_row("assistant", &raw);
        assert_eq!(assistant.text, raw);
        assert!(assistant.reply.is_none());
        let plain_quote = "> hand typed\n\nnext";
        let plain = visible_row("user", plain_quote);
        assert_eq!(plain.text, plain_quote);
        assert!(plain.quotes.is_empty());
        let quote = crate::model::quote::PendingQuote::new(1, "quoted answer", "Assistant reply · 14:32").unwrap();
        let composed = crate::model::quote::compose_quoted_prompt("follow up", &[quote]);
        let shown = visible_row("user", &with_reply(&composed, Some(&reference)));
        assert_eq!(shown.text, "follow up");
        assert_eq!(shown.quotes.len(), 1);
        assert_eq!(shown.quotes[0].text, "quoted answer");
        assert_eq!(shown.quotes[0].source, "Assistant reply · 14:32");
        assert_eq!(shown.reply, Some(reference));
    }

    #[test]
    fn find_matches_all_rows_case_insensitively() {
        let found = find_matches(&rows(&["Hello world", "say hello", "nothing"]), "HELLO");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0], FindMatch { row: 0, start: 0, end: 5 });
        assert_eq!(found[1], FindMatch { row: 1, start: 4, end: 9 });
    }

    #[test]
    fn find_skips_hidden_rows_and_empty_queries() {
        let mut list = rows(&["visible hit", "hidden hit"]);
        list[1].hidden = true;
        let found = find_matches(&list, "hit");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].row, 0);
        assert!(find_matches(&list, "   ").is_empty());
    }

    #[test]
    fn find_is_non_overlapping_and_handles_unicode() {
        let found = find_matches(&rows(&["aaaa"]), "aa");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].start, 0);
        assert_eq!(found[1].start, 2);
        let found = find_matches(&rows(&["你好世界你好"]), "你好");
        assert_eq!(found.len(), 2);
        assert_eq!(found[1], FindMatch { row: 0, start: 4, end: 6 });
    }

    #[test]
    fn state_navigation_wraps_and_labels_count() {
        let mut state = FindState::new();
        state.open();
        assert!(state.count_label().is_empty());
        let list = rows(&["a hit", "hit hit", "no"]);
        state.refresh(&list, "hit", true);
        assert_eq!(state.matches().len(), 3);
        assert_eq!(state.count_label(), "1 / 3");
        assert_eq!(state.current_row(), Some(0));
        state.step(1);
        assert_eq!(state.count_label(), "2 / 3");
        assert_eq!(state.current_row(), Some(1));
        state.step(1);
        state.step(1);
        assert_eq!(state.count_label(), "1 / 3");
        state.step(-1);
        assert_eq!(state.count_label(), "3 / 3");
        state.refresh(&list, "zzz", true);
        assert_eq!(state.count_label(), "0 / 0");
        assert!(state.current().is_none());
        state.close();
        assert!(!state.is_open());
        assert!(state.query().is_empty());
    }

    #[test]
    fn reapply_keeps_focused_hit_when_rows_shift() {
        let mut state = FindState::new();
        state.open();
        state.refresh(&rows(&["hit one", "hit two"]), "hit", true);
        state.step(1);
        let before = state.current().unwrap();
        assert_eq!(before.row, 1);
        state.reapply(&rows(&["new", "hit one", "hit two", "hit three"]));
        assert_eq!(state.current().unwrap().row, 2);
        state.reapply(&rows(&["nothing"]));
        assert_eq!(state.count_label(), "0 / 0");
    }

    #[test]
    fn highlight_segments_marks_active_match() {
        let matches = find_matches(&rows(&["find me and find"]), "find");
        let segments = highlight_segments("find me and find", &matches, 0, "find", Some(1));
        let joined: String = segments.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(joined, "find me and find");
        assert_eq!(segments.len(), 3);
        assert!(segments[0].matched && !segments[0].active);
        assert!(!segments[1].matched);
        assert!(segments[2].matched && segments[2].active);
    }

    #[test]
    fn case_sensitive_matching_narrows_the_hits() {
        let list = rows(&["Hello world", "say hello", "HELLO again"]);
        assert_eq!(find_matches_case(&list, "HELLO", true).len(), 1);
        assert_eq!(find_matches_case(&list, "hello", true).len(), 1);
        assert_eq!(find_matches_case(&list, "HELLO", false).len(), 3);
    }

    #[test]
    fn state_follows_the_case_toggle_across_refresh_and_reapply() {
        let mut state = FindState::new();
        state.open();
        let list = rows(&["Hit one", "hit two"]);
        state.refresh(&list, "Hit", true);
        assert_eq!(state.matches().len(), 2);
        assert!(!state.is_case_sensitive());
        state.set_case_sensitive(true);
        state.refresh(&list, "Hit", true);
        assert!(state.is_case_sensitive());
        assert_eq!(state.matches().len(), 1);
        assert_eq!(state.count_label(), "1 / 1");
        // The preference survives a close/open round trip.
        state.close();
        state.open();
        assert!(state.is_case_sensitive());
        state.refresh(&list, "hit", true);
        assert_eq!(state.matches().len(), 1);
        state.reapply(&list);
        assert_eq!(state.matches().len(), 1);
    }
}
