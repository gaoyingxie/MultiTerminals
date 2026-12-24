//! Turn status lines derived from the chat transcript.
//!
//! A turn opens on a user row and ends before the next one. Row timestamps
//! bound its duration, while an agent-reported `duration_ms` on the user row
//! wins. Outcomes ride the transcript as notices: a stop notice interrupts,
//! an error row fails.

use gpui::prelude::*;
use gpui::{px, AnyElement};
use mt_gpui_ui::{h_stack, StatusDot, Tone};

use super::chrome::label;
use super::ChatView;
use super::state::{ChatMessage, MessageStatus, Role};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnPhase {
    Working,
    Done,
    Interrupted,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnStatus {
    /// Index of the user message that opened the turn.
    pub user_message_index: usize,
    pub started_at: i64,
    pub ended_at: i64,
    pub phase: TurnPhase,
}

impl TurnStatus {
    pub fn duration_ms(&self) -> i64 {
        self.ended_at.saturating_sub(self.started_at).max(0)
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// `12s` / `1m 9s` / `1h 5m 3s` — whole seconds, floored.
pub fn format_duration(ms: i64) -> String {
    let total_seconds = ms.max(0) / 1000;
    if total_seconds < 1 { return "<1s".to_string(); }
    if total_seconds < 60 { return format!("{total_seconds}s"); }
    let minutes = total_seconds / 60;
    let seconds = total_seconds % 60;
    if minutes < 60 { return format!("{minutes}m {seconds}s"); }
    format!("{}h {}m {seconds}s", minutes / 60, minutes % 60)
}

pub fn turn_duration(status: &TurnStatus) -> String {
    format_duration(status.duration_ms())
}

pub fn turn_status_label(status: &TurnStatus) -> String {
    let duration = turn_duration(status);
    match status.phase {
        TurnPhase::Working => format!("Working for {duration}"),
        TurnPhase::Interrupted => format!("Interrupted after {duration}"),
        TurnPhase::Failed => format!("Failed after {duration}"),
        TurnPhase::Done => format!("Worked for {duration}"),
    }
}

fn is_active(message: &ChatMessage) -> bool {
    message.status == MessageStatus::Streaming
        || message.tool.as_ref().is_some_and(|tool| tool.running)
}

fn is_failure_notice(message: &ChatMessage) -> bool {
    matches!(message.role, Role::System | Role::Assistant) && message.status == MessageStatus::Error
}

fn is_stop_notice(message: &ChatMessage) -> bool {
    message.role == Role::System && message.text.trim_start().starts_with("Stopped this turn")
}

/// One turn's status, or `None` when `user_index` is not a user row.
pub fn turn_status_at(messages: &[ChatMessage], user_index: usize, now: i64, live: bool) -> Option<TurnStatus> {
    let user = messages.get(user_index)?;
    if user.role != Role::User { return None; }
    let end = messages[user_index + 1..]
        .iter()
        .position(|message| message.role == Role::User)
        .map_or(messages.len(), |offset| user_index + 1 + offset);
    let segment = &messages[user_index..end];
    let is_last = end == messages.len();
    let working = segment.iter().any(is_active) || (is_last && live);
    let failed = segment.iter().any(is_failure_notice);
    let interrupted = segment.iter().any(is_stop_notice);
    let phase = if failed {
        TurnPhase::Failed
    } else if interrupted {
        TurnPhase::Interrupted
    } else if working {
        TurnPhase::Working
    } else {
        TurnPhase::Done
    };
    let started_at = user
        .timestamp_ms
        .filter(|t| *t > 0)
        .or_else(|| segment.iter().find_map(|m| m.timestamp_ms.filter(|t| *t > 0)))
        .unwrap_or(now);
    let ended_at = if working {
        now
    } else if let Some(ms) = user.duration_ms {
        started_at.saturating_add(ms.max(0))
    } else {
        let last = segment.last().and_then(|m| m.timestamp_ms).unwrap_or(started_at);
        started_at.max(last)
    };
    Some(TurnStatus { user_message_index: user_index, started_at, ended_at, phase })
}

/// One status per user row, in row order.
pub fn turn_statuses(messages: &[ChatMessage], now: i64, live: bool) -> Vec<TurnStatus> {
    messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.role == Role::User)
        .filter_map(|(index, _)| turn_status_at(messages, index, now, live))
        .collect()
}

pub fn has_working_turn(messages: &[ChatMessage], now: i64, live: bool) -> bool {
    turn_statuses(messages, now, live)
        .iter()
        .any(|status| status.phase == TurnPhase::Working)
}

impl ChatView {
    pub(super) fn render_turn_status(&self, status: &TurnStatus) -> AnyElement {
        let (theme, zoom) = (self.theme, self.zoom);
        let color = match status.phase {
            TurnPhase::Failed | TurnPhase::Interrupted => theme.danger.to_hsla(),
            TurnPhase::Working | TurnPhase::Done => theme.fg_faint.to_hsla(),
        };
        let mut line = h_stack(5.0 * zoom).items_center().mt(px(2.0 * zoom));
        if status.phase == TurnPhase::Working {
            line = line.child(StatusDot::tone(&theme, Tone::Accent).size(6.0));
        }
        line.child(label(theme.type_scale.base_sm, color, turn_status_label(status)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(text: &str) -> ChatMessage {
        ChatMessage::new(Role::User, text)
    }

    fn assistant(text: &str, at: i64) -> ChatMessage {
        ChatMessage::new(Role::Assistant, text).with_timestamp_ms(at)
    }

    #[test]
    fn duration_formats_below_seconds_and_up() {
        assert_eq!(format_duration(-500), "<1s");
        assert_eq!(format_duration(0), "<1s");
        assert_eq!(format_duration(400), "<1s");
        assert_eq!(format_duration(999), "<1s");
        assert_eq!(format_duration(1_000), "1s");
        assert_eq!(format_duration(59_900), "59s");
        assert_eq!(format_duration(60_000), "1m 0s");
        assert_eq!(format_duration(69_000), "1m 9s");
        assert_eq!(format_duration(3_600_000), "1h 0m 0s");
        assert_eq!(format_duration(3_903_000), "1h 5m 3s");
    }

    #[test]
    fn labels_name_the_phase_and_duration() {
        let status = |phase: TurnPhase| TurnStatus { user_message_index: 0, started_at: 1_000, ended_at: 5_000, phase };
        assert_eq!(turn_status_label(&status(TurnPhase::Working)), "Working for 4s");
        assert_eq!(turn_status_label(&status(TurnPhase::Done)), "Worked for 4s");
        assert_eq!(turn_status_label(&status(TurnPhase::Interrupted)), "Interrupted after 4s");
        assert_eq!(turn_status_label(&status(TurnPhase::Failed)), "Failed after 4s");
    }

    #[test]
    fn statuses_cover_working_done_duration_interrupted_failed_and_missing_stamps() {
        // Working while streaming, even without `live`.
        let working = vec![
            user("q").with_timestamp_ms(1_000),
            ChatMessage::new(Role::Assistant, "…").with_timestamp_ms(2_000).with_status(MessageStatus::Streaming),
        ];
        let statuses = turn_statuses(&working, 4_000, false);
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].user_message_index, 0);
        assert_eq!(statuses[0].phase, TurnPhase::Working);
        assert_eq!((statuses[0].started_at, statuses[0].ended_at), (1_000, 4_000));
        assert_eq!(turn_status_label(&statuses[0]), "Working for 3s");

        // `live` keeps the newest turn working before the first delta arrives.
        let waiting = vec![user("q").with_timestamp_ms(1_000)];
        let statuses = turn_statuses(&waiting, 2_500, true);
        assert_eq!(statuses[0].phase, TurnPhase::Working);
        assert_eq!(turn_status_label(&statuses[0]), "Working for 1s");
        assert!(has_working_turn(&waiting, 2_500, true));
        assert!(!has_working_turn(&waiting, 2_500, false));

        // The agent's duration wins over row timestamps.
        let reported = vec![
            user("q").with_timestamp_ms(1_000).with_duration_ms(12_000),
            assistant("a", 9_000),
        ];
        let statuses = turn_statuses(&reported, 99_000, false);
        assert_eq!(statuses[0].phase, TurnPhase::Done);
        assert_eq!((statuses[0].started_at, statuses[0].ended_at), (1_000, 13_000));
        assert_eq!(turn_status_label(&statuses[0]), "Worked for 12s");

        // Without a reported duration the last row timestamp bounds the turn.
        let bounded = vec![user("q").with_timestamp_ms(1_000), assistant("a", 4_500)];
        let statuses = turn_statuses(&bounded, 99_000, false);
        assert_eq!(statuses[0].phase, TurnPhase::Done);
        assert_eq!(statuses[0].ended_at, 4_500);
        assert_eq!(turn_status_label(&statuses[0]), "Worked for 3s");

        // Missing stamps fall back to now and still produce a label.
        let unstamped = vec![user("q"), assistant("a", 0)];
        let statuses = turn_statuses(&unstamped, 5_000, false);
        assert_eq!((statuses[0].started_at, statuses[0].ended_at), (5_000, 5_000));
        assert_eq!(turn_status_label(&statuses[0]), "Worked for <1s");
        let started_later = vec![
            user("q"),
            assistant("a", 2_000),
            ChatMessage::new(Role::Assistant, "b").with_timestamp_ms(4_600),
        ];
        let statuses = turn_statuses(&started_later, 9_000, false);
        assert_eq!(statuses[0].started_at, 2_000);
        assert_eq!(turn_status_label(&statuses[0]), "Worked for 2s");

        // Stop notice interrupts; system error fails; failure wins over interruption.
        let interrupted = vec![
            user("q").with_timestamp_ms(1_000),
            assistant("a", 2_000),
            ChatMessage::new(Role::System, "Stopped this turn.").with_timestamp_ms(4_000),
        ];
        let statuses = turn_statuses(&interrupted, 9_000, false);
        assert_eq!(statuses[0].phase, TurnPhase::Interrupted);
        assert_eq!(turn_status_label(&statuses[0]), "Interrupted after 3s");

        let failed = vec![
            user("q").with_timestamp_ms(1_000),
            ChatMessage::new(Role::System, "Error: boom").with_timestamp_ms(3_000).with_status(MessageStatus::Error),
        ];
        let statuses = turn_statuses(&failed, 9_000, false);
        assert_eq!(statuses[0].phase, TurnPhase::Failed);
        assert_eq!(turn_status_label(&statuses[0]), "Failed after 2s");

        let both = vec![
            user("q").with_timestamp_ms(1_000),
            ChatMessage::new(Role::System, "Stopped this turn.").with_timestamp_ms(2_000),
            ChatMessage::new(Role::System, "Error: boom").with_timestamp_ms(3_000).with_status(MessageStatus::Error),
        ];
        assert_eq!(turn_statuses(&both, 9_000, false)[0].phase, TurnPhase::Failed);
    }

    #[test]
    fn statuses_split_turns_on_user_rows() {
        let messages = vec![
            user("first").with_timestamp_ms(1_000).with_duration_ms(2_000),
            assistant("one", 2_000),
            user("second").with_timestamp_ms(5_000),
            assistant("two", 7_000),
        ];
        let statuses = turn_statuses(&messages, 8_000, false);
        assert_eq!(statuses.len(), 2);
        assert_eq!(statuses[0].user_message_index, 0);
        assert_eq!(statuses[0].duration_ms(), 2_000);
        assert_eq!(statuses[1].user_message_index, 2);
        assert_eq!(statuses[1].duration_ms(), 2_000);
    }
}
