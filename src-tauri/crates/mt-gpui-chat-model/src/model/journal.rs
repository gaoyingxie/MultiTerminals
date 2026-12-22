//! Journal poller and read-only Pi terminal follower state.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JournalRead { pub lines: Vec<String>, pub next_offset: u64, pub reset: bool }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalPoller { session_id: String, offset: u64 }

impl JournalPoller {
    pub fn new(session_id: impl Into<String>) -> Self { Self { session_id: session_id.into(), offset: 0 } }
    pub fn current(&self) -> &str { &self.session_id }
    pub fn position(&self) -> u64 { self.offset }
    pub fn is_following(&self) -> bool { !self.session_id.is_empty() }
    pub fn timed_out(&mut self) -> JournalRead { JournalRead { lines: Vec::new(), next_offset: self.offset, reset: false } }
    pub fn apply(&mut self, read: JournalRead) -> JournalRead {
        if read.reset { self.offset = 0; return JournalRead { lines: Vec::new(), next_offset: 0, reset: true }; }
        self.offset = read.next_offset;
        read
    }
    pub fn poll(&mut self, read: JournalRead) -> Vec<String> { self.apply(read).lines }
    pub fn follow(&mut self, session_id: impl Into<String>) { self.session_id = session_id.into(); self.offset = 0; }
    pub fn close(&mut self) { self.session_id.clear(); self.offset = 0; }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FollowState {
    pub following: bool,
    pub session_id: String,
    pub offset: u64,
    pub seen_seq: Vec<u64>,
    pub snapshot_seq: Option<u64>,
}

impl FollowState {
    pub fn new() -> Self { Self::default() }
    pub fn follow(&mut self, session_id: impl Into<String>) {
        let id = session_id.into();
        if self.session_id != id { self.session_id = id; self.offset = 0; self.seen_seq.clear(); self.snapshot_seq = None; }
        self.following = true;
    }
    pub fn close(&mut self) { *self = Self::default(); }
    pub fn position(&self) -> u64 { self.offset }

    pub fn apply(&mut self, read: JournalRead) -> Vec<Value> {
        if read.reset { self.offset = 0; self.seen_seq.clear(); self.snapshot_seq = None; return Vec::new(); }
        self.offset = read.next_offset;
        read.lines.iter().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|r| self.accept_record(r)).collect()
    }

    fn accept_record(&mut self, record: &Value) -> bool {
        let seq = record.get("seq").and_then(Value::as_u64);
        if record.get("type").and_then(Value::as_str) == Some("snapshot") {
            if let Some(s) = seq {
                if self.snapshot_seq.is_some_and(|f| s <= f) { return false; }
                self.snapshot_seq = Some(s);
                self.seen_seq.retain(|seen| *seen > s);
            }
            return true;
        }
        if let (Some(s), Some(f)) = (seq, self.snapshot_seq) { if s <= f { return false; } }
        match seq {
            Some(s) if self.seen_seq.contains(&s) => false,
            Some(s) => { self.seen_seq.push(s); true }
            None => true,
        }
    }
}

