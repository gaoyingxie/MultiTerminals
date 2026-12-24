//! Conversion helpers from host `SessionItem`s to `ChatRpcEvent`s and cached status.

use std::sync::Arc;

use serde_json::Value;

use crate::chat_process::{ChatEventSink, ChatRpcEvent};

use super::remote_types::SessionSub;
use super::session_buf::{PreSpawnWatermark, SessionItem};
use super::{HostSnapshot, HotAttachInfo, LiveSessionSummary};

pub(super) fn session_sub_from_result(sink: ChatEventSink, result: &Value) -> SessionSub {
    let mut sub = SessionSub {
        sink,
        last_seq: 0,
        instance_id: result["instanceId"].as_str().map(str::to_string),
        running: false,
        pid: 0,
        code: None,
        stderr: Vec::new(),
        model: None,
        permission: None,
    };
    apply_status_value(&mut sub, &result["status"]);
    sub
}

pub(super) fn apply_status_value(sub: &mut SessionSub, status: &Value) {
    if !status.is_object() {
        return;
    }
    if let Some(running) = status["running"].as_bool() {
        sub.running = running;
    }
    if let Some(pid) = status["pid"].as_u64() {
        sub.pid = pid as u32;
    }
    if let Some(code) = status.get("code") {
        sub.code = code.as_i64().map(|value| value as i32);
    }
    if let Some(stderr) = status["stderr"].as_array() {
        sub.stderr = stderr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
    }
    if let Some(model) = status.get("model") {
        sub.model = model.as_str().map(str::to_string);
    }
    if let Some(permission) = status.get("permission") {
        sub.permission = permission.as_str().map(str::to_string);
    }
}

pub(super) fn update_sub_status(sub: &mut SessionSub, item: &SessionItem) {
    match item.kind.as_str() {
        "stderr" => {
            if let Some(line) = &item.line {
                if sub.stderr.len() >= 40 {
                    sub.stderr.remove(0);
                }
                sub.stderr.push(line.clone());
            }
        }
        "exit" => {
            sub.running = false;
            sub.code = item.code;
        }
        _ => {}
    }
}

fn sequenced(seq: u64, event: ChatRpcEvent) -> ChatRpcEvent {
    ChatRpcEvent::Sequenced {
        seq,
        event: Box::new(event),
    }
}

pub(super) fn emit_item(sink: &Arc<dyn Fn(ChatRpcEvent) + Send + Sync>, item: SessionItem) {
    let seq = item.seq;
    let event = match item.kind.as_str() {
        "wire" => item.record.map(|record| ChatRpcEvent::Batch {
            records: vec![record],
        }),
        "stderr" => item.line.map(|line| ChatRpcEvent::Stderr { line }),
        "bad" => Some(ChatRpcEvent::Bad {
            line: item.line.unwrap_or_default(),
            error: item.error.unwrap_or_default(),
        }),
        "exit" => Some(ChatRpcEvent::Exit { code: item.code }),
        _ => None,
    };
    if let Some(event) = event {
        sink(sequenced(seq, event));
    }
}

pub(super) fn emit_overflow_approval(
    sink: &Arc<dyn Fn(ChatRpcEvent) + Send + Sync>,
    seq: u64,
    record: Value,
) {
    sink(sequenced(
        seq,
        ChatRpcEvent::Batch {
            records: vec![record],
        },
    ));
}

fn watermark_at(value: &Value) -> Option<PreSpawnWatermark> {
    let raw = value.get("preSpawnWatermark")?;
    if raw.is_null() {
        return None;
    }
    serde_json::from_value(raw.clone()).ok()
}

fn pending_at(value: &Value) -> (Option<u64>, Option<Value>) {
    (
        value.get("pendingApprovalSeq").and_then(Value::as_u64),
        value
            .get("pendingApprovalRecord")
            .filter(|record| record.is_object())
            .cloned(),
    )
}

pub(super) fn parse_summary(value: &Value) -> LiveSessionSummary {
    let status = &value["status"];
    let (pending_seq, pending_record) = pending_at(value);
    LiveSessionSummary {
        tab_id: value["tabId"].as_str().unwrap_or_default().to_string(),
        instance_id: value["instanceId"].as_str().unwrap_or_default().to_string(),
        pid: value["pid"]
            .as_u64()
            .or_else(|| status["pid"].as_u64())
            .unwrap_or(0) as u32,
        live: value["live"]
            .as_bool()
            .or_else(|| status["running"].as_bool())
            .unwrap_or(false),
        working: value["working"]
            .as_bool()
            .or_else(|| status["working"].as_bool())
            .unwrap_or(false),
        latest_seq: value["latestSeq"].as_u64().unwrap_or(0),
        oldest_available_seq: value["oldestAvailableSeq"].as_u64().unwrap_or(1),
        pending_approval_seq: pending_seq,
        pending_approval_record: pending_record,
        pre_spawn_watermark: watermark_at(value),
        model: status["model"].as_str().map(str::to_string),
        permission: status["permission"].as_str().map(str::to_string),
    }
}

pub(super) fn parse_host_snapshot(value: &Value) -> HostSnapshot {
    let mut snapshot = HostSnapshot {
        host_epoch: value["hostEpoch"].as_u64().unwrap_or(0),
        draining: value["draining"].as_bool().unwrap_or(false),
        sessions: std::collections::HashMap::new(),
    };
    if let Some(sessions) = value["sessions"].as_array() {
        for raw in sessions {
            let summary = parse_summary(raw);
            if !summary.tab_id.is_empty() {
                snapshot.sessions.insert(summary.tab_id.clone(), summary);
            }
        }
    }
    snapshot
}

pub(super) fn parse_attach_info(value: &Value) -> HotAttachInfo {
    let status = &value["status"];
    let (pending_seq, pending_record) = pending_at(value);
    HotAttachInfo {
        instance_id: value["instanceId"].as_str().unwrap_or_default().to_string(),
        latest_seq: value["latestSeq"].as_u64().unwrap_or(0),
        oldest_available_seq: value["oldestAvailableSeq"].as_u64().unwrap_or(1),
        overflow: value["overflow"].as_bool().unwrap_or(false),
        pending_approval_seq: pending_seq,
        pending_approval_record: pending_record,
        pre_spawn_watermark: watermark_at(value),
        running: status["running"].as_bool().unwrap_or(false),
        working: status["working"].as_bool().unwrap_or(false),
        pid: status["pid"].as_u64().unwrap_or(0) as u32,
        model: status["model"].as_str().map(str::to_string),
        permission: status["permission"].as_str().map(str::to_string),
    }
}
