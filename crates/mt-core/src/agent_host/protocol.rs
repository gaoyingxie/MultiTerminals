//! Loopback NDJSON wire protocol, discovery record, and frame helpers for the
//! background `--agent-host` process.

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use mt_host::fs_atomic::atomic_write;

use crate::chat_process::{ChatProcessSpec, PromptImage};
use crate::host_spi::{SingleTurnEvent, SingleTurnRequest};

pub use super::protocol_mutex::{
    acquire_boot_mutex, acquire_live_mutex, mutex_names, NamedMutex,
};
use super::session_buf::{PreSpawnWatermark, SessionItem};

pub const PROTOCOL_VERSION: u32 = 2;
pub const MIN_COMPATIBLE_PROTOCOL: u32 = 2;
pub const DISCOVERY_FILE: &str = "agent-host.json";
/// 64 MiB fits a 20 MB raw image (~26.7 MB base64) plus JSON envelope with room
/// to spare. `read_line_bounded` still buffers incrementally (never pre-allocates
/// this cap) and aborts the connection on an oversized frame, so memory stays bounded.
pub const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientRole {
    Controller,
    Observer,
    Bridge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloRequest {
    pub protocol: u32,
    pub token: String,
    pub client_id: String,
    pub role: ClientRole,
}

/// Everything the UI resolves before spawning so the host needs no plugin state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchEnvelope {
    pub spec: ChatProcessSpec,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_mcp_json: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_mcp_config: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visuals_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_spawn_watermark: Option<PreSpawnWatermark>,
}

impl LaunchEnvelope {
    pub fn from_spec(spec: ChatProcessSpec) -> Self {
        Self {
            spec,
            extra_env: BTreeMap::new(),
            system_prompt: None,
            claude_mcp_json: None,
            codex_mcp_config: None,
            visuals_dir: None,
            pre_spawn_watermark: None,
        }
    }
}
/// Resolved launch context for a single-turn automation executed by the host.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SingleTurnRunContext {
    pub extra_env: BTreeMap<String, String>,
    pub clear_env_keys: Vec<String>,
    pub guidance: Option<String>,
    pub claude_mcp_config_path: Option<String>,
    pub codex_mcp_config: serde_json::Map<String, Value>,
    pub pi_mcp_env: Option<(String, String)>,
}

impl SingleTurnRunContext {
    pub fn from_runtime(
        extra_env: Vec<(String, String)>,
        clear_env_keys: Vec<String>,
        guidance: Option<String>,
        mcp: crate::host_spi::SessionMcpConfig,
    ) -> Self {
        Self {
            extra_env: extra_env.into_iter().collect(),
            clear_env_keys,
            guidance,
            claude_mcp_config_path: mcp
                .claude_mcp_config_path
                .map(|path| path.display().to_string()),
            codex_mcp_config: mcp.codex_mcp_config,
            pi_mcp_env: mcp.pi_mcp_env,
        }
    }

    pub fn mcp_config(&self) -> crate::host_spi::SessionMcpConfig {
        crate::host_spi::SessionMcpConfig {
            claude_mcp_config_path: self
                .claude_mcp_config_path
                .as_deref()
                .filter(|path| !path.trim().is_empty())
                .map(PathBuf::from),
            codex_mcp_config: self.codex_mcp_config.clone(),
            pi_mcp_env: self.pi_mcp_env.clone(),
        }
    }
}

/// Every client-to-host frame. `Hello` is the first frame on a connection; the
/// rest share the `{"type":"req","rid":N,"op":...}` envelope from the design.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Hello(HelloRequest),
    Ping { rid: u64 },
    Stats { rid: u64 },
    ListSessions { rid: u64 },
    OpenSession { rid: u64, envelope: Box<LaunchEnvelope> },
    AttachSession { rid: u64, tab_id: String, after_seq: u64 },
    SendLine {
        rid: u64,
        tab_id: String,
        line: String,
        client_op_id: Option<String>,
    },
    SendPrompt {
        rid: u64,
        tab_id: String,
        agent: String,
        text: String,
        client_op_id: Option<String>,
    },
    SendPromptImages {
        rid: u64,
        tab_id: String,
        agent: String,
        text: String,
        images: Vec<PromptImage>,
        client_op_id: Option<String>,
    },
    CloseSession { rid: u64, tab_id: String, reason: String },
    SoftDrain { rid: u64, reason: Option<String> },
    ShutdownIfIdle { rid: u64 },
    ShutdownAll { rid: u64 },
    Orch { rid: u64, op: String, payload: Value },
    SubscribeOrchEvents { rid: u64 },
    ParentSessionState { rid: u64, session_id: String },
    RunSingleTurn {
        rid: u64,
        request: Box<SingleTurnRequest>,
        context: SingleTurnRunContext,
    },
}

