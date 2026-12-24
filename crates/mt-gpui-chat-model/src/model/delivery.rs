//! The delivery ledger: outbound sends, agent proof, held queue rows, and restart reconciliation.

use std::collections::{BTreeSet, HashSet};

use serde_json::{json, Map, Value};

use super::types::ChatImage;
use super::util::obj_str;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendPhase { Idle, Sending, Failed, Unconfirmed }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendSnapshot { pub phase: SendPhase, pub text: String, pub error: String }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendPayload { pub text: String, pub images: Vec<ChatImage>, pub editing: Option<usize> }

#[derive(Debug, Clone)]
pub struct SendState {
    phase: SendPhase,
    text: String,
    images: Vec<ChatImage>,
    editing: Option<usize>,
    error: String,
}

impl Default for SendState {
    fn default() -> Self { Self::new() }
}

impl SendState {
    pub fn new() -> Self {
        Self { phase: SendPhase::Idle, text: String::new(), images: Vec::new(), editing: None, error: String::new() }
    }
    pub fn snapshot(&self) -> SendSnapshot {
        SendSnapshot { phase: self.phase, text: self.text.clone(), error: self.error.clone() }
    }
    pub fn begin(&mut self, text: impl Into<String>, images: Vec<ChatImage>, editing: Option<usize>) -> bool {
        if self.phase == SendPhase::Sending { return false; }
        self.text = text.into();
        self.images = images;
        self.editing = editing;
        self.phase = SendPhase::Sending;
        self.error.clear();
        true
    }
    pub fn settle(&mut self) {
        *self = Self::new();
    }
    pub fn fail(&mut self, error: impl Into<String>) {
        if self.phase == SendPhase::Sending { self.phase = SendPhase::Failed; self.error = error.into(); }
    }
    pub fn unconfirmed(&mut self, note: impl Into<String>) {
        if self.phase == SendPhase::Sending { self.phase = SendPhase::Unconfirmed; self.error = note.into(); }
    }
    pub fn restore(&mut self, text: impl Into<String>, note: impl Into<String>) {
        self.phase = SendPhase::Unconfirmed;
        self.text = text.into();
        self.images.clear();
        self.editing = None;
        self.error = note.into();
    }
    pub fn dismiss(&mut self) {
        if matches!(self.phase, SendPhase::Failed | SendPhase::Unconfirmed) { self.settle(); }
    }
    fn take_for_phase(&mut self, expected: SendPhase) -> Option<SendPayload> {
        if self.phase != expected || (self.text.is_empty() && self.images.is_empty()) { return None; }
        self.phase = SendPhase::Sending;
        self.error.clear();
        Some(SendPayload { text: self.text.clone(), images: self.images.clone(), editing: self.editing })
    }
    pub fn retry_payload(&mut self) -> Option<SendPayload> { self.take_for_phase(SendPhase::Failed) }
    pub fn retry(&mut self) -> Option<String> { self.retry_payload().map(|p| p.text) }
    pub fn resend_payload(&mut self) -> Option<SendPayload> { self.take_for_phase(SendPhase::Unconfirmed) }
}

pub const LEDGER_VERSION: u32 = 1;
pub const SETTLE_TIMEOUT_MS: u64 = 30_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptState { Pending, Sent, Failed, Unconfirmed }

