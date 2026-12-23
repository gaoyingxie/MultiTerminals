//! Ported from `tests/test-chat-delivery.ts`.

use std::collections::HashSet;

use serde_json::{json, Value};

use crate::model::delivery::{
    attempts, encode_ledger, is_empty_ledger, parse_ledger, with_attempt, with_attempt_state,
    without_attempt, AttemptState, DeliveryLedger, DeliveryStore, SendAttempt, SendEvidenceKind,
};

fn attempt(id: &str, state: AttemptState, text: &str) -> SendAttempt {
    SendAttempt {
        id: id.to_string(),
        text: text.to_string(),
        state,
        note: String::new(),
        at: 1,
    }
}

#[test]
fn empty_ledger_is_empty_and_has_no_attempts() {
    let ledger = DeliveryLedger::empty("claude", Some("conv-1"));
    assert!(is_empty_ledger(&ledger));
    assert!(attempts(&ledger).is_empty());
}

#[test]
fn ledger_round_trips_through_encode_and_parse() {
    let mut ledger = DeliveryLedger::empty("claude", Some("conv-1"));
    ledger = with_attempt(&ledger, attempt("a", AttemptState::Pending, "hello"));
    ledger = with_attempt(&ledger, attempt("b", AttemptState::Failed, "world"));

    let encoded = encode_ledger(&ledger);
    let parsed = parse_ledger(Some(&encoded), "claude", Some("conv-1"));
    assert_eq!(
        attempts(&parsed),
        vec![
            attempt("b", AttemptState::Failed, "world"),
            attempt("a", AttemptState::Pending, "hello"),
        ]
    );
}

#[test]
fn unknown_record_keeps_its_place_and_bytes_and_version() {
    let raw = json!({
        "version": 99,
        "agent": "claude",
        "conversationId": "conv-1",
        "sends": [
            { "id": "a", "text": "hi", "state": "pending", "note": "", "at": 1 },
            { "id": "b", "state": "teleported" },
            7
        ]
    });
    let ledger = parse_ledger(Some(&raw), "claude", Some("conv-1"));
    let ids: Vec<String> = attempts(&ledger).into_iter().map(|e| e.id).collect();
    assert_eq!(ids, vec!["a"]);

    let encoded = encode_ledger(&ledger);
    assert_eq!(encoded.get("sends"), raw.get("sends"));
    assert_eq!(encoded.get("version").and_then(Value::as_u64), Some(99));
}

#[test]
fn unknown_top_level_key_rides_along_untouched() {
    let raw = json!({ "version": 1, "sends": [], "futureThing": { "a": 1 } });
    let ledger = parse_ledger(Some(&raw), "pi", Some("conv-1"));
    let encoded = encode_ledger(&ledger);
    assert_eq!(encoded.get("futureThing"), Some(&json!({ "a": 1 })));
    assert!(encoded.get("sends").is_some());
}

#[test]
fn caller_ids_win_over_stored_ids() {
    let raw = json!({ "version": 1, "agent": "claude", "conversationId": "old", "sends": [] });
    let ledger = parse_ledger(Some(&raw), "pi", Some("new"));
    assert_eq!(ledger.agent, "pi");
    assert_eq!(ledger.conversation_id.as_deref(), Some("new"));
}

#[test]
fn unusable_ledger_reads_as_empty_without_crashing() {
    assert!(attempts(&parse_ledger(None, "pi", None)).is_empty());
    assert!(attempts(&parse_ledger(Some(&json!("[1,2]")), "pi", None)).is_empty());
    assert!(attempts(&parse_ledger(Some(&json!({ "sends": "nope" })), "pi", None)).is_empty());
}

#[test]
fn settling_one_attempt_leaves_others_alone_and_missing_id_is_noop() {
    let mut ledger = DeliveryLedger::empty("pi", None);
    ledger = with_attempt(&ledger, attempt("a", AttemptState::Pending, "a"));
    ledger = with_attempt(&ledger, attempt("b", AttemptState::Pending, "b"));
    ledger = without_attempt(&ledger, "a");
    let ids: Vec<String> = attempts(&ledger).into_iter().map(|e| e.id).collect();
    assert_eq!(ids, vec!["b"]);

    ledger = with_attempt_state(&ledger, "b", AttemptState::Unconfirmed, "no answer");
    assert_eq!(attempts(&ledger)[0].state, AttemptState::Unconfirmed);

    let before = attempts(&ledger);
    let after = attempts(&with_attempt_state(&ledger, "zz", AttemptState::Sent, ""));
    assert_eq!(after, before);
}

