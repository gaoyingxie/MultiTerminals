//! Turn status lines derived from the chat transcript.
//!
//! A turn opens on a non-steer user row and ends before the next non-steer user
//! row; mid-turn steer user rows stay inside the turn that opened them. Row
//! timestamps bound its duration, while an agent-reported `duration_ms` on the
//! user row wins. Outcomes ride the transcript as notices: a stop notice
//! interrupts, an error row fails. A turn is `Working` only while `live` is set.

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

/// Fixed header height shared by all turn phases so label/dot changes update in
/// place without changing the measured row height.
pub(super) const TURN_STATUS_HEIGHT: f32 = 16.0;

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

#[cfg(test)]
fn is_steer_user(message: &ChatMessage) -> bool {
    message.role == Role::User && message.steer
}

fn is_turn_opener(message: &ChatMessage) -> bool {
    message.role == Role::User && !message.steer
}

/// One turn's status, or `None` when `user_index` is not inside a turn's user segment.
/// Passing a steer user row resolves to the non-steer user row that opened its turn.
pub fn turn_status_at(messages: &[ChatMessage], user_index: usize, now: i64, live: bool) -> Option<TurnStatus> {
    let at = messages.get(user_index)?;
    if at.role != Role::User { return None; }
    let anchor = if at.steer {
        (0..user_index).rev().find(|&i| is_turn_opener(&messages[i]))?
    } else {
        user_index
    };
    let user = &messages[anchor];
    let end = messages[anchor + 1..]
        .iter()
        .position(|message| is_turn_opener(message))
        .map_or(messages.len(), |offset| anchor + 1 + offset);
    let segment = &messages[anchor..end];
    let is_last = end == messages.len();
    let working = live && (is_last || segment.iter().any(is_active));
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
    let duration = user.duration_ms.filter(|ms| *ms >= 0);
    let started = user
        .timestamp_ms
        .filter(|t| *t > 0)
        .or_else(|| segment.iter().find_map(|m| m.timestamp_ms.filter(|t| *t > 0)));
    let last_stamp = segment
        .iter()
        .rev()
        .find_map(|m| m.timestamp_ms.filter(|t| *t > 0));
    if started.is_none() && last_stamp.is_none() && duration.is_none() {
        return None;
    }
    let started_at = started.or(last_stamp).unwrap_or(now);
    let ended_at = if working {
        now
    } else if let Some(ms) = duration {
        started_at.saturating_add(ms)
    } else {
        let ended = last_stamp?;
        ended.max(started_at)
    };
    Some(TurnStatus { user_message_index: anchor, started_at, ended_at, phase })
}

