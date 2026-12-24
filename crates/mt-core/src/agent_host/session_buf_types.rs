//! Event/watermark DTOs and helpers shared by the session buffer and its callers.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::chat_process::ChatProcessSpec;

pub const RING_MAX_ENTRIES: usize = 4096;
pub const RING_MAX_BYTES: usize = 8 * 1024 * 1024;
pub const SPILL_MAX_BYTES: u64 = 16 * 1024 * 1024;
pub const SPILL_DIR: &str = "chat-spill";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionItem {
    pub seq: u64,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl SessionItem {
    pub fn wire(seq: u64, record: Value) -> Self {
        Self {
            seq,
            kind: "wire".into(),
            record: Some(record),
            line: None,
            error: None,
            code: None,
            reason: None,
        }
    }

    pub fn stderr(seq: u64, line: String) -> Self {
        Self {
            seq,
            kind: "stderr".into(),
            record: None,
            line: Some(line),
            error: None,
            code: None,
            reason: None,
        }
    }

    pub fn bad(seq: u64, line: String, error: String) -> Self {
        Self {
            seq,
            kind: "bad".into(),
            record: None,
            line: Some(line),
            error: Some(error),
            code: None,
            reason: None,
        }
    }

    pub fn exit(seq: u64, code: Option<i32>, reason: String) -> Self {
        Self {
            seq,
            kind: "exit".into(),
            record: None,
            line: None,
            error: None,
            code,
            reason: Some(reason),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PreSpawnWatermark {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entries: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
pub struct SessionLogConfig {
    pub ring_max_entries: usize,
    pub ring_max_bytes: usize,
    pub spill_max_bytes: u64,
}

impl Default for SessionLogConfig {
    fn default() -> Self {
        Self {
            ring_max_entries: RING_MAX_ENTRIES,
            ring_max_bytes: RING_MAX_BYTES,
            spill_max_bytes: SPILL_MAX_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReplayResult {
    pub items: Vec<SessionItem>,
    pub overflow: bool,
    pub latest_seq: u64,
    pub oldest_available_seq: u64,
    pub pending_approval_seq: Option<u64>,
    pub pending_approval_record: Option<Value>,
    pub pre_spawn_watermark: PreSpawnWatermark,
}

pub fn spill_path_for(data_dir: &Path, tab_id: &str) -> PathBuf {
    let safe: String = tab_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    data_dir.join(SPILL_DIR).join(format!("{safe}.jsonl"))
}

pub fn sweep_spill_dir(data_dir: &Path) {
    let dir = data_dir.join(SPILL_DIR);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(path);
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Capture the native-transcript watermark that separates pre-spawn history from
/// the live `seq = 1..N` event stream. Only resuming sessions (`fresh == Some(false)`)
/// can have prior history.
pub fn capture_pre_spawn_watermark(spec: &ChatProcessSpec) -> PreSpawnWatermark {
    if spec.fresh != Some(false) {
        return PreSpawnWatermark::default();
    }
    let candidate = spec.session_file.clone().or_else(|| {
        let agent = spec.agent.as_deref().unwrap_or("pi");
        if agent != "claude" {
            return None;
        }
        let home = mt_host::paths::home_dir();
        let cwd = spec.cwd.clone();
        let id = spec.session_id.as_deref()?;
        crate::agent_session::transcript_path_for(&home, &cwd, id)
    });
    let Some(path) = candidate else {
        return PreSpawnWatermark::default();
    };
    let path_ref = Path::new(&path);
    let Ok(meta) = std::fs::metadata(path_ref) else {
        return PreSpawnWatermark {
            path: Some(path),
            bytes: 0,
            entries: None,
        };
    };
    let agent = spec.agent.as_deref().unwrap_or("pi");
    let entries = (agent == "pi").then(|| count_lines(path_ref)).flatten();
    PreSpawnWatermark {
        path: Some(path),
        bytes: meta.len(),
        entries,
    }
}

fn count_lines(path: &Path) -> Option<u64> {
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);
    Some(reader.lines().count() as u64)
}

pub fn status_json(
    running: bool,
    pid: u32,
    code: Option<i32>,
    working: bool,
    stderr: &[String],
    model: Option<&str>,
    permission: Option<&str>,
    pending_approval_seq: Option<u64>,
) -> Value {
    json!({
        "running": running,
        "pid": pid,
        "code": code,
        "working": working,
        "stderr": stderr,
        "model": model,
        "permission": permission,
        "pendingApprovalSeq": pending_approval_seq,
    })
}
