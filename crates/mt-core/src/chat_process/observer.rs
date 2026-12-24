use mt_host::agent_wire::{decode_wire_record, NormalizedTurnEvent, TurnStopReason};
use serde_json::Value;

use super::{Agent, Status};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RecordObservation {
    None,
    TurnStarted,
    AssistantText(String),
    ApprovalRequested(Option<String>),
    TurnError(String),
    TurnRecovered,
    TurnSettled {
        aborted: bool,
    },
    TurnEnded {
        is_error: bool,
        result_text: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TurnEndOutcome {
    pub(super) is_error: bool,
    pub(super) final_text: String,
    pub(super) hit_limit_in_turn: bool,
}

/// Fold normalized wire events into the coarse orchestration signal tracked by [`Status`].
pub(super) fn observe_events(events: &[NormalizedTurnEvent]) -> RecordObservation {
    let mut best = RecordObservation::None;
    for event in events {
        let obs = match event {
            NormalizedTurnEvent::TurnEnded { will_retry: true, .. } => RecordObservation::None,
            NormalizedTurnEvent::TurnEnded {
                stop_reason,
                result_text,
                error,
                will_retry: false,
            } => RecordObservation::TurnEnded {
                is_error: *stop_reason != TurnStopReason::Completed,
                result_text: result_text.clone().or_else(|| error.clone()),
            },
            NormalizedTurnEvent::TurnSettled { aborted } => {
                RecordObservation::TurnSettled { aborted: *aborted }
            }
            NormalizedTurnEvent::ApprovalRequested(approval) if approval.is_approval_pause => {
                RecordObservation::ApprovalRequested(approval.tool_name.clone())
            }
            NormalizedTurnEvent::TurnError { will_retry: true, .. } => RecordObservation::None,
            NormalizedTurnEvent::TurnError { message, .. } => {
                RecordObservation::TurnError(message.clone())
            }
            NormalizedTurnEvent::TurnRecovered => RecordObservation::TurnRecovered,
            NormalizedTurnEvent::AssistantMessage { text, .. } => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    RecordObservation::None
                } else {
                    RecordObservation::AssistantText(trimmed.to_string())
                }
            }
            NormalizedTurnEvent::TurnStarted { .. } => RecordObservation::TurnStarted,
            _ => RecordObservation::None,
        };
        if !matches!(obs, RecordObservation::None) {
            best = obs;
            if matches!(
                best,
                RecordObservation::TurnEnded { .. }
                    | RecordObservation::TurnSettled { .. }
                    | RecordObservation::ApprovalRequested(_)
                    | RecordObservation::TurnError(_)
            ) {
                break;
            }
        }
    }
    best
}

/// Pi's interactive extension UI request (`select`/`confirm`/`input`/`editor` with an `id`) blocks the CLI waiting for a matching `extension_ui_response`, so it is an approval pause just like Claude's `control_request` and Codex's JSON-RPC server request.
pub(super) fn pi_ui_request_method(record: &Value) -> Option<&str> {
    if record.get("type").and_then(Value::as_str) != Some("extension_ui_request") {
        return None;
    }
    if record.get("id").is_none_or(Value::is_null) {
        return None;
    }
    record
        .get("method")
        .and_then(Value::as_str)
        .filter(|method| matches!(*method, "select" | "confirm" | "input" | "editor"))
}

/// Pure protocol observer shared by `read_records` and unit tests.
///
/// Tracks only the coarse orchestration signals (turn start, assistant text snapshot for
/// implicit-done fallback, Claude and Codex approval pauses, turn errors/recoveries, and
/// full turn completion).
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn observe_record(agent: Agent, record: &Value) -> RecordObservation {
    if agent == Agent::Pi {
        if let Some(method) = pi_ui_request_method(record) {
            return RecordObservation::ApprovalRequested(Some(method.to_string()));
        }
    }
    observe_events(&decode_wire_record(agent, record))
}

