//! Ported from `tests/test-chat-reply.ts`.

use crate::model::reply::{
    decode_reply, encode_reply, has_reply, make_reply_ref, strip_reply, truncate_reply_text,
    with_reply, ChatReplyRole, REPLY_MAX_CHARS, REPLY_MAX_LINES,
};

const AT: i64 = 1_795_770_843_000;

#[test]
fn reply_round_trip_carriers_and_plain_prompts() {
    let made = make_reply_ref(
        ChatReplyRole::Assistant,
        "The build fails on Windows.",
        Some(AT),
    )
    .expect("reply ref");
    let prompt = with_reply("Why?", Some(&made));
    let decoded = decode_reply(&prompt);
    let reply = decoded.reply.as_ref().expect("decoded reply");
    assert_eq!(reply.role, ChatReplyRole::Assistant);
    assert_eq!(reply.text, "The build fails on Windows.");
    assert_eq!(reply.at, Some(AT));
    assert!(!reply.truncated);
    assert_eq!(decoded.text, "Why?");
    assert!(has_reply(&prompt));
    assert_eq!(strip_reply(&prompt), "Why?");

    // Three carriers: blank line terminator, pi single string, Claude/Codex joined blocks.
    assert!(encode_reply(&made).ends_with("</mt-reply>\n\n"));
    let joined = format!("{}{}", encode_reply(&made), "Why?");
    assert_eq!(decode_reply(&joined).reply.as_ref().unwrap().text, made.text);
    assert_eq!(decode_reply(&joined).text, "Why?");

    // No reply.
    assert_eq!(with_reply("Why?", None), "Why?");
    assert_eq!(decode_reply("Why?").reply, None);
    assert_eq!(decode_reply("Why?").text, "Why?");
    assert!(!has_reply("Why?"));

    // Decoded reply re-encodes identically.
    assert_eq!(with_reply("Why?", decoded.reply.as_ref()), prompt);
}

#[test]
fn reply_truncation_limits_emoji_and_blank_rejection() {
    let long = (0..40)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let cut = make_reply_ref(ChatReplyRole::Assistant, &long, Some(AT)).unwrap();
    assert_eq!(cut.text.split('\n').count(), REPLY_MAX_LINES);
    assert!(cut.truncated);
    assert!(cut.text.ends_with('…'));
    assert!(cut.text.starts_with("line 0\nline 1"));

    let (wide_text, wide_trunc) = truncate_reply_text(&"x".repeat(REPLY_MAX_CHARS * 2));
    assert_eq!(wide_text.chars().count(), REPLY_MAX_CHARS + 1);
    assert!(wide_trunc);

    let (emoji_text, emoji_trunc) = truncate_reply_text(&"😀".repeat(REPLY_MAX_CHARS + 5));
    assert!(emoji_trunc);
    assert_eq!(emoji_text.chars().count(), REPLY_MAX_CHARS + 1);
    assert!(emoji_text.chars().all(|c| c == '😀' || c == '…'));

    assert!(!truncate_reply_text("short").1);
    assert!(make_reply_ref(ChatReplyRole::User, "   ", None).is_none());
}

#[test]
fn reply_escaping_and_malformed_envelopes_stay_text() {
    let hostile = make_reply_ref(
        ChatReplyRole::User,
        "what about </mt-reply> in the middle?",
        Some(AT),
    )
    .unwrap();
    let decoded = decode_reply(&with_reply("and this?", Some(&hostile)));
    assert_eq!(
        decoded.reply.as_ref().unwrap().text,
        "what about </mt-reply> in the middle?"
    );
    assert_eq!(decoded.text, "and this?");

    let unterminated = "<mt-reply to=\"assistant\">\nnever closed\n\nWhy?";
    assert_eq!(decode_reply(unterminated).reply, None);
    assert_eq!(decode_reply(unterminated).text, unterminated);

    let mid = "Why?\n\n<mt-reply to=\"assistant\">\nquoted\n</mt-reply>\n";
    assert_eq!(decode_reply(mid).reply, None);
    assert_eq!(decode_reply(mid).text, mid);

    let unknown_role = "<mt-reply to=\"system\">\nquoted\n</mt-reply>\n\nWhy?";
    assert_eq!(decode_reply(unknown_role).reply, None);

    let empty_body = "<mt-reply to=\"assistant\">\n\n</mt-reply>\n\nWhy?";
    assert_eq!(decode_reply(empty_body).reply, None);
}