/// One status per turn opener (non-steer user row), in row order.
pub fn turn_statuses(messages: &[ChatMessage], now: i64, live: bool) -> Vec<TurnStatus> {
    messages
        .iter()
        .enumerate()
        .filter(|(_, message)| is_turn_opener(message))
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
        let mut line = h_stack(5.0 * zoom)
            .h(px(TURN_STATUS_HEIGHT * zoom))
            .items_center();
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
    use crate::model::timeline::ChatToolState;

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
        // Streaming rows only mean Working while the session is live.
        let working = vec![
            user("q").with_timestamp_ms(1_000),
            ChatMessage::new(Role::Assistant, "…").with_timestamp_ms(2_000).with_status(MessageStatus::Streaming),
        ];
        let statuses = turn_statuses(&working, 4_000, true);
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].user_message_index, 0);
        assert_eq!(statuses[0].phase, TurnPhase::Working);
        assert_eq!((statuses[0].started_at, statuses[0].ended_at), (1_000, 4_000));
        assert_eq!(turn_status_label(&statuses[0]), "Working for 3s");
        let idle_statuses = turn_statuses(&working, 4_000, false);
        assert_eq!(idle_statuses[0].phase, TurnPhase::Done);
        assert!(!has_working_turn(&working, 4_000, false));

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

        // Missing stamps and no reported duration hide the status instead of faking <1s.
        let unstamped = vec![user("q"), assistant("a", 0)];
        assert!(turn_statuses(&unstamped, 5_000, false).is_empty());
        let duration_only = vec![user("q").with_duration_ms(4_200)];
        let statuses = turn_statuses(&duration_only, 9_000, false);
        assert_eq!(turn_status_label(&statuses[0]), "Worked for 4s");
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

    #[test]
    fn live_false_never_reports_working_for_leftover_streaming_or_running_tools() {
        let mut running_tool = ChatToolState::new("t1", "bash");
        running_tool.running = true;
        let messages = vec![
            user("q").with_timestamp_ms(1_000),
            ChatMessage::new(Role::Reasoning, "thinking").with_timestamp_ms(2_000).with_status(MessageStatus::Streaming),
            ChatMessage::new(Role::Tool, "Tool: bash").with_timestamp_ms(3_000).with_status(MessageStatus::Streaming).with_tool(running_tool),
            ChatMessage::new(Role::Assistant, "partial").with_timestamp_ms(4_000).with_status(MessageStatus::Streaming),
        ];
        let status = turn_status_at(&messages, 0, 10_000, false).expect("turn status");
        assert_ne!(status.phase, TurnPhase::Working);
        assert_eq!(status.phase, TurnPhase::Done);
        assert!(!has_working_turn(&messages, 10_000, false));

        // Non-last segment with leftover streaming must not turn Working when idle either.
        let mut two = messages.clone();
        two.push(user("second").with_timestamp_ms(20_000).with_duration_ms(1_000));
        assert!(!has_working_turn(&two, 30_000, false));
        for status in turn_statuses(&two, 30_000, false) {
            assert_ne!(status.phase, TurnPhase::Working);
        }

        // While live, the very same rows do count as Working.
        assert_eq!(turn_status_at(&messages, 0, 10_000, true).map(|s| s.phase), Some(TurnPhase::Working));
        assert!(has_working_turn(&messages, 10_000, true));
    }

    #[test]
    fn steer_user_rows_stay_inside_their_turn_without_premature_done() {
        let steer_row = user("steer now").with_timestamp_ms(3_000).with_steer(true);
        assert!(is_steer_user(&steer_row));
        let live_messages = vec![
            user("first").with_timestamp_ms(1_000),
            assistant("partial", 2_000),
            steer_row,
            ChatMessage::new(Role::Assistant, "more").with_timestamp_ms(4_000).with_status(MessageStatus::Streaming),
        ];
        let statuses = turn_statuses(&live_messages, 6_000, true);
        assert_eq!(statuses.len(), 1, "steer must not split into extra turn statuses: {statuses:?}");
        assert_eq!(statuses[0].user_message_index, 0);
        assert_eq!(statuses[0].phase, TurnPhase::Working);
        assert_eq!(turn_status_label(&statuses[0]), "Working for 5s");
        assert!(!turn_status_label(&statuses[0]).starts_with("Worked for"));

        // Resolving a steer row index (as display rows do at turn end) anchors to the opener.
        let via_steer = turn_status_at(&live_messages, 2, 6_000, true).expect("steer resolves to opener turn");
        assert_eq!(via_steer.user_message_index, 0);
        assert_eq!(via_steer.phase, TurnPhase::Working);

        // Once the turn settles, one Done status appears for the opener and none on the steer row.
        let mut done_messages = live_messages.clone();
        for row in &mut done_messages {
            if row.status == MessageStatus::Streaming { row.status = MessageStatus::Complete; }
        }
        done_messages[0].duration_ms = Some(5_000);
        let done_statuses = turn_statuses(&done_messages, 20_000, false);
        assert_eq!(done_statuses.len(), 1);
        assert_eq!(done_statuses[0].user_message_index, 0);
        assert_eq!(done_statuses[0].phase, TurnPhase::Done);
        assert_eq!(done_statuses[0].duration_ms(), 5_000);
        assert_eq!(turn_status_label(&done_statuses[0]), "Worked for 5s");
        let steer_end = turn_status_at(&done_messages, 2, 20_000, false).expect("steer maps to opener");
        assert_eq!(steer_end.user_message_index, 0);
        assert_eq!(steer_end.duration_ms(), 5_000);
        assert!(!has_working_turn(&done_messages, 20_000, false));
    }
}
