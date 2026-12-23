//! Ported from `tests/test-chat-row-text.ts`.

use crate::model::find::visible_row;
use crate::model::reply::{make_reply_ref, with_reply, ChatReplyRole};

const AT: i64 = 1_795_770_843_000;

#[test]
fn visible_row_decodes_only_well_formed_user_envelopes() {
    let reference = make_reply_ref(
        ChatReplyRole::Assistant,
        "The build fails on Windows.",
        Some(AT),
    )
    .unwrap();
    let prompt = with_reply("Why?", Some(&reference));

    let shown = visible_row("user", &prompt);
    assert_eq!(shown.text, "Why?");
    assert_eq!(shown.reply.as_ref(), Some(&reference));
    assert!(!shown.text.contains("mt-reply"));
    assert!(!shown.text.contains(&reference.text));

    // Quote-only prompt shows empty text with reply intact.
    let quote_only = visible_row("user", &with_reply("", Some(&reference)));
    assert_eq!(quote_only.text, "");
    assert_eq!(quote_only.reply.as_ref(), Some(&reference));

    // Plain user row and non-user rows stay untouched.
    let plain = visible_row("user", "Why?");
    assert_eq!(plain.text, "Why?");
    assert_eq!(plain.reply, None);

    let assistant = visible_row("assistant", &prompt);
    assert_eq!(assistant.text, prompt);
    assert_eq!(assistant.reply, None);

    assert_eq!(visible_row("notice", &prompt).text, prompt);
    assert_eq!(visible_row("tool", "").text, "");
    assert_eq!(visible_row("", "").text, "");

    // Malformed envelopes stay text.
    let unterminated = "<mt-reply to=\"assistant\">\nnever closed\n\nWhy?";
    let u = visible_row("user", unterminated);
    assert_eq!(u.text, unterminated);
    assert_eq!(u.reply, None);

    let mid = "Why?\n\n<mt-reply to=\"assistant\">\nquoted\n</mt-reply>\n";
    let m = visible_row("user", mid);
    assert_eq!(m.text, mid);
    assert_eq!(m.reply, None);

    let bad_role = "<mt-reply to=\"system\">\nquoted\n</mt-reply>\n\nWhy?";
    assert_eq!(visible_row("user", bad_role).text, bad_role);

    let empty = "<mt-reply to=\"assistant\">\n\n</mt-reply>\n\nWhy?";
    assert_eq!(visible_row("user", empty).text, empty);
}
