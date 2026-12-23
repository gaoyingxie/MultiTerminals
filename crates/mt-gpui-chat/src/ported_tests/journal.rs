//! Ported from `tests/test-chat-journal.ts`.

use crate::model::journal::{JournalPoller, JournalRead};

const SESSION: &str = "01a1c44e-4073-7665-a861-926a373d0765";

#[test]
fn two_polls_join_in_order_and_advance_offset() {
    let mut poller = JournalPoller::new(SESSION);
    assert_eq!(poller.position(), 0);

    let first = poller.poll(JournalRead {
        lines: vec![r#"{"seq":1}"#.into(), r#"{"seq":2}"#.into()],
        next_offset: 20,
        reset: false,
    });
    assert_eq!(poller.position(), 20);

    let second = poller.poll(JournalRead {
        lines: vec![r#"{"seq":3}"#.into()],
        next_offset: 30,
        reset: false,
    });
    assert_eq!(poller.position(), 30);

    let joined: Vec<String> = first.into_iter().chain(second).collect();
    assert_eq!(joined, vec![r#"{"seq":1}"#, r#"{"seq":2}"#, r#"{"seq":3}"#]);
}

#[test]
fn empty_poll_leaves_offset_alone() {
    let mut poller = JournalPoller::new(SESSION);
    let first = poller.poll(JournalRead {
        lines: vec![],
        next_offset: 0,
        reset: false,
    });
    assert!(first.is_empty());
    assert_eq!(poller.position(), 0);

    let second = poller.poll(JournalRead {
        lines: vec![r#"{"seq":1}"#.into()],
        next_offset: 9,
        reset: false,
    });
    assert_eq!(second, vec![r#"{"seq":1}"#]);
    assert_eq!(poller.position(), 9);
}

#[test]
fn rewritten_journal_answers_nothing_and_restarts_at_zero() {
    let mut poller = JournalPoller::new(SESSION);
    poller.poll(JournalRead {
        lines: vec![r#"{"seq":5}"#.into()],
        next_offset: 40,
        reset: false,
    });
    assert_eq!(poller.position(), 40);

    let after_reset = poller.poll(JournalRead {
        lines: vec![],
        next_offset: 0,
        reset: true,
    });
    assert!(after_reset.is_empty());
    assert_eq!(poller.position(), 0);

    let after_restart = poller.poll(JournalRead {
        lines: vec![r#"{"snapshot":true}"#.into()],
        next_offset: 18,
        reset: false,
    });
    assert_eq!(poller.position(), 18);
    assert_eq!(after_restart, vec![r#"{"snapshot":true}"#]);
}

#[test]
fn following_new_session_reads_from_start() {
    let next = "01a1c44e-0000-0000-0000-000000000000";
    let mut poller = JournalPoller::new(SESSION);
    poller.poll(JournalRead {
        lines: vec![r#"{"seq":1}"#.into()],
        next_offset: 9,
        reset: false,
    });
    poller.follow(next);
    assert_eq!(poller.current(), next);
    assert_eq!(poller.position(), 0);
    let followed = poller.poll(JournalRead {
        lines: vec![r#"{"seq":1}"#.into()],
        next_offset: 9,
        reset: false,
    });
    assert_eq!(followed, vec![r#"{"seq":1}"#]);
}
