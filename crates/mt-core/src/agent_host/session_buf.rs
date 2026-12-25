//! Per-session event log: monotonic `seq`, bounded hot ring, bounded JSONL spill,
//! and pending-approval bookkeeping. DTO types live in `session_buf_types`.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;

pub use super::session_buf_types::*;

pub struct SessionEventLog {
    spill_path: PathBuf,
    spill: Option<File>,
    spill_bytes: u64,
    spill_capped: bool,
    spill_failed: bool,
    spill_last_seq: u64,
    ring: VecDeque<SessionItem>,
    ring_bytes: usize,
    latest_seq: u64,
    pre_spawn_watermark: PreSpawnWatermark,
    pending_approval_seq: Option<u64>,
    pending_approval_record: Option<Value>,
    config: SessionLogConfig,
}

impl SessionEventLog {
    pub fn new(
        data_dir: &Path,
        tab_id: &str,
        pre_spawn_watermark: PreSpawnWatermark,
        config: SessionLogConfig,
    ) -> Self {
        let spill_path = spill_path_for(data_dir, tab_id);
        let spill = open_spill(&spill_path);
        let spill_failed = spill.is_none();
        Self {
            spill_path,
            spill,
            spill_bytes: 0,
            spill_capped: false,
            spill_failed,
            spill_last_seq: 0,
            ring: VecDeque::new(),
            ring_bytes: 0,
            latest_seq: 0,
            pre_spawn_watermark,
            pending_approval_seq: None,
            pending_approval_record: None,
            config,
        }
    }

    pub fn spill_path(&self) -> &Path {
        &self.spill_path
    }

    pub fn spill_capped(&self) -> bool {
        self.spill_capped
    }

    pub fn pre_spawn_watermark(&self) -> &PreSpawnWatermark {
        &self.pre_spawn_watermark
    }

    pub fn latest_seq(&self) -> u64 {
        self.latest_seq
    }

    pub fn ring_oldest_seq(&self) -> u64 {
        self.ring
            .front()
            .map(|item| item.seq)
            .unwrap_or_else(|| self.latest_seq.saturating_add(1))
    }

    pub fn oldest_available_seq(&self) -> u64 {
        if self.latest_seq == 0 {
            return 1;
        }
        let ring_oldest = self.ring_oldest_seq();
        let spill_contiguous = !self.spill_failed
            && self.spill.is_some()
            && self.spill_last_seq > 0
            && self.spill_last_seq.saturating_add(1) >= ring_oldest;
        if spill_contiguous {
            1
        } else {
            ring_oldest.min(self.latest_seq)
        }
    }

    pub fn pending_approval(&self) -> (Option<u64>, Option<Value>) {
        (
            self.pending_approval_seq,
            self.pending_approval_record.clone(),
        )
    }

    pub fn append_wire(&mut self, record: Value) -> SessionItem {
        let transition = approval_transition(&record);
        let item = self.append_item(|seq| SessionItem::wire(seq, record));
        match transition {
            ApprovalTransition::Set => {
                self.pending_approval_seq = Some(item.seq);
                self.pending_approval_record = item.record.clone();
            }
            ApprovalTransition::Clear => self.clear_pending_approval(),
            ApprovalTransition::ClearId(id) => self.clear_pending_by(|record| {
                record.get("id") == Some(&id) || record.get("request_id") == Some(&id)
            }),
            ApprovalTransition::None => {}
        }
        item
    }

    pub fn append_stderr(&mut self, line: String) -> SessionItem {
        self.append_item(|seq| SessionItem::stderr(seq, line))
    }

    pub fn append_bad(&mut self, line: String, error: String) -> SessionItem {
        self.append_item(|seq| SessionItem::bad(seq, line, error))
    }

    pub fn append_exit(&mut self, code: Option<i32>, reason: String) -> SessionItem {
        self.clear_pending_approval();
        self.append_item(|seq| SessionItem::exit(seq, code, reason))
    }

    pub fn observe_outbound(&mut self, value: &Value) {
        let kind = value.get("type").and_then(Value::as_str);
        match kind {
            Some("control_response") => {
                let id = value
                    .pointer("/response/request_id")
                    .or_else(|| value.get("request_id"));
                if let Some(id) = id.cloned() {
                    self.clear_pending_by(|record| {
                        record.get("request_id") == Some(&id) || record.get("id") == Some(&id)
                    });
                } else {
                    self.clear_pending_approval();
                }
            }
            Some("extension_ui_response") => {
                if let Some(id) = value.get("id").cloned() {
                    self.clear_pending_by(|record| record.get("id") == Some(&id));
                }
            }
            _ if value.get("method").is_none() && value.get("id").is_some() => {
                if let Some(id) = value.get("id").cloned() {
                    self.clear_pending_by(|record| record.get("id") == Some(&id));
                }
            }
            _ => {}
        }
    }

