//! RemoteShared state operations: serialized RPCs, reconnects, subscriptions,
//! event dispatch and attach replay/overflow fallback.

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::chat_process::ChatEventSink;
use crate::lock::LockOrRecover;

use super::protocol::Request;
use super::remote_connect::reconnect_loop;
use super::remote_events::{
    apply_status_value, emit_item, emit_overflow_approval, update_sub_status,
};
use super::remote_types::{CallFailure, RemoteShared, SessionSub};
use super::session_buf::SessionItem;

impl RemoteShared {
    pub(super) fn next_rid(&self) -> u64 {
        self.next_rid.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    }

    pub(super) fn next_op_id(&self) -> String {
        format!("op-{}", self.next_op.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
    }

    pub(super) fn alive_conn(&self) -> Option<Arc<super::remote_types::Conn>> {
        let state = self.state.lock_or_recover();
        state
            .conn
            .as_ref()
            .filter(|conn| conn.alive.load(std::sync::atomic::Ordering::SeqCst))
            .cloned()
    }

    pub(super) fn has_session(&self, tab_id: &str) -> bool {
        self.state
            .lock_or_recover()
            .sessions
            .contains_key(tab_id)
    }

    pub(super) fn ensure_subscription(&self, tab_id: &str, after_seq: u64, sink: ChatEventSink) {
        let mut state = self.state.lock_or_recover();
        let entry = state
            .sessions
            .entry(tab_id.to_string())
            .or_insert_with(|| SessionSub {
                sink: sink.clone(),
                last_seq: after_seq,
                instance_id: None,
                running: false,
                pid: 0,
                code: None,
                stderr: Vec::new(),
                model: None,
                permission: None,
            });
        entry.sink = sink;
        entry.last_seq = after_seq;
    }

    pub(super) fn call(&self, build: impl Fn(u64) -> Request) -> Result<Value, String> {
        let mut last = String::new();
        for _ in 0..3 {
            if self.shutdown.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("agent host backend is shut down".into());
            }
            self.ensure_connected()?;
            let Some(conn) = self.alive_conn() else {
                last = "agent host connection closed".into();
                continue;
            };
            let request = build(self.next_rid());
            match conn.request(request, Duration::from_secs(10)) {
                Ok(value) => return Ok(value),
                Err(CallFailure::Server(message)) => return Err(message),
                Err(CallFailure::Transport(message)) => {
                    last = message;
                    conn.kill();
                    self.handle_disconnect(conn.gen);
                    thread::sleep(Duration::from_millis(20));
                }
            }
        }
        Err(format!("agent host connection failed: {last}"))
    }

    pub(super) fn ensure_connected(&self) -> Result<(), String> {
        if self.alive_conn().is_some() {
            return Ok(());
        }
        for _ in 0..200 {
            if self.alive_conn().is_some() {
                return Ok(());
            }
            if self.shutdown.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("agent host backend is shut down".into());
            }
            match self.connect_host() {
                Ok(()) => return Ok(()),
                Err(error) => {
                    if self.state.lock_or_recover().reconnecting {
                        thread::sleep(super::remote_connect::POLL);
                        continue;
                    }
                    return Err(error);
                }
            }
        }
        Err("could not connect to the agent host".into())
    }

    pub(super) fn arc(&self) -> Option<Arc<RemoteShared>> {
        self.self_weak.lock_or_recover().upgrade()
    }

    pub(super) fn install_conn(&self, conn: Arc<super::remote_types::Conn>) {
        self.state.lock_or_recover().conn = Some(conn);
    }

    pub(super) fn handle_disconnect(&self, gen: u64) {
        let start = {
            let mut state = self.state.lock_or_recover();
            if state.conn.as_ref().is_some_and(|conn| conn.gen == gen) {
                state.conn = None;
            }
            if state.reconnecting
                || self.shutdown.load(std::sync::atomic::Ordering::SeqCst)
            {
                false
            } else {
                state.reconnecting = true;
                true
            }
        };
        if !start {
            return;
        }
        let Some(shared) = self.arc() else {
            self.state.lock_or_recover().reconnecting = false;
            return;
        };
        if thread::Builder::new()
            .name("mt-agent-reconnect".into())
            .spawn(move || reconnect_loop(shared))
            .is_err()
        {
            self.state.lock_or_recover().reconnecting = false;
        }
    }

    pub(super) fn reattach_sessions(&self) {
        let sessions: Vec<(String, u64)> = {
            let state = self.state.lock_or_recover();
            state
                .sessions
                .iter()
                .map(|(tab_id, sub)| (tab_id.clone(), sub.last_seq))
                .collect()
        };
        for (tab_id, after_seq) in sessions {
            if self.shutdown.load(std::sync::atomic::Ordering::SeqCst)
                || self.alive_conn().is_none()
            {
                break;
            }
            let tab = tab_id.clone();
            if let Ok(result) = self.call(move |rid| Request::AttachSession {
                rid,
                tab_id: tab.clone(),
                after_seq,
            }) {
                self.apply_attach_reply(&tab_id, &result);
            }
        }
    }

    pub(super) fn dispatch_event(&self, tab_id: &str, instance_id: &str, items: Vec<SessionItem>) {
        let (sink, accepted) = {
            let mut state = self.state.lock_or_recover();
            let Some(sub) = state.sessions.get_mut(tab_id) else {
                return;
            };
            if sub.instance_id.is_none() {
                sub.instance_id = Some(instance_id.to_string());
            }
            let mut accepted = Vec::new();
            for item in items {
                if item.seq <= sub.last_seq {
                    continue;
                }
                sub.last_seq = item.seq;
                update_sub_status(sub, &item);
                accepted.push(item);
            }
            (Arc::clone(&sub.sink), accepted)
        };
        for item in accepted {
            emit_item(&sink, item);
        }
    }

    pub(super) fn apply_attach_reply(&self, tab_id: &str, reply: &Value) {
        let overflow = reply["overflow"].as_bool().unwrap_or(false);
        let latest = reply["latestSeq"].as_u64().unwrap_or(0);
        let pending_seq = reply.get("pendingApprovalSeq").and_then(Value::as_u64);
        let pending_record = reply
            .get("pendingApprovalRecord")
            .filter(|value| value.is_object())
            .cloned();
        let (sink, deliver) = {
            let mut state = self.state.lock_or_recover();
            let Some(sub) = state.sessions.get_mut(tab_id) else {
                return;
            };
            if let Some(instance) = reply["instanceId"].as_str() {
                if sub.instance_id.is_none() {
                    sub.instance_id = Some(instance.to_string());
                }
            }
            apply_status_value(sub, &reply["status"]);
            let mut deliver = None;
            if overflow {
                if let (Some(seq), Some(record)) = (pending_seq, pending_record) {
                    if seq > sub.last_seq {
                        deliver = Some((latest.max(seq), record));
                    }
                }
                sub.last_seq = sub.last_seq.max(latest);
            }
            (Arc::clone(&sub.sink), deliver)
        };
        if let Some((seq, record)) = deliver {
            emit_overflow_approval(&sink, seq, record);
        }
    }
}