pub(super) fn apply_observation_to_status(
    status: &mut Status,
    observation: RecordObservation,
) -> Option<TurnEndOutcome> {
    match observation {
        RecordObservation::None | RecordObservation::ApprovalRequested(_) => None,
        RecordObservation::TurnStarted => {
            status.working = true;
            status.turn_active = true;
            status.pending_control_request = None;
            status.usage_limit_hit_in_turn = false;
            status.last_turn_error = None;
            None
        }
        RecordObservation::AssistantText(text) => {
            status.working = true;
            status.turn_active = true;
            status.last_assistant_text = text;
            status.pending_control_request = None;
            status.last_turn_error = None;
            None
        }
        RecordObservation::TurnError(err) => {
            status.last_turn_error = Some(err);
            None
        }
        RecordObservation::TurnRecovered => {
            status.last_turn_error = None;
            None
        }
        RecordObservation::TurnSettled { aborted } => {
            if !status.working {
                return None;
            }
            status.working = false;
            status.turn_active = false;
            status.pending_control_request = None;
            let hit_limit_in_turn =
                std::mem::replace(&mut status.usage_limit_hit_in_turn, false);
            let turn_error = status.last_turn_error.take();
            let is_error = aborted || turn_error.is_some();
            let final_text = if is_error {
                turn_error.unwrap_or_else(|| {
                    if aborted {
                        "The turn was aborted.".to_string()
                    } else {
                        status.last_assistant_text.clone()
                    }
                })
            } else {
                status.last_assistant_text.clone()
            };
            Some(TurnEndOutcome {
                is_error,
                final_text,
                hit_limit_in_turn,
            })
        }
        RecordObservation::TurnEnded {
            is_error,
            result_text,
        } => {
            status.working = false;
            status.turn_active = false;
            status.pending_control_request = None;
            let hit_limit_in_turn =
                std::mem::replace(&mut status.usage_limit_hit_in_turn, false);
            let turn_error = status.last_turn_error.take();
            let effective_error = is_error || turn_error.is_some();
            let final_text = if effective_error {
                result_text
                    .or(turn_error)
                    .unwrap_or_else(|| status.last_assistant_text.clone())
            } else {
                result_text.unwrap_or_else(|| status.last_assistant_text.clone())
            };
            Some(TurnEndOutcome {
                is_error: effective_error,
                final_text,
                hit_limit_in_turn,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_api_error_turn_end_reports_failure_not_implicit_completion() {
        let mut status = Status::default();
        assert_eq!(
            apply_observation_to_status(
                &mut status,
                observe_record(Agent::Pi, &serde_json::json!({ "type": "agent_start" }))
            ),
            None
        );
        assert_eq!(
            apply_observation_to_status(
                &mut status,
                observe_record(
                    Agent::Pi,
                    &serde_json::json!({
                        "type": "message_end",
                        "message": {
                            "role": "assistant",
                            "stopReason": "toolUse",
                            "content": [{ "type": "text", "text": "Inspecting files..." }]
                        }
                    })
                )
            ),
            None
        );
        assert_eq!(
            apply_observation_to_status(
                &mut status,
                observe_record(
                    Agent::Pi,
                    &serde_json::json!({
                        "type": "message_end",
                        "message": {
                            "role": "assistant",
                            "stopReason": "error",
                            "errorMessage": "400 Bad Request: invalid_request_error",
                            "content": []
                        }
                    })
                )
            ),
            None
        );
        assert_eq!(
            apply_observation_to_status(
                &mut status,
                observe_record(
                    Agent::Pi,
                    &serde_json::json!({
                        "type": "turn_end",
                        "message": {
                            "role": "assistant",
                            "stopReason": "error",
                            "errorMessage": "400 Bad Request: invalid_request_error",
                            "content": []
                        }
                    })
                )
            ),
            None
        );
        let outcome = apply_observation_to_status(
            &mut status,
            observe_record(
                Agent::Pi,
                &serde_json::json!({
                    "type": "agent_end",
                    "willRetry": false,
                    "messages": [
                        { "role": "user", "content": "fix bug" },
                        { "role": "assistant", "stopReason": "toolUse", "content": [{ "type": "text", "text": "Inspecting files..." }] },
                        { "role": "assistant", "stopReason": "error", "errorMessage": "400 Bad Request: invalid_request_error", "content": [] }
                    ]
                }),
            ),
        )
        .expect("agent_end must terminate turn");
        assert!(outcome.is_error, "error assistant turn must fail, not complete");
        assert_eq!(outcome.final_text, "400 Bad Request: invalid_request_error");
        // Trailing `agent_settled` after `agent_end` already ended the turn must be a no-op.
        assert_eq!(
            apply_observation_to_status(
                &mut status,
                observe_record(
                    Agent::Pi,
                    &serde_json::json!({ "type": "agent_settled", "aborted": false })
                )
            ),
            None
        );
    }

    #[test]
    fn pi_auto_retry_recovery_does_not_fail_early_and_succeeds_after_retry() {
        let mut status = Status::default();
        assert_eq!(
            apply_observation_to_status(
                &mut status,
                observe_record(Agent::Pi, &serde_json::json!({ "type": "agent_start" }))
            ),
            None
        );
        assert_eq!(
            apply_observation_to_status(
                &mut status,
                observe_record(
                    Agent::Pi,
                    &serde_json::json!({
                        "type": "turn_end",
                        "message": {
                            "role": "assistant",
                            "stopReason": "error",
                            "errorMessage": "upstream_stream_incomplete"
                        }
                    })
                )
            ),
            None
        );
        // Intermediate `agent_end` with `willRetry: true` must NOT finish or fail the worker.
        assert_eq!(
            apply_observation_to_status(
                &mut status,
                observe_record(
                    Agent::Pi,
                    &serde_json::json!({
                        "type": "agent_end",
                        "willRetry": true,
                        "messages": [
                            { "role": "assistant", "stopReason": "error", "errorMessage": "upstream_stream_incomplete" }
                        ]
                    })
                )
            ),
            None
        );
        assert!(status.working, "worker must stay working while Pi auto-retries");

        // Retry succeeds with normal assistant reply.
        assert_eq!(
            apply_observation_to_status(
                &mut status,
                observe_record(Agent::Pi, &serde_json::json!({ "type": "agent_start" }))
            ),
            None
        );
        assert_eq!(
            apply_observation_to_status(
                &mut status,
                observe_record(
                    Agent::Pi,
                    &serde_json::json!({
                        "type": "message_end",
                        "message": {
                            "role": "assistant",
                            "stopReason": "stop",
                            "content": [{ "type": "text", "text": "Recovered and completed." }]
                        }
                    })
                )
            ),
            None
        );
        assert_eq!(
            apply_observation_to_status(
                &mut status,
                observe_record(
                    Agent::Pi,
                    &serde_json::json!({ "type": "auto_retry_end", "success": true })
                )
            ),
            None
        );
        let outcome = apply_observation_to_status(
            &mut status,
            observe_record(
                Agent::Pi,
                &serde_json::json!({
                    "type": "agent_end",
                    "willRetry": false,
                    "messages": [
                        { "role": "assistant", "stopReason": "stop", "content": [{ "type": "text", "text": "Recovered and completed." }] }
                    ]
                }),
            ),
        )
        .expect("final agent_end terminates turn");
        assert!(!outcome.is_error, "recovered auto-retry must succeed");
        assert_eq!(outcome.final_text, "Recovered and completed.");
    }

    #[test]
    fn pi_turn_error_without_messages_in_agent_end_still_fails() {
        let mut status = Status::default();
        apply_observation_to_status(
            &mut status,
            observe_record(Agent::Pi, &serde_json::json!({ "type": "agent_start" })),
        );
        apply_observation_to_status(
            &mut status,
            observe_record(
                Agent::Pi,
                &serde_json::json!({
                    "type": "turn_end",
                    "message": {
                        "role": "assistant",
                        "stopReason": "error",
                        "errorMessage": "502 Bad Gateway"
                    }
                }),
            ),
        );
        let outcome = apply_observation_to_status(
            &mut status,
            observe_record(Agent::Pi, &serde_json::json!({ "type": "agent_end" })),
        )
        .expect("agent_end terminates turn");
        assert!(outcome.is_error);
        assert_eq!(outcome.final_text, "502 Bad Gateway");
    }

    #[test]
    fn pi_aborted_retry_settling_without_second_agent_end_fails() {
        let mut status = Status::default();
        apply_observation_to_status(
            &mut status,
            observe_record(Agent::Pi, &serde_json::json!({ "type": "agent_start" })),
        );
        apply_observation_to_status(
            &mut status,
            observe_record(
                Agent::Pi,
                &serde_json::json!({
                    "type": "agent_end",
                    "willRetry": true,
                    "messages": [{ "role": "assistant", "stopReason": "error", "errorMessage": "502 Bad Gateway" }]
                }),
            ),
        );
        apply_observation_to_status(
            &mut status,
            observe_record(
                Agent::Pi,
                &serde_json::json!({
                    "type": "auto_retry_end",
                    "success": false,
                    "finalError": "502 Bad Gateway (retries exhausted)"
                }),
            ),
        );
        let outcome = apply_observation_to_status(
            &mut status,
            observe_record(
                Agent::Pi,
                &serde_json::json!({ "type": "agent_settled", "aborted": false }),
            ),
        )
        .expect("agent_settled closes pending working turn");
        assert!(outcome.is_error);
        assert_eq!(outcome.final_text, "502 Bad Gateway (retries exhausted)");
    }

    #[test]
    fn pi_prompt_response_failure_and_claude_error_subtype_report_turn_error() {
        assert_eq!(
            observe_record(
                Agent::Pi,
                &serde_json::json!({
                    "type": "response",
                    "command": "prompt",
                    "success": false,
                    "error": "HTTP 400 invalid model"
                })
            ),
            RecordObservation::TurnEnded {
                is_error: true,
                result_text: Some("HTTP 400 invalid model".into()),
            }
        );
        assert_eq!(
            observe_record(
                Agent::Claude,
                &serde_json::json!({
                    "type": "result",
                    "subtype": "error_during_execution",
                    "result": "502 upstream error"
                })
            ),
            RecordObservation::TurnEnded {
                is_error: true,
                result_text: Some("502 upstream error".into()),
            }
        );
    }
}