impl Request {
    pub fn rid(&self) -> Option<u64> {
        match self {
            Self::Hello(_) => None,
            Self::Ping { rid }
            | Self::Stats { rid }
            | Self::ListSessions { rid }
            | Self::OpenSession { rid, .. }
            | Self::AttachSession { rid, .. }
            | Self::SendLine { rid, .. }
            | Self::SendPrompt { rid, .. }
            | Self::SendPromptImages { rid, .. }
            | Self::CloseSession { rid, .. }
            | Self::SoftDrain { rid, .. }
            | Self::ShutdownIfIdle { rid }
            | Self::ShutdownAll { rid }
            | Self::Orch { rid, .. }
            | Self::SubscribeOrchEvents { rid }
            | Self::ParentSessionState { rid, .. }
            | Self::RunSingleTurn { rid, .. } => Some(*rid),
        }
    }
}

fn req_frame(rid: u64, op: &str) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::new();
    map.insert("type".into(), Value::String("req".into()));
    map.insert("rid".into(), json!(rid));
    map.insert("op".into(), Value::String(op.into()));
    map
}

impl Serialize for Request {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let value = match self {
            Self::Hello(hello) => json!({
                "type": "hello",
                "protocol": hello.protocol,
                "token": hello.token,
                "clientId": hello.client_id,
                "role": hello.role,
            }),
            Self::Ping { rid } => json!({ "type": "req", "rid": rid, "op": "ping" }),
            Self::Stats { rid } => json!({ "type": "req", "rid": rid, "op": "stats" }),
            Self::ListSessions { rid } => {
                json!({ "type": "req", "rid": rid, "op": "list_sessions" })
            }
            Self::OpenSession { rid, envelope } => json!({
                "type": "req", "rid": rid, "op": "open", "envelope": envelope,
            }),
            Self::AttachSession { rid, tab_id, after_seq } => json!({
                "type": "req", "rid": rid, "op": "attach",
                "tabId": tab_id, "afterSeq": after_seq,
            }),
            Self::SendLine { rid, tab_id, line, client_op_id } => {
                let mut map = req_frame(*rid, "send");
                map.insert("tabId".into(), json!(tab_id));
                map.insert("line".into(), json!(line));
                if let Some(op_id) = client_op_id {
                    map.insert("clientOpId".into(), json!(op_id));
                }
                Value::Object(map)
            }
            Self::SendPrompt { rid, tab_id, agent, text, client_op_id } => {
                let mut map = req_frame(*rid, "send_prompt");
                map.insert("tabId".into(), json!(tab_id));
                map.insert("agent".into(), json!(agent));
                map.insert("text".into(), json!(text));
                if let Some(op_id) = client_op_id {
                    map.insert("clientOpId".into(), json!(op_id));
                }
                Value::Object(map)
            }
            Self::SendPromptImages { rid, tab_id, agent, text, images, client_op_id } => {
                let mut map = req_frame(*rid, "send_prompt_images");
                map.insert("tabId".into(), json!(tab_id));
                map.insert("agent".into(), json!(agent));
                map.insert("text".into(), json!(text));
                map.insert("images".into(), json!(images));
                if let Some(op_id) = client_op_id {
                    map.insert("clientOpId".into(), json!(op_id));
                }
                Value::Object(map)
            }
            Self::CloseSession { rid, tab_id, reason } => json!({
                "type": "req", "rid": rid, "op": "close",
                "tabId": tab_id, "reason": reason,
            }),
            Self::SoftDrain { rid, reason } => json!({
                "type": "req", "rid": rid, "op": "soft_drain", "reason": reason,
            }),
            Self::ShutdownIfIdle { rid } => {
                json!({ "type": "req", "rid": rid, "op": "shutdown_if_idle" })
            }
            Self::ShutdownAll { rid } => {
                json!({ "type": "req", "rid": rid, "op": "shutdown_all" })
            }
            Self::Orch { rid, op, payload } => json!({
                "type": "req", "rid": rid, "op": "orch", "orchOp": op, "payload": payload,
            }),
            Self::SubscribeOrchEvents { rid } => {
                json!({ "type": "req", "rid": rid, "op": "subscribe_orch_events" })
            }
            Self::ParentSessionState { rid, session_id } => json!({
                "type": "req", "rid": rid, "op": "parent_session_state", "sessionId": session_id,
            }),
            Self::RunSingleTurn { rid, request, context } => json!({
                "type": "req", "rid": rid, "op": "run_single_turn",
                "request": request, "context": context,
            }),
        };
        value.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Request {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct RawFrame {
            #[serde(rename = "type")]
            kind: String,
            protocol: Option<u32>,
            token: Option<String>,
            client_id: Option<String>,
            role: Option<ClientRole>,
            rid: Option<u64>,
            op: Option<String>,
            envelope: Option<LaunchEnvelope>,
            tab_id: Option<String>,
            after_seq: Option<u64>,
            line: Option<String>,
            agent: Option<String>,
            text: Option<String>,
            images: Option<Vec<PromptImage>>,
            client_op_id: Option<String>,
            reason: Option<String>,
            orch_op: Option<String>,
            payload: Option<Value>,
            session_id: Option<String>,
            request: Option<SingleTurnRequest>,
            context: Option<SingleTurnRunContext>,
        }

        fn required<T, E: serde::de::Error>(
            value: Option<T>,
            field: &'static str,
        ) -> Result<T, E> {
            value.ok_or_else(|| E::missing_field(field))
        }

        let raw = RawFrame::deserialize(deserializer)?;
        match raw.kind.as_str() {
            "hello" => Ok(Self::Hello(HelloRequest {
                protocol: required(raw.protocol, "protocol")?,
                token: required(raw.token, "token")?,
                client_id: required(raw.client_id, "clientId")?,
                role: required(raw.role, "role")?,
            })),
            "req" => {
                let rid = required(raw.rid, "rid")?;
                let op = required(raw.op, "op")?;
                match op.as_str() {
                    "ping" => Ok(Self::Ping { rid }),
                    "stats" => Ok(Self::Stats { rid }),
                    "list_sessions" => Ok(Self::ListSessions { rid }),
                    "open" => Ok(Self::OpenSession {
                        rid,
                        envelope: Box::new(required(raw.envelope, "envelope")?),
                    }),
                    "attach" => Ok(Self::AttachSession {
                        rid,
                        tab_id: required(raw.tab_id, "tabId")?,
                        after_seq: raw.after_seq.unwrap_or(0),
                    }),
                    "send" => Ok(Self::SendLine {
                        rid,
                        tab_id: required(raw.tab_id, "tabId")?,
                        line: required(raw.line, "line")?,
                        client_op_id: raw.client_op_id,
                    }),
                    "send_prompt" => Ok(Self::SendPrompt {
                        rid,
                        tab_id: required(raw.tab_id, "tabId")?,
                        agent: required(raw.agent, "agent")?,
                        text: required(raw.text, "text")?,
                        client_op_id: raw.client_op_id,
                    }),
                    "send_prompt_images" => Ok(Self::SendPromptImages {
                        rid,
                        tab_id: required(raw.tab_id, "tabId")?,
                        agent: required(raw.agent, "agent")?,
                        text: required(raw.text, "text")?,
                        images: raw.images.unwrap_or_default(),
                        client_op_id: raw.client_op_id,
                    }),
                    "close" => Ok(Self::CloseSession {
                        rid,
                        tab_id: required(raw.tab_id, "tabId")?,
                        reason: raw.reason.unwrap_or_default(),
                    }),
                    "soft_drain" | "mark_soft_drain" => Ok(Self::SoftDrain {
                        rid,
                        reason: raw.reason,
                    }),
                    "shutdown_if_idle" => Ok(Self::ShutdownIfIdle { rid }),
                    "shutdown_all" => Ok(Self::ShutdownAll { rid }),
                    "orch" => Ok(Self::Orch {
                        rid,
                        op: required(raw.orch_op, "orchOp")?,
                        payload: raw.payload.unwrap_or(Value::Null),
                    }),
                    "subscribe_orch_events" => Ok(Self::SubscribeOrchEvents { rid }),
                    "parent_session_state" => Ok(Self::ParentSessionState {
                        rid,
                        session_id: required(raw.session_id, "sessionId")?,
                    }),
                    "run_single_turn" => Ok(Self::RunSingleTurn {
                        rid,
                        request: Box::new(required(raw.request, "request")?),
                        context: raw.context.unwrap_or_default(),
                    }),
                    other => Err(serde::de::Error::unknown_variant(
                        other,
                        &[
                            "ping", "stats", "list_sessions", "open", "attach", "send",
                            "send_prompt", "send_prompt_images", "close", "soft_drain",
                            "shutdown_if_idle", "shutdown_all", "orch", "subscribe_orch_events",
                            "parent_session_state", "run_single_turn",
                        ],
                    )),
                }
            }
            other => Err(serde::de::Error::unknown_variant(other, &["hello", "req"])),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Response {
    Ready {
        protocol: u32,
        #[serde(rename = "appVersion")]
        app_version: String,
        pid: u32,
        #[serde(rename = "hostEpoch")]
        host_epoch: u64,
        draining: bool,
    },
    Reply {
        rid: u64,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    #[serde(rename = "ev")]
    Event {
        #[serde(rename = "tabId")]
        tab_id: String,
        #[serde(rename = "instanceId")]
        instance_id: String,
        replay: bool,
        items: Vec<SessionItem>,
    },
    OrchEvent {
        event: Value,
    },
    TurnEvent {
        #[serde(rename = "runId")]
        run_id: String,
        event: SingleTurnEvent,
    },
}

impl Response {
    pub fn ready(
        protocol: u32,
        app_version: impl Into<String>,
        pid: u32,
        host_epoch: u64,
        draining: bool,
    ) -> Self {
        Self::Ready {
            protocol,
            app_version: app_version.into(),
            pid,
            host_epoch,
            draining,
        }
    }

    pub fn ok(rid: u64, result: Value) -> Self {
        Self::Reply {
            rid,
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(rid: u64, message: impl Into<String>) -> Self {
        Self::Reply {
            rid,
            ok: false,
            result: None,
            error: Some(message.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryRecord {
    pub protocol: u32,
    pub min_compatible_protocol: u32,
    pub app_version: String,
    pub addr: String,
    pub token: String,
    pub pid: u32,
    pub host_epoch: u64,
    pub draining: bool,
    pub started_at: String,
}

pub fn discovery_path(data_dir: &Path) -> PathBuf {
    data_dir.join(DISCOVERY_FILE)
}

pub fn write_discovery(data_dir: &Path, record: &DiscoveryRecord) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?;
    atomic_write(&discovery_path(data_dir), &bytes)
}

pub fn read_discovery(data_dir: &Path) -> Option<DiscoveryRecord> {
    let raw = std::fs::read_to_string(discovery_path(data_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Remove the discovery file only when it still names this process, so a
/// draining old host never deletes a newer host's record.
pub fn remove_discovery_if_owned(data_dir: &Path, pid: u32) {
    let path = discovery_path(data_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(record) = serde_json::from_str::<DiscoveryRecord>(&raw) else {
        return;
    };
    if record.pid == pid {
        let _ = std::fs::remove_file(&path);
    }
}

/// Read one newline-terminated frame without ever buffering more than `max`
/// bytes, so a malformed or hostile peer cannot exhaust memory.
pub fn read_line_bounded<R: BufRead>(reader: &mut R, max: usize) -> Result<Option<String>, String> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().map_err(|e| e.to_string())?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        let newline = available.iter().position(|&byte| byte == b'\n');
        let take = newline.map_or(available.len(), |index| index + 1);
        if buf.len().saturating_add(take) > max {
            return Err(format!("frame exceeds {max} bytes"));
        }
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        if newline.is_some() {
            break;
        }
    }
    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|e| format!("frame is not UTF-8: {e}"))
}

/// Serialize one NDJSON frame with a trailing newline, enforcing the line-size cap.
pub fn encode_line<T: Serialize>(value: &T) -> Result<String, String> {
    let mut line = serde_json::to_string(value).map_err(|e| e.to_string())?;
    if line.len() >= MAX_LINE_BYTES {
        return Err(format!("frame exceeds {MAX_LINE_BYTES} bytes"));
    }
    line.push('\n');
    Ok(line)
}

pub fn write_json_line<W: Write, T: Serialize>(writer: &mut W, value: &T) -> Result<(), String> {
    let line = encode_line(value)?;
    writer
        .write_all(line.as_bytes())
        .and_then(|()| writer.flush())
        .map_err(|e| e.to_string())
}