    pub fn replay_after(&self, after_seq: u64) -> ReplayResult {
        let (pending_seq, pending_record) = self.pending_approval();
        let oldest = self.oldest_available_seq();
        let base = ReplayResult {
            items: Vec::new(),
            overflow: false,
            latest_seq: self.latest_seq,
            oldest_available_seq: oldest,
            pending_approval_seq: pending_seq,
            pending_approval_record: pending_record,
            pre_spawn_watermark: self.pre_spawn_watermark.clone(),
        };
        if after_seq >= self.latest_seq {
            return base;
        }
        let start = after_seq.saturating_add(1);
        if start < oldest {
            return ReplayResult {
                overflow: true,
                ..base
            };
        }
        let ring_first = self.ring_oldest_seq();
        // Fallback earliest contiguous seq if spill cannot serve `start..ring_first`:
        // never claim seq 1 is replayable when only `ring_first..=latest` can be read.
        let contiguous_oldest = ring_first;
        let mut items = Vec::new();
        if start < ring_first {
            let Some(spill_items) = self.read_spill_range(start, ring_first) else {
                return ReplayResult {
                    overflow: true,
                    oldest_available_seq: contiguous_oldest,
                    ..base
                };
            };
            items.extend(spill_items);
        }
        for item in &self.ring {
            if item.seq >= start {
                items.push(item.clone());
            }
        }
        let mut expected = start;
        for item in &items {
            if item.seq != expected {
                return ReplayResult {
                    overflow: true,
                    oldest_available_seq: contiguous_oldest,
                    ..base
                };
            }
            expected = expected.saturating_add(1);
        }
        if expected != self.latest_seq.saturating_add(1) {
            return ReplayResult {
                overflow: true,
                oldest_available_seq: contiguous_oldest,
                ..base
            };
        }
        ReplayResult { items, ..base }
    }

    pub fn clear_pending_approval(&mut self) {
        self.pending_approval_seq = None;
        self.pending_approval_record = None;
    }

    pub fn delete_spill(&mut self) {
        self.spill.take();
        self.spill_failed = true;
        let _ = std::fs::remove_file(&self.spill_path);
    }

    fn clear_pending_by(&mut self, matches: impl FnOnce(&Value) -> bool) {
        let cleared = self
            .pending_approval_record
            .as_ref()
            .is_some_and(matches);
        if cleared {
            self.clear_pending_approval();
        }
    }

    fn append_item(&mut self, make: impl FnOnce(u64) -> SessionItem) -> SessionItem {
        let seq = self.latest_seq.saturating_add(1);
        let item = make(seq);
        self.latest_seq = seq;
        let size = serde_json::to_vec(&item).map(|v| v.len()).unwrap_or(0);
        self.ring.push_back(item.clone());
        self.ring_bytes = self.ring_bytes.saturating_add(size);
        while self.ring.len() > self.config.ring_max_entries
            || self.ring_bytes > self.config.ring_max_bytes
        {
            if self.ring.len() <= 1 {
                break;
            }
            if let Some(dropped) = self.ring.pop_front() {
                let dropped_size = serde_json::to_vec(&dropped).map(|v| v.len()).unwrap_or(0);
                self.ring_bytes = self.ring_bytes.saturating_sub(dropped_size);
            } else {
                break;
            }
        }
        self.append_spill(&item);
        item
    }

    fn append_spill(&mut self, item: &SessionItem) {
        if self.spill_capped {
            return;
        }
        let Some(file) = self.spill.as_mut() else {
            self.spill_capped = true;
            return;
        };
        let Ok(mut line) = serde_json::to_vec(item) else {
            self.spill_capped = true;
            self.spill_failed = true;
            return;
        };
        line.push(b'\n');
        let next = self.spill_bytes.saturating_add(line.len() as u64);
        if next > self.config.spill_max_bytes {
            self.spill_capped = true;
            return;
        }
        if file.write_all(&line).is_err() {
            self.spill_capped = true;
            self.spill_failed = true;
            return;
        }
        self.spill_bytes = next;
        self.spill_last_seq = item.seq;
    }

    fn read_spill_range(&self, from: u64, until: u64) -> Option<Vec<SessionItem>> {
        let file = File::open(&self.spill_path).ok()?;
        let reader = BufReader::new(file);
        let mut out = Vec::new();
        for line in reader.lines() {
            let line = line.ok()?;
            if line.trim().is_empty() {
                continue;
            }
            let item: SessionItem = serde_json::from_str(&line).ok()?;
            if item.seq >= until {
                break;
            }
            if item.seq >= from {
                out.push(item);
            }
        }
        Some(out)
    }
}

impl Drop for SessionEventLog {
    fn drop(&mut self) {
        self.spill.take();
        let _ = std::fs::remove_file(&self.spill_path);
    }
}

enum ApprovalTransition {
    None,
    Set,
    Clear,
    ClearId(Value),
}

fn approval_transition(record: &Value) -> ApprovalTransition {
    let kind = record.get("type").and_then(Value::as_str);
    let method = record.get("method").and_then(Value::as_str);
    if kind == Some("control_request") && record.get("request").is_some() {
        return ApprovalTransition::Set;
    }
    if kind == Some("extension_ui_request") {
        let is_prompt = record.get("id").is_some_and(|id| !id.is_null())
            && matches!(method, Some("select" | "confirm" | "input" | "editor"));
        return if is_prompt { ApprovalTransition::Set } else { ApprovalTransition::None };
    }
    if let Some(method) = method {
        if method == "serverRequest/resolved" {
            if let Some(id) = record.pointer("/params/requestId") {
                return ApprovalTransition::ClearId(id.clone());
            }
            return ApprovalTransition::None;
        }
        if record.get("id").is_some_and(|id| !id.is_null()) {
            return ApprovalTransition::Set;
        }
    }
    if matches!(kind, Some("result" | "agent_end" | "agent_settled"))
        || matches!(method, Some("turn/completed" | "turn/failed"))
    {
        return ApprovalTransition::Clear;
    }
    ApprovalTransition::None
}

fn open_spill(path: &Path) -> Option<File> {
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return None;
        }
    }
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .ok()
}