pub fn record_matches_session(record: &Value, session_id: &str) -> bool {
    !session_id.is_empty() && record.get("sessionId").and_then(Value::as_str).is_none_or(|id| id == session_id)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn poller_advances_only_on_whole_lines() {
        let mut poller = JournalPoller::new("s1");
        assert_eq!(poller.current(), "s1");
        assert_eq!(poller.position(), 0);
        let read = poller.apply(JournalRead {
            lines: vec!["a".into(), "b".into()],
            next_offset: 7,
            reset: false,
        });
        assert_eq!(read.lines, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(poller.position(), 7);
        // A poll that returns nothing must not move the offset.
        let empty = poller.apply(JournalRead {
            lines: Vec::new(),
            next_offset: 7,
            reset: false,
        });
        assert!(empty.lines.is_empty());
        assert_eq!(poller.position(), 7);
    }

    #[test]
    fn timed_out_read_keeps_position_and_answers_nothing() {
        let mut poller = JournalPoller::new("s1");
        poller.apply(JournalRead { lines: vec!["x".into()], next_offset: 5, reset: false });
        let read = poller.timed_out();
        assert!(read.lines.is_empty());
        assert_eq!(read.next_offset, 5);
        assert!(!read.reset);
        assert_eq!(poller.position(), 5);
    }

    #[test]
    fn reset_drops_lines_and_restarts_at_zero() {
        let mut poller = JournalPoller::new("s1");
        poller.apply(JournalRead { lines: vec!["x".into()], next_offset: 9, reset: false });
        let read = poller.apply(JournalRead {
            lines: vec!["stale".into()],
            next_offset: 0,
            reset: true,
        });
        assert!(read.lines.is_empty());
        assert!(read.reset);
        assert_eq!(read.next_offset, 0);
        assert_eq!(poller.position(), 0);
    }

    #[test]
    fn poll_hides_reset_and_follow_restarts() {
        let mut poller = JournalPoller::new("s1");
        let lines = poller.poll(JournalRead {
            lines: vec!["one".into()],
            next_offset: 4,
            reset: false,
        });
        assert_eq!(lines, vec!["one".to_string()]);
        poller.follow("s2");
        assert_eq!(poller.current(), "s2");
        assert_eq!(poller.position(), 0);
        poller.apply(JournalRead { lines: vec!["a".into()], next_offset: 2, reset: false });
        poller.close();
        assert!(!poller.is_following());
        assert_eq!(poller.position(), 0);
    }

    #[test]
    fn follow_state_parses_lines_and_skips_broken_ones() {
        let mut state = FollowState::new();
        state.follow("s1");
        assert!(state.following);
        let lines = vec![
            "not json".to_string(),
            json!({"seq": 2, "type": "message", "text": "hi"}).to_string(),
            json!({"seq": 3, "type": "message", "text": "there"}).to_string(),
        ];
        let out = state.apply(JournalRead { lines, next_offset: 30, reset: false });
        assert_eq!(out.len(), 2);
        assert_eq!(state.position(), 30);
    }

    #[test]
    fn follow_state_suppresses_duplicate_sequences() {
        let mut state = FollowState::new();
        state.follow("s1");
        let record = json!({"seq": 4, "type": "message"}).to_string();
        let out = state.apply(JournalRead { lines: vec![record.clone()], next_offset: 10, reset: false });
        assert_eq!(out.len(), 1);
        let out = state.apply(JournalRead { lines: vec![record], next_offset: 20, reset: false });
        assert!(out.is_empty());
        assert_eq!(state.position(), 20);
    }

    #[test]
    fn snapshot_replaces_older_seen_and_bumps_floor() {
        let mut state = FollowState::new();
        state.follow("s1");
        state.apply(JournalRead {
            lines: vec![json!({"seq": 3, "type": "message"}).to_string()],
            next_offset: 1,
            reset: false,
        });
        let snapshot = json!({"seq": 10, "type": "snapshot"}).to_string();
        let old = json!({"seq": 3, "type": "message"}).to_string();
        let newer = json!({"seq": 11, "type": "message"}).to_string();
        let out = state.apply(JournalRead {
            lines: vec![snapshot, old, newer],
            next_offset: 2,
            reset: false,
        });
        assert_eq!(out.len(), 2);
        assert_eq!(state.snapshot_seq, Some(10));
        assert_eq!(out[1]["seq"], 11);
    }

    #[test]
    fn reset_clears_dedupe_and_snapshot() {
        let mut state = FollowState::new();
        state.follow("s1");
        state.apply(JournalRead {
            lines: vec![json!({"seq": 1, "type": "snapshot"}).to_string()],
            next_offset: 5,
            reset: false,
        });
        let out = state.apply(JournalRead { lines: vec!["x".into()], next_offset: 0, reset: true });
        assert!(out.is_empty());
        assert_eq!(state.position(), 0);
        assert_eq!(state.snapshot_seq, None);
        // The same seq is accepted again after a reset.
        let out = state.apply(JournalRead {
            lines: vec![json!({"seq": 1, "type": "message"}).to_string()],
            next_offset: 6,
            reset: false,
        });
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn follow_switching_session_resets_offset_and_dedupe() {
        let mut state = FollowState::new();
        state.follow("s1");
        state.apply(JournalRead {
            lines: vec![json!({"seq": 1, "type": "message"}).to_string()],
            next_offset: 8,
            reset: false,
        });
        state.follow("s2");
        assert_eq!(state.position(), 0);
        assert!(state.seen_seq.is_empty());
        // Re-following the same session keeps its position.
        state.apply(JournalRead { lines: vec![json!({"seq": 1}).to_string()], next_offset: 12, reset: false });
        state.follow("s2");
        assert_eq!(state.position(), 12);
        state.close();
        assert!(!state.following);
        assert!(state.position() == 0 && state.seen_seq.is_empty());
    }

    #[test]
    fn record_session_filter_accepts_untagged_but_rejects_other() {
        assert!(record_matches_session(&json!({"type": "x"}), "s1"));
        assert!(record_matches_session(&json!({"sessionId": "s1"}), "s1"));
        assert!(!record_matches_session(&json!({"sessionId": "s2"}), "s1"));
        assert!(!record_matches_session(&json!({"type": "x"}), ""));
    }

    #[test]
    fn records_without_seq_are_never_suppressed() {
        let mut state = FollowState::new();
        state.follow("s1");
        let line = json!({"type": "message", "text": "same"}).to_string();
        assert_eq!(state.apply(JournalRead { lines: vec![line.clone()], next_offset: 1, reset: false }).len(), 1);
        assert_eq!(state.apply(JournalRead { lines: vec![line], next_offset: 2, reset: false }).len(), 1);
    }

    #[test]
    fn journal_snapshot_fixture_converts_to_transcript_rows() {
        use crate::model::persist::records_to_messages;
        use crate::model::types::JournalRecord;
        let snapshot = json!({
            "seq": 1,
            "type": "snapshot",
            "sessionId": "sess-1",
            "entries": [
                {"type": "message", "message": {"role": "user", "content": "first question"}},
                {"type": "message", "message": {"role": "assistant", "content": [{"type": "text", "text": "first answer"}]}},
            ]
        });
        let mut state = FollowState::new();
        state.follow("sess-1");
        let records = state.apply(JournalRead {
            lines: vec![snapshot.to_string()],
            next_offset: 200,
            reset: false,
        });
        assert_eq!(records.len(), 1);
        assert!(record_matches_session(&records[0], "sess-1"));
        let entries = records[0].get("entries").unwrap().as_array().unwrap();
        let mut journal = Vec::new();
        for entry in entries {
            let mut row = JournalRecord::new("message");
            row.fields.insert("message".into(), entry["message"].clone());
            journal.push(row);
        }
        let messages = records_to_messages(&journal);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].text, "first question");
        assert_eq!(messages[1].text, "first answer");
        // A duplicate snapshot seq is suppressed by the follow state.
        let duplicate = state.apply(JournalRead {
            lines: vec![snapshot.to_string()],
            next_offset: 210,
            reset: false,
        });
        assert!(duplicate.is_empty());
    }
}
