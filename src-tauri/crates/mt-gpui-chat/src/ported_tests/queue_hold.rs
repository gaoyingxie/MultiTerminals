//! Ported from `tests/test-chat-queue-hold.ts`.

use std::collections::HashSet;

use serde_json::json;

use crate::model::delivery::{
    encode_ledger, held_rows, mirror_texts, parse_ledger, with_held, with_mirror, with_pause,
    AttemptState, DeliveryLedger, DeliveryStore, HeldRow, QueuePause, QueuePauseReason,
    SendEvidenceKind,
};

#[test]
fn held_rows_mirror_and_pause_round_trip() {
    let mut ledger = DeliveryLedger::empty("pi", Some("conv-1"));
    ledger = with_held(
        &ledger,
        &[HeldRow {
            id: "h1".into(),
            text: "first".into(),
            images: Vec::new(),
            at: 1,
        }],
    );
    ledger = with_mirror(&ledger, &["queued one".into(), "queued two".into()]);
    ledger = with_pause(
        &ledger,
        Some(QueuePause {
            reason: QueuePauseReason::Failed,
            note: "stopped".into(),
            at: 2,
        }),
    );

    let encoded = encode_ledger(&ledger);
    let parsed = parse_ledger(Some(&encoded), "pi", Some("conv-1"));
    assert_eq!(
        held_rows(&parsed),
        vec![HeldRow {
            id: "h1".into(),
            text: "first".into(),
            images: Vec::new(),
            at: 1,
        }]
    );
    assert_eq!(mirror_texts(&parsed), vec!["queued one", "queued two"]);
    assert_eq!(
        parsed.pause,
        Some(QueuePause {
            reason: QueuePauseReason::Failed,
            note: "stopped".into(),
            at: 2,
        })
    );
}

#[test]
fn unknown_held_record_keeps_its_place_and_unknown_pause_reason_lifts_pause() {
    let raw = json!({
        "version": 1,
        "sends": [],
        "held": [{ "id": "h1", "text": "ok", "at": 1 }, { "id": "h2" }, 7],
        "mirror": [],
        "pause": null
    });
    let ledger = parse_ledger(Some(&raw), "pi", None);
    let ids: Vec<String> = held_rows(&ledger).into_iter().map(|r| r.id).collect();
    assert_eq!(ids, vec!["h1"]);
    assert_eq!(encode_ledger(&ledger).get("held"), raw.get("held"));

    let unknown_pause = json!({ "version": 1, "pause": { "reason": "teleported" } });
    assert_eq!(parse_ledger(Some(&unknown_pause), "pi", None).pause, None);
}

#[test]
fn restart_turns_dead_process_mirror_into_held_cards_in_order() {
    let raw = json!({
        "version": 1,
        "agent": "pi",
        "conversationId": "conv-1",
        "sends": [],
        "held": [],
        "mirror": ["first", "second"],
        "pause": null
    });
    let mut store = DeliveryStore::new("tab-1", "pi", Some("conv-1"));
    let report = store.load(
        Some(&raw),
        false,
        "pi",
        Some("conv-1"),
        &HashSet::new(),
        500,
    );
    assert_eq!(
        report
            .held
            .iter()
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>(),
        vec!["first", "second"]
    );
    assert_eq!(
        store
            .held()
            .iter()
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>(),
        vec!["first", "second"]
    );
    // Mirror is emptied and pause is Restarted.
    let saved = store.encoded_payload().expect("non-empty ledger");
    assert!(mirror_texts(&parse_ledger(Some(&saved), "pi", Some("conv-1"))).is_empty());
    assert_eq!(
        store.pause().map(|p| p.reason),
        Some(QueuePauseReason::Restarted)
    );
}

#[test]
fn holding_appends_rows_and_pauses_dropping_one_leaves_rest() {
    let mut store = DeliveryStore::new("tab-1", "pi", Some("conv-1"));
    store.hold(
        &["a".into(), "b".into()],
        QueuePause {
            reason: QueuePauseReason::Failed,
            note: "stopped".into(),
            at: 1,
        },
        1,
    );
    assert_eq!(
        store
            .held()
            .iter()
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "b"]
    );
    assert_eq!(
        store.pause().map(|p| p.reason),
        Some(QueuePauseReason::Failed)
    );

    let first_id = store.held()[0].id.clone();
    store.drop_held(&first_id);
    assert_eq!(
        store
            .held()
            .iter()
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>(),
        vec!["b"]
    );
    assert_eq!(
        store.pause().map(|p| p.reason),
        Some(QueuePauseReason::Failed)
    );

    store.clear_held();
    assert!(store.held().is_empty());
    assert_eq!(store.pause(), None);
}

#[test]
fn send_record_and_held_row_do_not_disturb_each_other() {
    let mut store = DeliveryStore::new("tab-1", "pi", Some("conv-1"));
    store.record("u1", "typed", 1);
    store.hold(
        &["held".into()],
        QueuePause {
            reason: QueuePauseReason::Failed,
            note: "stopped".into(),
            at: 1,
        },
        1,
    );
    assert_eq!(store.state_of("u1"), Some(AttemptState::Pending));
    assert_eq!(
        store
            .held()
            .iter()
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>(),
        vec!["held"]
    );

    store.evidence("u1", SendEvidenceKind::Taken, "");
    assert_eq!(store.state_of("u1"), None);
    assert_eq!(
        store
            .held()
            .iter()
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>(),
        vec!["held"]
    );
}