#[test]
fn store_records_pending_and_settles_on_taken_or_queued_evidence() {
    let mut store = DeliveryStore::new("tab-1", "claude", Some("conv-1"));
    store.record("u1", "hello", 1);
    let payload = store.encoded_payload().expect("payload written");
    assert_eq!(payload["sends"][0]["state"], "pending");
    assert_eq!(store.state_of("u1"), Some(AttemptState::Pending));

    // Taken settles and empties payload (deletes file on disk).
    store.evidence("u1", SendEvidenceKind::Taken, "started");
    assert_eq!(store.state_of("u1"), None);
    assert!(store.open().is_empty());
    assert!(store.encoded_payload().is_none());

    // Queued settles as much as taken.
    store.record("u2", "queued msg", 2);
    store.evidence("u2", SendEvidenceKind::Queued, "queued");
    assert_eq!(store.state_of("u2"), None);
    assert!(store.encoded_payload().is_none());
}

#[test]
fn store_refused_stays_failed_and_expire_marks_unconfirmed() {
    let mut store = DeliveryStore::new("tab-1", "claude", Some("conv-1"));
    store.record("u1", "hello", 1);
    store.evidence("u1", SendEvidenceKind::Refused, "the agent refused it");
    assert_eq!(store.state_of("u1"), Some(AttemptState::Failed));

    let mut store2 = DeliveryStore::new("tab-1", "claude", Some("conv-1"));
    store2.record("u1", "hello", 1);
    store2.expire("u1", "no answer");
    assert_eq!(store2.state_of("u1"), Some(AttemptState::Unconfirmed));
    // Expiring twice keeps unconfirmed.
    store2.expire("u1", "again");
    assert_eq!(store2.state_of("u1"), Some(AttemptState::Unconfirmed));

    // Evidence for unknown id changes nothing.
    let mut empty_store = DeliveryStore::new("tab-1", "claude", Some("conv-1"));
    empty_store.evidence("ghost", SendEvidenceKind::Taken, "");
    assert!(empty_store.encoded_payload().is_none());
}

#[test]
fn store_restart_reconciles_proven_drops_failed_and_reports_unreadable() {
    let raw = json!({
        "version": 1,
        "agent": "claude",
        "conversationId": "conv-1",
        "sends": [
            { "id": "u1", "text": "proved", "state": "pending", "note": "", "at": 1 },
            { "id": "u2", "text": "lost", "state": "pending", "note": "", "at": 2 }
        ]
    });
    let mut store = DeliveryStore::new("tab-1", "claude", Some("conv-1"));
    let proven: HashSet<String> = ["u1".to_string()].into_iter().collect();
    let report = store.load(Some(&raw), false, "claude", Some("conv-1"), &proven, 100);
    assert_eq!(
        report.settled.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        vec!["u1"]
    );
    assert_eq!(
        report.unconfirmed.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        vec!["u2"]
    );
    assert_eq!(store.state_of("u1"), None);
    assert_eq!(store.state_of("u2"), Some(AttemptState::Unconfirmed));
    assert!(
        store.open()[0].note.contains("restarted"),
        "note: {}",
        store.open()[0].note
    );

    // Nothing to prove leaves every message unconfirmed.
    let raw_pi = json!({
        "version": 1,
        "agent": "pi",
        "conversationId": "conv-1",
        "sends": [{ "id": "u1", "text": "hello", "state": "pending", "note": "", "at": 1 }]
    });
    let mut store_pi = DeliveryStore::new("tab-1", "pi", Some("conv-1"));
    let report_pi = store_pi.load(Some(&raw_pi), false, "pi", Some("conv-1"), &HashSet::new(), 100);
    assert_eq!(report_pi.unconfirmed.len(), 1);
    assert_eq!(report_pi.settled.len(), 0);

    // Refused before restart is dropped.
    let raw_failed = json!({
        "version": 1,
        "agent": "pi",
        "conversationId": "conv-1",
        "sends": [{ "id": "u1", "text": "hello", "state": "failed", "note": "offline", "at": 1 }]
    });
    let mut store_failed = DeliveryStore::new("tab-1", "pi", Some("conv-1"));
    let report_failed = store_failed.load(
        Some(&raw_failed),
        false,
        "pi",
        Some("conv-1"),
        &HashSet::new(),
        100,
    );
    assert_eq!(report_failed.unconfirmed.len(), 0);
    assert_eq!(store_failed.state_of("u1"), None);

    // Unreadable store says so rather than claiming nothing was sent.
    let mut store_unreadable = DeliveryStore::new("tab-1", "pi", Some("conv-1"));
    let report_unreadable =
        store_unreadable.load(None, true, "pi", Some("conv-1"), &HashSet::new(), 100);
    assert!(report_unreadable.unreadable);
    assert_eq!(report_unreadable.unconfirmed.len(), 0);
}
