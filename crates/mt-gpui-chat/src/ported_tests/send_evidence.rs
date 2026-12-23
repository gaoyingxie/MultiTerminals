//! Ported from `tests/test-chat-send-evidence.ts`.

use std::collections::HashSet;

use serde_json::json;

use crate::model::delivery::{
    claude_lifecycle_evidence, claude_result_uuids, claude_transcript_ids, codex_rollout_ids,
    pi_disposition_evidence, reconcile_attempts, unanswered_note, unproven_after_restart_note,
    AttemptState, SendAttempt, SendEvidenceKind,
};

fn attempt(id: &str, state: AttemptState) -> SendAttempt {
    SendAttempt {
        id: id.to_string(),
        text: id.to_string(),
        state,
        note: String::new(),
        at: 1,
    }
}

#[test]
fn claude_lifecycle_frames_and_unknown_states() {
    assert_eq!(claude_lifecycle_evidence("started"), Some(SendEvidenceKind::Taken));
    assert_eq!(claude_lifecycle_evidence("queued"), Some(SendEvidenceKind::Queued));
    assert_eq!(claude_lifecycle_evidence("cancelled"), Some(SendEvidenceKind::Refused));
    assert_eq!(claude_lifecycle_evidence("discarded"), Some(SendEvidenceKind::Refused));
    assert_eq!(claude_lifecycle_evidence("refused"), Some(SendEvidenceKind::Refused));

    // Unknown state is never an answer.
    assert_eq!(claude_lifecycle_evidence("teleported"), None);
    assert_eq!(claude_lifecycle_evidence(""), None);
}

#[test]
fn claude_result_uuids_handles_both_casings_and_filters_invalid_entries() {
    assert_eq!(
        claude_result_uuids(&json!({ "user_message_uuids": ["u1", "u2", "", 3] })),
        vec!["u1", "u2"]
    );
    assert_eq!(
        claude_result_uuids(&json!({ "userMessageUuids": ["u1"] })),
        vec!["u1"]
    );
    assert!(claude_result_uuids(&json!({})).is_empty());
    assert!(claude_result_uuids(&json!(null)).is_empty());
}

#[test]
fn pi_disposition_maps_known_values_and_rejects_unknown() {
    assert_eq!(pi_disposition_evidence("started"), Some(SendEvidenceKind::Taken));
    assert_eq!(pi_disposition_evidence("queued"), Some(SendEvidenceKind::Queued));
    assert_eq!(pi_disposition_evidence("something else"), None);
    assert_eq!(pi_disposition_evidence(""), None);
}

#[test]
fn claude_transcript_proves_only_top_level_uuids() {
    let jsonl = [
        r#"{"uuid":"u1","type":"user"}"#,
        "",
        "not json",
        r#"{"uuid":"u2","type":"assistant"}"#,
        r#"{"type":"user","attachment":{"type":"queued_command","prompt":"absorbed"}}"#,
    ]
    .join("\n");
    let ids = claude_transcript_ids(&jsonl);
    assert!(ids.contains("u1"));
    assert!(ids.contains("u2"));
    assert!(!ids.contains("u3"));
}

#[test]
fn codex_rollout_proves_only_client_ids() {
    let jsonl = [
        r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"userMessage","client_id":"c1"}}}"#,
        r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"userMessage","clientId":"c2"}}}"#,
        r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"assistantMessage","id":"x"}}}"#,
        r#"{"type":"turn_context","payload":{}}"#,
    ]
    .join("\n");
    let ids = codex_rollout_ids(&jsonl);
    assert!(ids.contains("c1"));
    assert!(ids.contains("c2"));
    assert_eq!(ids.len(), 2);
}

#[test]
fn reconcile_attempts_settles_proven_and_sent_drops_failed_and_keeps_unconfirmed() {
    let proven: HashSet<String> = ["u1".to_string()].into_iter().collect();
    let report = reconcile_attempts(
        &[
            attempt("u1", AttemptState::Pending),
            attempt("u2", AttemptState::Pending),
            attempt("u3", AttemptState::Failed),
            attempt("u4", AttemptState::Sent),
        ],
        &proven,
    );
    assert_eq!(
        report.settled.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        vec!["u1", "u4"]
    );
    assert_eq!(
        report
            .unconfirmed
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec!["u2"]
    );

    // Failed record is dropped even if stray id is in proven.
    let dropped = reconcile_attempts(&[attempt("u1", AttemptState::Failed)], &proven);
    assert!(dropped.settled.is_empty());
    assert!(dropped.unconfirmed.is_empty());

    // Nothing to prove leaves everything pending/unconfirmed as unconfirmed.
    let none_proven = reconcile_attempts(
        &[
            attempt("u1", AttemptState::Pending),
            attempt("u2", AttemptState::Unconfirmed),
        ],
        &HashSet::new(),
    );
    assert_eq!(
        none_proven
            .unconfirmed
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec!["u1", "u2"]
    );
}

#[test]
fn wording_says_message_was_not_resent() {
    assert!(unanswered_note("claude").contains("not resent"));
    assert!(unproven_after_restart_note("pi").contains("restarted"));
    assert!(unproven_after_restart_note("codex").contains("Codex"));
}
