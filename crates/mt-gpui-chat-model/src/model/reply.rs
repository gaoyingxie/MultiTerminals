//! Reply envelope encoding/decoding carried with prompts (`src/renderer/chat-reply.ts`).

use std::sync::OnceLock;

use regex::Regex;

use super::util::{compile_regex, date_parse_ms, iso_from_ms};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChatReplyRole { User, Assistant }

impl ChatReplyRole {
    pub fn as_str(self) -> &'static str { match self { Self::User => "user", Self::Assistant => "assistant" } }
    pub fn parse(value: &str) -> Option<Self> {
        match value { "user" => Some(Self::User), "assistant" => Some(Self::Assistant), _ => None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatReplyRef {
    pub role: ChatReplyRole,
    pub text: String,
    pub at: Option<i64>,
    pub truncated: bool,
}

pub const REPLY_MAX_LINES: usize = 8;
pub const REPLY_MAX_CHARS: usize = 600;
const TAG: &str = "mt-reply";

fn re_cached(slot: &'static OnceLock<Option<Regex>>, pat: &str) -> Option<&'static Regex> {
    slot.get_or_init(|| compile_regex(pat)).as_ref()
}
fn escaped_close_re() -> Option<&'static Regex> { static S: OnceLock<Option<Regex>> = OnceLock::new(); re_cached(&S, r"(?i)<\\/mt-reply") }
fn envelope_re() -> Option<&'static Regex> { static S: OnceLock<Option<Regex>> = OnceLock::new(); re_cached(&S, r"(?s)^[ \t]*<mt-reply\s+([^>\n]*)>[ \t]*\r?\n(.*?)\r?\n</mt-reply>[ \t]*(?:\r?\n)*") }
fn attr_re() -> Option<&'static Regex> { static S: OnceLock<Option<Regex>> = OnceLock::new(); re_cached(&S, r#"(?i)([a-z]+)="([^"]*)""#) }
fn close_tag_re() -> Option<&'static Regex> { static S: OnceLock<Option<Regex>> = OnceLock::new(); re_cached(&S, r"(?i)</mt-reply") }

pub fn truncate_reply_text(text: &str) -> (String, bool) {
    let clean = text.replace("\r\n", "\n");
    let mut lines: Vec<&str> = clean.trim().split('\n').collect();
    let mut truncated = lines.len() > REPLY_MAX_LINES;
    if truncated { lines.truncate(REPLY_MAX_LINES); }
    let mut out: Vec<char> = lines.join("\n").chars().collect();
    if out.len() > REPLY_MAX_CHARS { out.truncate(REPLY_MAX_CHARS); truncated = true; }
    let text: String = out.into_iter().collect();
    if truncated { (format!("{}…", text.trim_end()), true) } else { (text, false) }
}

pub fn make_reply_ref(role: ChatReplyRole, text: &str, at: Option<i64>) -> Option<ChatReplyRef> {
    let (quoted, truncated) = truncate_reply_text(text);
    (!quoted.is_empty()).then(|| ChatReplyRef { role, text: quoted, at: at.filter(|v| *v > 0), truncated })
}

pub fn encode_reply(r: &ChatReplyRef) -> String {
    let mut attrs = vec![format!(r#"to="{}""#, r.role.as_str())];
    if let Some(at) = r.at { attrs.push(format!(r#"at="{}""#, iso_from_ms(at))); }
    if r.truncated { attrs.push(r#"truncated="1""#.into()); }
    let escaped = close_tag_re().map_or_else(|| r.text.clone(), |re| re.replace_all(&r.text, r"<\/mt-reply").into_owned());
    format!("<{TAG} {}>\n{escaped}\n</{TAG}>\n\n", attrs.join(" "))
}

pub fn with_reply(text: &str, reference: Option<&ChatReplyRef>) -> String {
    match reference { None => text.into(), Some(r) => format!("{}{text}", encode_reply(r)) }
}

fn parse_attributes(raw: &str, body: &str) -> Option<ChatReplyRef> {
    let (mut to, mut at, mut truncated) = (None, None, false);
    if let Some(re) = attr_re() {
        for cap in re.captures_iter(raw) {
            match cap[1].to_ascii_lowercase().as_str() {
                "to" => to = Some(cap[2].to_string()),
                "at" => at = Some(cap[2].to_string()),
                "truncated" => truncated = &cap[2] == "1",
                _ => {}
            }
        }
    }
    let role = ChatReplyRole::parse(to.as_deref()?)?;
    let text = escaped_close_re().map_or_else(|| body.to_string(), |re| re.replace_all(body, format!("</{TAG}")).into_owned());
    if text.trim().is_empty() { return None; }
    let at = at.and_then(|v| date_parse_ms(&v)).map(|ms| ms as i64);
    Some(ChatReplyRef { role, text, at, truncated })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedReply { pub reply: Option<ChatReplyRef>, pub text: String }

pub fn decode_reply(text: &str) -> DecodedReply {
    let Some(caps) = envelope_re().and_then(|re| re.captures(text)) else {
        return DecodedReply { reply: None, text: text.into() };
    };
    let (Some(whole), Some(reply)) = (caps.get(0), parse_attributes(&caps[1], &caps[2])) else {
        return DecodedReply { reply: None, text: text.into() };
    };
    DecodedReply { reply: Some(reply), text: text[whole.end()..].into() }
}

pub fn strip_reply(text: &str) -> String { decode_reply(text).text }
pub fn has_reply(text: &str) -> bool { decode_reply(text).reply.is_some() }
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_round_trips_with_attributes() {
        let reference = ChatReplyRef {
            role: ChatReplyRole::Assistant,
            text: "first line\nsecond line".into(),
            at: Some(1_795_568_400_000),
            truncated: true,
        };
        let encoded = encode_reply(&reference);
        assert!(encoded.contains(r#"<mt-reply to="assistant" at="2026-11-25T01:00:00.000Z" truncated="1">"#));
        assert!(encoded.ends_with("</mt-reply>\n\n"));
        let prompt = with_reply("my answer", Some(&reference));
        let decoded = decode_reply(&prompt);
        assert_eq!(decoded.reply, Some(reference));
        assert_eq!(decoded.text, "my answer");
        assert!(has_reply(&prompt));
        assert_eq!(strip_reply(&prompt), "my answer");
    }

    #[test]
    fn truncation_caps_lines_and_chars() {
        let (text, truncated) = truncate_reply_text("a\nb\nc\nd\ne\nf\ng\nh\ni\nj");
        assert!(truncated);
        assert_eq!(text.lines().count(), 8);
        assert!(text.ends_with('…'));
        let long = "x".repeat(700);
        let (text, truncated) = truncate_reply_text(&long);
        assert!(truncated);
        assert_eq!(text.chars().count(), 601);
        assert!(text.ends_with('…'));
    }

    #[test]
    fn empty_quote_makes_no_ref() {
        assert!(make_reply_ref(ChatReplyRole::User, "   \n  ", None).is_none());
        let reference = make_reply_ref(ChatReplyRole::User, " hi ", Some(0)).unwrap();
        assert_eq!(reference.text, "hi");
        assert_eq!(reference.at, None);
    }

    #[test]
    fn only_a_head_anchored_envelope_is_decoded() {
        let prefixed = format!("{}hello", encode_reply(&make_reply_ref(ChatReplyRole::User, "q", None).unwrap()));
        let decoded = decode_reply(&prefixed);
        assert!(decoded.reply.is_some());
        assert_eq!(decoded.text, "hello");
        let inline = "say <mt-reply to=\"user\">\nhi\n</mt-reply>\n\nx";
        assert!(!has_reply(inline));
        assert_eq!(strip_reply(inline), inline);
    }

    #[test]
    fn malformed_envelope_stays_text() {
        let bad = "<mt-reply to=\"robot\">\nhi\n</mt-reply>\n\nx";
        assert!(!has_reply(bad));
        let empty = "<mt-reply to=\"user\">\n   \n</mt-reply>\n\nx";
        assert!(!has_reply(empty));
    }

    #[test]
    fn escaped_close_round_trips() {
        let reference = ChatReplyRef {
            role: ChatReplyRole::User,
            text: "a </MT-REPLY> b".into(),
            at: None,
            truncated: false,
        };
        let encoded = encode_reply(&reference);
        assert!(encoded.contains(r"<\/mt-reply"));
        let decoded = decode_reply(&with_reply("x", Some(&reference)));
        assert_eq!(decoded.reply.unwrap().text, "a </mt-reply> b");
    }
}