impl AttemptState {
    pub fn as_str(self) -> &'static str {
        match self { Self::Pending => "pending", Self::Sent => "sent", Self::Failed => "failed", Self::Unconfirmed => "unconfirmed" }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value { "pending" => Some(Self::Pending), "sent" => Some(Self::Sent), "failed" => Some(Self::Failed), "unconfirmed" => Some(Self::Unconfirmed), _ => None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendAttempt { pub id: String, pub text: String, pub state: AttemptState, pub note: String, pub at: u64 }

impl SendAttempt {
    pub fn new(id: impl Into<String>, text: impl Into<String>, at: u64) -> Self {
        Self { id: id.into(), text: text.into(), state: AttemptState::Pending, note: String::new(), at }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldRow { pub id: String, pub text: String, pub images: Vec<ChatImage>, pub at: u64 }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuePauseReason { Failed, Restarted }

impl QueuePauseReason {
    pub fn as_str(self) -> &'static str { match self { Self::Failed => "failed", Self::Restarted => "restarted" } }
    pub fn parse(value: &str) -> Option<Self> {
        match value { "failed" => Some(Self::Failed), "restarted" => Some(Self::Restarted), _ => None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuePause { pub reason: QueuePauseReason, pub note: String, pub at: u64 }

#[derive(Debug, Clone, PartialEq)]
pub enum LedgerSlot<T> { Known(T), Raw(Value) }

impl<T> LedgerSlot<T> {
    pub fn known(&self) -> Option<&T> { match self { Self::Known(v) => Some(v), Self::Raw(_) => None } }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeliveryLedger {
    pub version: u32,
    pub agent: String,
    pub conversation_id: Option<String>,
    pub sends: Vec<LedgerSlot<SendAttempt>>,
    pub held: Vec<LedgerSlot<HeldRow>>,
    pub mirror: Vec<LedgerSlot<String>>,
    pub pause: Option<QueuePause>,
    pub extra: Map<String, Value>,
}

impl DeliveryLedger {
    pub fn empty(agent: &str, conversation_id: Option<&str>) -> Self {
        Self {
            version: LEDGER_VERSION, agent: agent.into(), conversation_id: conversation_id.map(str::to_string),
            sends: Vec::new(), held: Vec::new(), mirror: Vec::new(), pause: None, extra: Map::new(),
        }
    }
}

fn non_negative(v: Option<&Value>) -> u64 {
    v.and_then(Value::as_f64).filter(|n| n.is_finite() && *n >= 0.0).map_or(0, |n| n as u64)
}

fn parse_slots<T>(value: Option<&Value>, parse: impl Fn(&Value) -> Option<T>) -> Vec<LedgerSlot<T>> {
    value.and_then(Value::as_array).map(|list| {
        list.iter().map(|raw| parse(raw).map_or_else(|| LedgerSlot::Raw(raw.clone()), LedgerSlot::Known)).collect()
    }).unwrap_or_default()
}

fn known_items<T: Clone>(slots: &[LedgerSlot<T>]) -> Vec<T> {
    slots.iter().filter_map(|s| s.known().cloned()).collect()
}

fn replace_known<T: Clone>(existing: &[LedgerSlot<T>], next: &[T]) -> Vec<LedgerSlot<T>> {
    next.iter().cloned().map(LedgerSlot::Known)
        .chain(existing.iter().filter(|s| s.known().is_none()).cloned())
        .collect()
}

pub fn parse_ledger(raw: Option<&Value>, agent: &str, conversation_id: Option<&str>) -> DeliveryLedger {
    let Some(obj) = raw.and_then(Value::as_object) else { return DeliveryLedger::empty(agent, conversation_id); };
    let version = obj.get("version").and_then(Value::as_u64).map_or(LEDGER_VERSION, |v| v as u32);
    let agent = if agent.is_empty() { obj_str(Some(obj), "agent").into() } else { agent.into() };
    let conversation_id = conversation_id.map(str::to_string)
        .or_else(|| obj.get("conversationId").and_then(Value::as_str).map(str::to_string));
    let extra = obj.iter()
        .filter(|(k, _)| !matches!(k.as_str(), "version" | "agent" | "conversationId" | "sends" | "held" | "mirror" | "pause"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let parse_attempt = |v: &Value| {
        let o = v.as_object()?;
        let id = obj_str(Some(o), "id");
        if id.is_empty() { return None; }
        let state = AttemptState::parse(o.get("state").and_then(Value::as_str)?)?;
        Some(SendAttempt { id: id.into(), text: obj_str(Some(o), "text").into(), state, note: obj_str(Some(o), "note").into(), at: non_negative(o.get("at")) })
    };
    let parse_pause = |v: &Value| {
        let o = v.as_object()?;
        let reason = QueuePauseReason::parse(o.get("reason").and_then(Value::as_str)?)?;
        Some(QueuePause { reason, note: obj_str(Some(o), "note").into(), at: non_negative(o.get("at")) })
    };
    DeliveryLedger {
        version, agent, conversation_id, extra,
        sends: parse_slots(obj.get("sends"), parse_attempt),
        held: parse_slots(obj.get("held"), parse_held_row),
        mirror: parse_slots(obj.get("mirror"), |v| v.as_str().filter(|s| !s.is_empty()).map(str::to_string)),
        pause: obj.get("pause").and_then(parse_pause),
    }
}

fn parse_held_row(v: &Value) -> Option<HeldRow> {
    let o = v.as_object()?;
    let (id, text) = (obj_str(Some(o), "id"), obj_str(Some(o), "text"));
    if id.is_empty() || text.is_empty() { return None; }
    let images = o.get("images").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
    Some(HeldRow { id: id.into(), text: text.into(), images, at: non_negative(o.get("at")) })
}

fn held_value(r: &HeldRow) -> Value {
    if r.images.is_empty() { json!({"id": r.id, "text": r.text, "at": r.at}) }
    else { json!({"id": r.id, "text": r.text, "images": r.images, "at": r.at}) }
}

fn slot_value<T>(slot: &LedgerSlot<T>, encode: impl Fn(&T) -> Value) -> Value {
    match slot { LedgerSlot::Known(v) => encode(v), LedgerSlot::Raw(r) => r.clone() }
}

pub fn encode_ledger(ledger: &DeliveryLedger) -> Value {
    let mut obj = ledger.extra.clone();
    obj.insert("version".into(), Value::from(ledger.version));
    obj.insert("agent".into(), Value::from(ledger.agent.clone()));
    obj.insert("conversationId".into(), ledger.conversation_id.as_ref().map_or(Value::Null, |id| Value::from(id.clone())));
    obj.insert("sends".into(), Value::Array(ledger.sends.iter().map(|s| slot_value(s, |a| {
        json!({"id": a.id, "text": a.text, "state": a.state.as_str(), "note": a.note, "at": a.at})
    })).collect()));
    obj.insert("held".into(), Value::Array(ledger.held.iter().map(|s| slot_value(s, held_value)).collect()));
    obj.insert("mirror".into(), Value::Array(ledger.mirror.iter().map(|s| slot_value(s, |t| Value::from(t.clone()))).collect()));
    obj.insert("pause".into(), ledger.pause.as_ref().map_or(Value::Null, |p| {
        json!({"reason": p.reason.as_str(), "note": p.note, "at": p.at})
    }));
    Value::Object(obj)
}

pub fn attempts(ledger: &DeliveryLedger) -> Vec<SendAttempt> { known_items(&ledger.sends) }
pub fn held_rows(ledger: &DeliveryLedger) -> Vec<HeldRow> { known_items(&ledger.held) }
pub fn mirror_texts(ledger: &DeliveryLedger) -> Vec<String> { known_items(&ledger.mirror) }

pub fn is_empty_ledger(l: &DeliveryLedger) -> bool {
    l.sends.is_empty() && l.held.is_empty() && l.mirror.is_empty() && l.pause.is_none() && l.extra.is_empty()
}

pub fn with_attempt(ledger: &DeliveryLedger, attempt: SendAttempt) -> DeliveryLedger {
    let mut sends: Vec<_> = ledger.sends.iter()
        .filter(|s| s.known().is_none_or(|k| k.id != attempt.id))
        .cloned().collect();
    sends.insert(0, LedgerSlot::Known(attempt));
    DeliveryLedger { sends, ..ledger.clone() }
}

pub fn with_attempt_state(ledger: &DeliveryLedger, id: &str, state: AttemptState, note: &str) -> DeliveryLedger {
    let sends = ledger.sends.iter().map(|slot| match slot {
        LedgerSlot::Known(a) if a.id == id => LedgerSlot::Known(SendAttempt { state, note: note.into(), ..a.clone() }),
        other => other.clone(),
    }).collect();
    DeliveryLedger { sends, ..ledger.clone() }
}

pub fn without_attempt(ledger: &DeliveryLedger, id: &str) -> DeliveryLedger {
    let sends = ledger.sends.iter().filter(|s| s.known().is_none_or(|k| k.id != id)).cloned().collect();
    DeliveryLedger { sends, ..ledger.clone() }
}

pub fn with_attempts(ledger: &DeliveryLedger, next: &[SendAttempt]) -> DeliveryLedger {
    DeliveryLedger { sends: replace_known(&ledger.sends, next), ..ledger.clone() }
}
pub fn with_held(ledger: &DeliveryLedger, rows: &[HeldRow]) -> DeliveryLedger {
    DeliveryLedger { held: replace_known(&ledger.held, rows), ..ledger.clone() }
}
pub fn with_mirror(ledger: &DeliveryLedger, texts: &[String]) -> DeliveryLedger {
    DeliveryLedger { mirror: replace_known(&ledger.mirror, texts), ..ledger.clone() }
}
pub fn with_pause(ledger: &DeliveryLedger, pause: Option<QueuePause>) -> DeliveryLedger {
    DeliveryLedger { pause, ..ledger.clone() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendEvidenceKind { Taken, Queued, Refused }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendEvidence { pub id: String, pub kind: SendEvidenceKind, pub detail: String }

pub fn claude_lifecycle_evidence(state: &str) -> Option<SendEvidenceKind> {
    match state {
        "started" => Some(SendEvidenceKind::Taken),
        "queued" => Some(SendEvidenceKind::Queued),
        "cancelled" | "discarded" | "refused" => Some(SendEvidenceKind::Refused),
        _ => None,
    }
}

pub fn claude_result_uuids(record: &Value) -> Vec<String> {
    record.as_object()
        .and_then(|o| o.get("user_message_uuids").or_else(|| o.get("userMessageUuids")))
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

pub fn pi_disposition_evidence(disposition: &str) -> Option<SendEvidenceKind> {
    match disposition {
        "started" | "handled" => Some(SendEvidenceKind::Taken),
        "queued" => Some(SendEvidenceKind::Queued),
        _ => None,
    }
}

pub fn claude_transcript_ids(jsonl: &str) -> BTreeSet<String> {
    jsonl.lines().filter_map(|line| {
        let Value::Object(e) = serde_json::from_str::<Value>(line.trim()).ok()? else { return None; };
        e.get("uuid").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
    }).collect()
}

pub fn codex_rollout_ids(jsonl: &str) -> BTreeSet<String> {
    jsonl.lines().filter_map(|line| {
        let Value::Object(e) = serde_json::from_str::<Value>(line.trim()).ok()? else { return None; };
        if e.get("type").and_then(Value::as_str) != Some("event_msg") { return None; }
        let item = e.get("payload")?.get("item")?.as_object()?;
        item.get("clientId").or_else(|| item.get("client_id"))
            .and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
    }).collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Reconciliation { pub settled: Vec<SendAttempt>, pub unconfirmed: Vec<SendAttempt> }

pub fn reconcile_attempts(records: &[SendAttempt], proven: &HashSet<String>) -> Reconciliation {
    let (mut settled, mut unconfirmed) = (Vec::new(), Vec::new());
    for r in records {
        if r.state == AttemptState::Sent || (r.state != AttemptState::Failed && proven.contains(&r.id)) {
            settled.push(r.clone());
        } else if r.state != AttemptState::Failed {
            unconfirmed.push(r.clone());
        }
    }
    Reconciliation { settled, unconfirmed }
}

fn agent_name(agent: &str, capitalized: bool) -> &'static str {
    match (agent, capitalized) {
        ("claude", _) => "Claude", ("codex", _) => "Codex", ("pi", _) => "pi",
        (_, true) => "The agent", (_, false) => "the agent",
    }
}

pub fn unconfirmed_note(agent: &str) -> String {
    format!("{} never reported taking this message.", agent_name(agent, true))
}
pub fn unanswered_note(agent: &str) -> String {
    format!("{} It may still arrive, so it was not resent.", unconfirmed_note(agent))
}
pub fn unproven_after_restart_note(agent: &str) -> String {
    format!("The app restarted before this message was confirmed, and {}'s own record does not show it. It was not resent.", agent_name(agent, false))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartReport {
    pub settled: Vec<SendAttempt>,
    pub unconfirmed: Vec<SendAttempt>,
    pub unreadable: bool,
    pub held: Vec<HeldRow>,
}

#[derive(Debug, Clone)]
pub struct DeliveryStore { pub tab_id: String, ledger: DeliveryLedger }

impl DeliveryStore {
    pub fn new(tab_id: impl Into<String>, agent: &str, conversation_id: Option<&str>) -> Self {
        Self { tab_id: tab_id.into(), ledger: DeliveryLedger::empty(agent, conversation_id) }
    }
    pub fn ledger(&self) -> &DeliveryLedger { &self.ledger }
    pub fn open(&self) -> Vec<SendAttempt> { attempts(&self.ledger) }
    pub fn state_of(&self, id: &str) -> Option<AttemptState> {
        self.open().into_iter().find(|a| a.id == id).map(|a| a.state)
    }

    pub fn load(
        &mut self, raw: Option<&Value>, unreadable: bool, agent: &str,
        conversation_id: Option<&str>, proven: &HashSet<String>, now_ms: u64,
    ) -> RestartReport {
        self.ledger = parse_ledger(raw, agent, conversation_id);
        let report = reconcile_attempts(&attempts(&self.ledger), proven);
        let note = unproven_after_restart_note(agent);
        let kept: Vec<_> = report.unconfirmed.iter().map(|a| SendAttempt {
            state: AttemptState::Unconfirmed, note: note.clone(), ..a.clone()
        }).collect();
        self.ledger = with_attempts(&self.ledger, &kept);
        let mut restored = held_rows(&self.ledger);
        for (i, text) in mirror_texts(&self.ledger).into_iter().enumerate() {
            let len = text.len();
            restored.push(HeldRow { id: format!("restart-{i}-{len}"), text, images: Vec::new(), at: now_ms });
        }
        self.ledger = with_mirror(&with_held(&self.ledger, &restored), &[]);
        if !restored.is_empty() {
            self.ledger = with_pause(&self.ledger, Some(QueuePause {
                reason: QueuePauseReason::Restarted,
                note: "These were still queued when the app closed. Nothing was resent.".into(),
                at: now_ms,
            }));
        }
        RestartReport { settled: report.settled, unconfirmed: report.unconfirmed, unreadable, held: restored }
    }

    /// Hot reconnect: load the persisted ledger without cold-restart
    /// reconciliation, keeping open sends/queues intact for the live turn.
    pub fn load_live(&mut self, raw: Option<&Value>, agent: &str, conversation_id: Option<&str>) {
        self.ledger = parse_ledger(raw, agent, conversation_id);
    }

    pub fn record(&mut self, id: &str, text: &str, at: u64) {
        self.ledger = with_attempt(&self.ledger, SendAttempt::new(id, text, at));
    }
    pub fn evidence(&mut self, id: &str, kind: SendEvidenceKind, note: &str) {
        if self.state_of(id).is_none() { return; }
        self.ledger = match kind {
            SendEvidenceKind::Refused => with_attempt_state(&self.ledger, id, AttemptState::Failed, note),
            _ => without_attempt(&self.ledger, id),
        };
    }
    pub fn refuse(&mut self, id: &str, note: &str) {
        if self.state_of(id).is_some() { self.ledger = with_attempt_state(&self.ledger, id, AttemptState::Failed, note); }
    }
    pub fn expire(&mut self, id: &str, note: &str) {
        if self.state_of(id) == Some(AttemptState::Pending) {
            self.ledger = with_attempt_state(&self.ledger, id, AttemptState::Unconfirmed, note);
        }
    }
    pub fn dismiss(&mut self, id: &str) {
        if matches!(self.state_of(id), Some(AttemptState::Failed | AttemptState::Unconfirmed)) {
            self.ledger = without_attempt(&self.ledger, id);
        }
    }
    pub fn held(&self) -> Vec<HeldRow> { held_rows(&self.ledger) }
    pub fn pause(&self) -> Option<QueuePause> { self.ledger.pause.clone() }
    pub fn mirror(&mut self, texts: &[String]) { self.ledger = with_mirror(&self.ledger, texts); }
    pub fn hold(&mut self, texts: &[String], pause: QueuePause, now_ms: u64) {
        let entries: Vec<_> = texts.iter().map(|t| (t.clone(), Vec::new())).collect();
        self.hold_entries(&entries, pause, now_ms);
    }
    pub fn hold_entries(&mut self, entries: &[(String, Vec<ChatImage>)], pause: QueuePause, now_ms: u64) {
        let mut rows = held_rows(&self.ledger);
        for (i, (text, images)) in entries.iter().enumerate() {
            rows.push(HeldRow { id: format!("held-{now_ms}-{i}"), text: text.clone(), images: images.clone(), at: now_ms });
        }
        self.ledger = with_pause(&with_held(&self.ledger, &rows), Some(pause));
    }
    pub fn drop_held(&mut self, id: &str) {
        let rows: Vec<_> = held_rows(&self.ledger).into_iter().filter(|r| r.id != id).collect();
        self.ledger = with_held(&self.ledger, &rows);
    }
    pub fn clear_held(&mut self) { self.ledger = with_pause(&with_held(&self.ledger, &[]), None); }
    pub fn set_pause(&mut self, pause: Option<QueuePause>) { self.ledger = with_pause(&self.ledger, pause); }
    pub fn reset(&mut self, agent: &str, conversation_id: Option<&str>) {
        self.ledger = DeliveryLedger::empty(agent, conversation_id);
    }
    pub fn encoded_payload(&self) -> Option<Value> {
        (!is_empty_ledger(&self.ledger)).then(|| encode_ledger(&self.ledger))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn proven(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn empty_ledger_encodes_to_nothing_and_parses_back() {
        let store = DeliveryStore::new("gpui_1", "claude", Some("conv-1"));
        assert!(store.encoded_payload().is_none());
        let ledger = DeliveryLedger::empty("pi", None);
        assert_eq!(ledger.version, LEDGER_VERSION);
        let parsed = parse_ledger(None, "codex", Some("c"));
        assert_eq!(parsed.agent, "codex");
        assert_eq!(parsed.conversation_id.as_deref(), Some("c"));
        assert!(parse_ledger(Some(&json!([1, 2])), "pi", None).sends.is_empty());
    }

    #[test]
    fn parse_keeps_unknown_keys_and_undecodable_slots() {
        let raw = json!({
            "version": 2,
            "agent": "claude",
            "conversationId": "stored",
            "sends": [
                {"id": "a", "text": "hi", "state": "pending", "note": "", "at": 5},
                {"id": "b", "state": "mystery"},
                "garbage"
            ],
            "held": [{"id": "h", "text": "later", "at": 1}, {"id": ""}],
            "mirror": ["m1", "", 7],
            "pause": {"reason": "failed", "note": "stopped", "at": 9},
            "futureKey": {"nested": true}
        });
        let ledger = parse_ledger(Some(&raw), "claude", None);
        assert_eq!(ledger.version, 2);
        assert_eq!(ledger.conversation_id.as_deref(), Some("stored"));
        assert_eq!(attempts(&ledger).len(), 1);
        assert_eq!(ledger.sends.len(), 3);
        assert_eq!(held_rows(&ledger).len(), 1);
        assert_eq!(ledger.held.len(), 2);
        assert_eq!(mirror_texts(&ledger), vec!["m1".to_string()]);
        assert_eq!(ledger.mirror.len(), 3);
        assert_eq!(ledger.pause.as_ref().unwrap().reason, QueuePauseReason::Failed);
        assert_eq!(ledger.extra.get("futureKey"), Some(&json!({"nested": true})));

        let encoded = encode_ledger(&ledger);
        assert_eq!(encoded["futureKey"], json!({"nested": true}));
        assert_eq!(encoded["sends"][1], json!({"id": "b", "state": "mystery"}));
        let again = parse_ledger(Some(&encoded), "claude", None);
        assert_eq!(again.sends.len(), 3);
        assert_eq!(again.held.len(), 2);
        assert_eq!(again.mirror.len(), 3);
    }

    #[test]
    fn caller_agent_and_conversation_win_over_stored() {
        let raw = json!({"agent": "pi", "conversationId": "old", "sends": [], "held": [], "mirror": []});
        let ledger = parse_ledger(Some(&raw), "claude", Some("new"));
        assert_eq!(ledger.agent, "claude");
        assert_eq!(ledger.conversation_id.as_deref(), Some("new"));
        let fallback = parse_ledger(Some(&raw), "", None);
        assert_eq!(fallback.agent, "pi");
        assert_eq!(fallback.conversation_id.as_deref(), Some("old"));
    }

    #[test]
    fn invalid_pause_and_bad_attempt_fields_are_dropped() {
        let raw = json!({
            "pause": {"reason": "unknown", "note": "x", "at": 1},
            "sends": [
                {"id": "", "state": "pending"},
                {"id": "x", "state": "pending", "at": "later"},
                {"id": "y", "state": "sent", "at": -3}
            ]
        });
        let ledger = parse_ledger(Some(&raw), "pi", None);
        assert!(ledger.pause.is_none());
        let parsed = attempts(&ledger);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].at, 0);
        assert_eq!(parsed[1].at, 0);
    }

    #[test]
    fn with_attempt_prepends_and_replaces_same_id_unknown_kept() {
        let ledger = DeliveryLedger {
            sends: vec![
                LedgerSlot::Known(SendAttempt::new("a", "old", 1)),
                LedgerSlot::Raw(json!({"weird": true})),
            ],
            ..DeliveryLedger::empty("pi", None)
        };
        let next = with_attempt(
            &ledger,
            SendAttempt {
                id: "a".into(),
                text: "new".into(),
                state: AttemptState::Pending,
                note: String::new(),
                at: 2,
            },
        );
        assert_eq!(next.sends.len(), 2);
        assert_eq!(attempts(&next)[0].text, "new");
        assert_eq!(next.sends[1], LedgerSlot::Raw(json!({"weird": true})));
    }

    #[test]
    fn with_attempt_state_and_without_attempt_leave_unknowns() {
        let ledger = DeliveryLedger {
            sends: vec![
                LedgerSlot::Known(SendAttempt::new("a", "hi", 1)),
                LedgerSlot::Raw(json!("raw")),
            ],
            ..DeliveryLedger::empty("claude", None)
        };
        let failed = with_attempt_state(&ledger, "a", AttemptState::Failed, "refused");
        let known = attempts(&failed);
        assert_eq!(known[0].state, AttemptState::Failed);
        assert_eq!(known[0].note, "refused");
        let unchanged = with_attempt_state(&ledger, "missing", AttemptState::Failed, "x");
        assert_eq!(unchanged, ledger);
        let removed = without_attempt(&ledger, "a");
        assert!(removed.sends.len() == 1);
        assert_eq!(removed.sends[0], LedgerSlot::Raw(json!("raw")));
    }

    #[test]
    fn with_attempts_replaces_known_and_keeps_unknown_tail() {
        let ledger = DeliveryLedger {
            sends: vec![
                LedgerSlot::Known(SendAttempt::new("old", "x", 1)),
                LedgerSlot::Raw(json!(1)),
                LedgerSlot::Raw(json!(2)),
            ],
            ..DeliveryLedger::empty("pi", None)
        };
        let next = with_attempts(&ledger, &[SendAttempt::new("fresh", "y", 2)]);
        assert_eq!(next.sends.len(), 3);
        assert_eq!(attempts(&next)[0].id, "fresh");
        assert_eq!(next.sends[1], LedgerSlot::Raw(json!(1)));
        assert_eq!(next.sends[2], LedgerSlot::Raw(json!(2)));
    }

    #[test]
    fn held_and_mirror_keep_unknown_slots() {
        let ledger = DeliveryLedger {
            held: vec![LedgerSlot::Raw(json!("hx"))],
            mirror: vec![LedgerSlot::Raw(json!("mx"))],
            ..DeliveryLedger::empty("pi", None)
        };
        let held = with_held(&ledger, &[HeldRow { id: "h".into(), text: "t".into(), images: Vec::new(), at: 3 }]);
        assert_eq!(held.held.len(), 2);
        assert_eq!(held_rows(&held)[0].text, "t");
        let mirrored = with_mirror(&held, &["q".to_string()]);
        assert_eq!(mirror_texts(&mirrored), vec!["q".to_string()]);
        assert_eq!(mirrored.mirror.len(), 2);
        assert_eq!(mirrored.held.len(), 2);
    }

    #[test]
    fn held_images_round_trip_through_ledger_json() {
        let image = ChatImage::new("abc", "image/png");
        let row = HeldRow {
            id: "held-1".into(),
            text: "look at this".into(),
            images: vec![image.clone()],
            at: 7,
        };
        let value = held_value(&row);
        let parsed = parse_held_row(&value).expect("held row parses");
        assert_eq!(parsed.images, vec![image]);
    }

    #[test]
    fn lifecycle_maps_known_states_and_refuses_to_guess() {
        assert_eq!(claude_lifecycle_evidence("started"), Some(SendEvidenceKind::Taken));
        assert_eq!(claude_lifecycle_evidence("queued"), Some(SendEvidenceKind::Queued));
        assert_eq!(claude_lifecycle_evidence("cancelled"), Some(SendEvidenceKind::Refused));
        assert_eq!(claude_lifecycle_evidence("discarded"), Some(SendEvidenceKind::Refused));
        assert_eq!(claude_lifecycle_evidence("refused"), Some(SendEvidenceKind::Refused));
        assert_eq!(claude_lifecycle_evidence("weird"), None);
        assert_eq!(pi_disposition_evidence("started"), Some(SendEvidenceKind::Taken));
        assert_eq!(pi_disposition_evidence("queued"), Some(SendEvidenceKind::Queued));
        assert_eq!(pi_disposition_evidence("dropped"), None);
    }

    #[test]
    fn claude_result_uuids_reads_both_shapes() {
        let record = json!({"user_message_uuids": ["a", "", 3, "b"]});
        assert_eq!(claude_result_uuids(&record), vec!["a", "b"]);
        let camel = json!({"userMessageUuids": ["c"]});
        assert_eq!(claude_result_uuids(&camel), vec!["c"]);
        assert!(claude_result_uuids(&json!({"user_message_uuids": "x"})).is_empty());
        assert!(claude_result_uuids(&json!(null)).is_empty());
    }

    #[test]
    fn transcript_and_rollout_ids_skip_broken_lines() {
        let jsonl = "{\"uuid\":\"a\"}\nnot json\n{\"uuid\":\"\"}\n{\"uuid\":\"b\",\"type\":\"x\"}\n";
        let ids = claude_transcript_ids(jsonl);
        assert!(ids.contains("a") && ids.contains("b"));
        assert_eq!(ids.len(), 2);
        let rollout = "{\"type\":\"event_msg\",\"payload\":{\"item\":{\"clientId\":\"c1\"}}}\n\
                       {\"type\":\"event_msg\",\"payload\":{\"item\":{\"client_id\":\"c2\"}}}\n\
                       {\"type\":\"other\",\"payload\":{\"item\":{\"clientId\":\"c3\"}}}\n\
                       {\"type\":\"event_msg\",\"payload\":{}}\n";
        let ids = codex_rollout_ids(rollout);
        assert_eq!(ids.len(), 2);
        assert!(ids.contains("c1") && ids.contains("c2"));
    }

    #[test]
    fn reconcile_drops_sent_and_failed_and_marks_rest_unconfirmed() {
        let records = vec![
            SendAttempt { id: "sent".into(), text: String::new(), state: AttemptState::Sent, note: String::new(), at: 0 },
            SendAttempt { id: "proven".into(), text: String::new(), state: AttemptState::Pending, note: String::new(), at: 0 },
            SendAttempt { id: "failed-proven".into(), text: String::new(), state: AttemptState::Failed, note: String::new(), at: 0 },
            SendAttempt { id: "unproven".into(), text: String::new(), state: AttemptState::Pending, note: String::new(), at: 0 },
        ];
        let report = reconcile_attempts(&records, &proven(&["proven", "failed-proven"]));
        assert_eq!(report.settled.len(), 2);
        assert_eq!(report.unconfirmed.len(), 1);
        assert_eq!(report.unconfirmed[0].id, "unproven");
    }

    #[test]
    fn notes_name_the_agent() {
        assert_eq!(unconfirmed_note("claude"), "Claude never reported taking this message.");
        assert_eq!(unanswered_note("codex"), "Codex never reported taking this message. It may still arrive, so it was not resent.");
        assert_eq!(unanswered_note("pi"), "pi never reported taking this message. It may still arrive, so it was not resent.");
        assert_eq!(unproven_after_restart_note("claude"), "The app restarted before this message was confirmed, and Claude's own record does not show it. It was not resent.");
        assert_eq!(unproven_after_restart_note("other"), "The app restarted before this message was confirmed, and the agent's own record does not show it. It was not resent.");
    }

    #[test]
    fn store_record_evidence_and_refusal_transitions() {
        let mut store = DeliveryStore::new("t", "claude", Some("c1"));
        store.record("a", "hello", 10);
        store.record("b", "world", 11);
        assert_eq!(store.state_of("a"), Some(AttemptState::Pending));
        store.evidence("a", SendEvidenceKind::Taken, "");
        assert_eq!(store.state_of("a"), None);
        store.evidence("b", SendEvidenceKind::Refused, "rejected");
        assert_eq!(store.state_of("b"), Some(AttemptState::Failed));
        assert_eq!(store.open()[0].note, "rejected");
        // Unknown id is a no-op.
        store.evidence("nope", SendEvidenceKind::Taken, "");
        assert_eq!(store.open().len(), 1);
        assert!(store.encoded_payload().is_some());
        store.dismiss("b");
        assert!(store.encoded_payload().is_none());
    }

    #[test]
    fn store_expire_only_pending_and_keeps_unconfirmed() {
        let mut store = DeliveryStore::new("t", "pi", None);
        store.record("a", "hi", 1);
        store.expire("a", "no answer");
        assert_eq!(store.state_of("a"), Some(AttemptState::Unconfirmed));
        store.expire("a", "second");
        let attempt = &store.open()[0];
        assert_eq!(attempt.note, "no answer");
        store.refuse("a", "write failed");
        assert_eq!(store.state_of("a"), Some(AttemptState::Failed));
    }

    #[test]
    fn store_load_reconciles_restores_held_and_pauses() {
        let raw = json!({
            "agent": "claude",
            "conversationId": "c",
            "sends": [
                {"id": "proven", "text": "a", "state": "pending", "at": 1},
                {"id": "lost", "text": "b", "state": "pending", "at": 2},
                {"id": "failed", "text": "c", "state": "failed", "at": 3}
            ],
            "held": [{"id": "h1", "text": "held before", "at": 4}],
            "mirror": ["queued one", "queued two"],
            "pause": null
        });
        let mut store = DeliveryStore::new("t", "claude", Some("c"));
        let report = store.load(
            Some(&raw),
            false,
            "claude",
            Some("c"),
            &proven(&["proven"]),
            99,
        );
        assert!(!report.unreadable);
        assert_eq!(report.settled.len(), 1);
        assert_eq!(report.unconfirmed.len(), 1);
        assert_eq!(report.unconfirmed[0].id, "lost");
        // Only the lost attempt remains, marked unconfirmed with the restart note.
        let open = store.open();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].state, AttemptState::Unconfirmed);
        assert_eq!(open[0].note, unproven_after_restart_note("claude"));
        let held = store.held();
        assert_eq!(held.len(), 3);
        assert_eq!(held[0].text, "held before");
        assert_eq!(held[1].id, "restart-0-10");
        assert_eq!(held[2].text, "queued two");
        assert!(held.iter().all(|row| row.at == 99 || row.at == 4));
        assert!(store.ledger().mirror.is_empty());
        let pause = store.pause().unwrap();
        assert_eq!(pause.reason, QueuePauseReason::Restarted);
        assert_eq!(pause.at, 99);
        assert_eq!(pause.note, "These were still queued when the app closed. Nothing was resent.");
        assert_eq!(report.held, held);
    }

    #[test]
    fn store_load_with_nothing_held_leaves_no_pause() {
        let raw = json!({"agent": "pi", "conversationId": "x", "sends": [], "held": [], "mirror": []});
        let mut store = DeliveryStore::new("t", "pi", Some("x"));
        let report = store.load(Some(&raw), false, "pi", Some("x"), &HashSet::new(), 5);
        assert!(report.held.is_empty());
        assert!(store.pause().is_none());
        assert!(store.encoded_payload().is_none());
    }

    #[test]
    fn store_load_marks_unreadable_and_unusable_as_empty() {
        let mut store = DeliveryStore::new("t", "claude", None);
        let report = store.load(None, true, "claude", None, &HashSet::new(), 1);
        assert!(report.unreadable);
        assert!(report.unconfirmed.is_empty());
        assert!(report.held.is_empty());
        let report = store.load(Some(&json!({"sends": "nope"})), false, "claude", None, &HashSet::new(), 1);
        assert!(!report.unreadable);
        assert!(store.open().is_empty());
    }

    #[test]
    fn store_hold_drop_clear_and_pause() {
        let mut store = DeliveryStore::new("t", "claude", None);
        store.hold(
            &["one".to_string(), "two".to_string()],
            QueuePause {
                reason: QueuePauseReason::Failed,
                note: "write failed".into(),
                at: 7,
            },
            100,
        );
        let held = store.held();
        assert_eq!(held.len(), 2);
        assert_eq!(held[0].id, "held-100-0");
        assert_eq!(store.pause().unwrap().reason, QueuePauseReason::Failed);
        store.drop_held("held-100-0");
        assert_eq!(store.held().len(), 1);
        store.hold(
            &["three".to_string()],
            QueuePause {
                reason: QueuePauseReason::Failed,
                note: "again".into(),
                at: 8,
            },
            200,
        );
        assert_eq!(store.held().len(), 2);
        store.set_pause(None);
        assert!(store.pause().is_none());
        assert_eq!(store.held().len(), 2);
        store.clear_held();
        assert!(store.held().is_empty());
        store.mirror(&["m".to_string(), "n".to_string()]);
        assert!(store.encoded_payload().is_some());
        store.reset("pi", Some("new"));
        assert!(store.encoded_payload().is_none());
        assert_eq!(store.ledger().agent, "pi");
    }

    #[test]
    fn store_mirror_persists_until_replaced() {
        let mut store = DeliveryStore::new("t", "claude", None);
        store.mirror(&["a".to_string(), "b".to_string()]);
        let payload = store.encoded_payload().unwrap();
        let read = parse_ledger(Some(&payload), "claude", None);
        assert_eq!(mirror_texts(&read), vec!["a".to_string(), "b".to_string()]);
        store.mirror(&[]);
        assert!(store.encoded_payload().is_none());
    }
}
