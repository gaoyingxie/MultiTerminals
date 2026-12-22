//! Ported from `tests/test-chat-send.ts`.
//!
//! Oracle `SendState` models the composer send-strip phase machine:
//! `idle -> sending -> failed | unconfirmed -> idle`, with `retryPayload`
//! (failed only, preserving images and queue-edit index), `resendPayload`
//! (unconfirmed only), `restore` (from restart -> unconfirmed), and `dismiss`
//! (no-op while `sending`).

use crate::model::delivery::{AttemptState, DeliveryStore, SendEvidenceKind};

#[test]
fn dismissing_a_pending_send_in_flight_must_do_nothing() {
    // Oracle test-chat-send.ts:69-72:
    //   state.begin('live')
    //   state.dismiss()
    //   expect('dismissing a send in flight does nothing', state.snapshot().phase === 'sending')
    let mut store = DeliveryStore::new("tab-1", "pi", Some("conv-1"));
    store.record("live", "live", 1);
    assert_eq!(store.state_of("live"), Some(AttemptState::Pending));

    store.dismiss("live");
    assert_eq!(
        store.state_of("live"),
        Some(AttemptState::Pending),
        "dismissing a pending (in-flight) send must be a no-op"
    );
}

#[test]
fn settled_send_cannot_become_unconfirmed() {
    // Oracle test-chat-send.ts:57-61:
    //   state.begin('settled'); state.settle();
    //   state.unconfirmed('x'); phase === 'idle'
    let mut store = DeliveryStore::new("tab-1", "pi", Some("conv-1"));
    store.record("settled", "settled", 1);
    store.evidence("settled", SendEvidenceKind::Taken, "");
    assert_eq!(store.state_of("settled"), None);

    store.expire("settled", "x");
    assert_eq!(store.state_of("settled"), None);
}

#[test]
fn send_state_phase_machine_exists_for_retry_vs_resend_and_image_edit_payloads() {
    use crate::model::delivery::{SendPhase, SendState};
    use crate::model::types::ChatImage;

    let mut state = SendState::new();
    assert_eq!(state.snapshot().phase, SendPhase::Idle);

    assert!(state.begin("hello", vec![], None));
    assert_eq!(state.snapshot().phase, SendPhase::Sending);
    assert!(!state.begin("other", vec![], None));
    assert_eq!(state.snapshot().text, "hello");

    state.fail("offline");
    let failed = state.snapshot();
    assert_eq!(failed.phase, SendPhase::Failed);
    assert_eq!(failed.error, "offline");
    assert_eq!(state.retry().as_deref(), Some("hello"));
    assert_eq!(state.snapshot().phase, SendPhase::Sending);
    assert_eq!(state.retry(), None);
    state.settle();
    assert_eq!(state.snapshot().text, "");

    assert!(state.begin("once", vec![], None));
    state.settle();
    assert_eq!(state.retry(), None);

    let img = ChatImage::new("AAAA", "image/png");
    assert!(state.begin("", vec![img], Some(2)));
    assert_eq!(state.snapshot().text, "");
    state.fail("timeout");
    let retried = state.retry_payload().expect("image-only retry payload");
    assert_eq!(retried.text, "");
    assert_eq!(retried.images.len(), 1);
    assert_eq!(retried.editing, Some(2));
    state.settle();

    // Unconfirmed refuses retry_payload and only yields to explicit resend_payload.
    assert!(state.begin("maybe", vec![], None));
    state.unconfirmed("no answer");
    assert_eq!(state.snapshot().phase, SendPhase::Unconfirmed);
    assert_eq!(state.retry_payload(), None);
    let resent = state.resend_payload().expect("explicit resend payload");
    assert_eq!(resent.text, "maybe");
    assert_eq!(state.snapshot().phase, SendPhase::Sending);
    assert_eq!(state.resend_payload(), None);
    state.settle();

    // Settled send cannot become unconfirmed or be resent.
    assert!(state.begin("settled", vec![], None));
    state.settle();
    state.unconfirmed("x");
    assert_eq!(state.snapshot().phase, SendPhase::Idle);
    assert_eq!(state.resend_payload(), None);

    // Restore -> Unconfirmed; dismiss clears it; dismiss while Sending is a no-op.
    state.restore("from a restart", "not resent");
    assert_eq!(state.snapshot().phase, SendPhase::Unconfirmed);
    assert_eq!(state.snapshot().text, "from a restart");
    state.dismiss();
    assert_eq!(state.snapshot().phase, SendPhase::Idle);

    assert!(state.begin("live", vec![], None));
    state.dismiss();
    assert_eq!(state.snapshot().phase, SendPhase::Sending);
    state.settle();
}
