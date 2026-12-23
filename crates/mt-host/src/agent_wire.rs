//! Canonical wire protocol decoder shared across `mt-core`, plugins, and chat engines.
//!
//! Normalizes Pi RPC, Claude Code `stream-json`, and Codex app-server JSON-RPC
//! stdout records into a single UI-agnostic [`NormalizedTurnEvent`] stream.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::agent_kind::AgentKind;

/// Standardized completion state for a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnStopReason {
    Completed,
    Error,
    Aborted,
}

/// Token and cost usage observed on an agent wire stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct WireUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// Cost in USD when reported by the agent.
    pub cost_usd: Option<f64>,
    /// True for turn-level cumulative summaries (e.g. Claude `result`) rather than per-message deltas.
    pub is_total_cost: bool,
}

impl WireUsage {
    pub const fn has_tokens(&self) -> bool {
        self.input_tokens > 0
            || self.output_tokens > 0
            || self.cache_read_tokens > 0
            || self.cache_write_tokens > 0
    }

    pub const fn cache_tokens(&self) -> u64 {
        self.cache_read_tokens.saturating_add(self.cache_write_tokens)
    }

    pub fn is_empty(&self) -> bool {
        !self.has_tokens() && self.cost_usd.is_none()
    }
}

/// Category of an approval or server control request initiated by an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireApprovalKind {
    ToolUse,
    CommandExecution,
    FileChange,
    Permissions,
    UserInput,
    McpElicitation,
    Other(String),
}

/// Structured approval or server control request decoded from the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireApproval {
    pub request_id: Value,
    pub kind: WireApprovalKind,
    pub tool_name: Option<String>,
    pub payload: Value,
    pub is_approval_pause: bool,
}

/// Canonical, UI-agnostic turn event decoded from Pi, Claude, or Codex JSONL stdout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum NormalizedTurnEvent {
    SessionDiscovered { session_id: String, request_id: Option<Value> },
    TurnStarted { thread_id: Option<String>, turn_id: Option<String> },
    TextDelta(String),
    ThinkingDelta(String),
    AssistantMessage { text: String, stop_reason: Option<String> },
    ToolStarted { id: Option<String>, name: String, args: Value, item_kind: Option<String> },
    ToolUpdated { id: Option<String>, name: Option<String>, delta: Value },
    ToolFinished { id: Option<String>, name: Option<String>, output: Value, is_error: bool },
    ApprovalRequested(WireApproval),
    ApprovalResolved { request_id: Value },
    ControlReply {
        request_id: Option<Value>,
        command: Option<String>,
        ok: bool,
        payload: Value,
        error: Option<String>,
    },
    UsageObserved { usage: WireUsage, model: Option<String> },
    TurnError { message: String, will_retry: bool, fatal: bool },
    TurnRecovered,
    TurnEnded {
        stop_reason: TurnStopReason,
        result_text: Option<String>,
        error: Option<String>,
        will_retry: bool,
    },
    TurnSettled { aborted: bool },
}

/// Thin per-agent wire protocol decoder.
pub trait AgentDriver: Send + Sync {
    fn kind(&self) -> AgentKind;
    fn decode_record(&self, record: &Value) -> Vec<NormalizedTurnEvent>;
}

pub struct PiWireDriver;
pub struct ClaudeWireDriver;
pub struct CodexWireDriver;

static PI_DRIVER: PiWireDriver = PiWireDriver;
static CLAUDE_DRIVER: ClaudeWireDriver = ClaudeWireDriver;
static CODEX_DRIVER: CodexWireDriver = CodexWireDriver;

/// Return the canonical [`AgentDriver`] for `agent`.
pub fn driver_for(agent: AgentKind) -> &'static dyn AgentDriver {
    match agent {
        AgentKind::Pi => &PI_DRIVER,
        AgentKind::Claude => &CLAUDE_DRIVER,
        AgentKind::Codex => &CODEX_DRIVER,
    }
}

/// Uniform wire decoder facade bound to a single [`AgentKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentWireDecoder {
    agent: AgentKind,
}

impl AgentWireDecoder {
    pub const fn new(agent: AgentKind) -> Self { Self { agent } }
    pub const fn agent(&self) -> AgentKind { self.agent }
    pub fn driver(&self) -> &'static dyn AgentDriver { driver_for(self.agent) }
    pub fn decode_record(&self, record: &Value) -> Vec<NormalizedTurnEvent> {
        self.driver().decode_record(record)
    }
    pub fn decode_line(&self, line: &str) -> Result<Vec<NormalizedTurnEvent>, String> {
        decode_wire_line(self.agent, line)
    }
}

/// Decode one JSONL stdout line for `agent`. Blank lines decode to an empty vec.
pub fn decode_wire_line(agent: AgentKind, line: &str) -> Result<Vec<NormalizedTurnEvent>, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let record: Value = serde_json::from_str(trimmed).map_err(|e| e.to_string())?;
    if !record.is_object() {
        return Err("not a JSON object".to_string());
    }
    Ok(decode_wire_record(agent, &record))
}

/// Decode an already-parsed JSON wire record for `agent`.
pub fn decode_wire_record(agent: AgentKind, record: &Value) -> Vec<NormalizedTurnEvent> {
    driver_for(agent).decode_record(record)
}

/// Read a non-negative integer field from a JSON object, tolerating float counts.
pub fn json_u64(obj: &Map<String, Value>, key: &str) -> u64 {
    obj.get(key)
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)))
        .unwrap_or(0)
}

/// Extract plain text from a string or an array of `{ "type": "text", "text": "..." }` blocks.
pub fn extract_text_blocks(content: Option<&Value>, joiner: &str) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter(|b| str_field(b, "type") == Some("text"))
            .filter_map(|b| str_field(b, "text"))
            .collect::<Vec<_>>()
            .join(joiner),
        _ => String::new(),
    }
}

/// Extract trimmed non-empty text blocks joined by `"\n"`.
pub fn extract_trimmed_text(content: &Value) -> Option<String> {
    if let Some(text) = content.as_str() {
        let trimmed = text.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_string());
    }
    let parts: Vec<&str> = content
        .as_array()?
        .iter()
        .filter(|b| str_field(b, "type") == Some("text"))
        .filter_map(|b| str_field(b, "text"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// Extract the best human-readable error message from a wire record or nested error object.
pub fn extract_record_error(record: &Value) -> Option<String> {
    for key in ["errorMessage", "finalError"] {
        if let Some(s) = non_empty(record.get(key)) {
            return Some(s.to_string());
        }
    }
    if let Some(err) = record.get("error") {
        if let Some(s) = non_empty(Some(err)).or_else(|| non_empty(err.get("message"))) {
            return Some(s.to_string());
        }
    }
    non_empty(record.get("message")).map(str::to_string)
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn opt_string(v: &Value, key: &str) -> Option<String> {
    str_field(v, key).map(str::to_string)
}

fn bool_field(v: &Value, key: &str) -> Option<bool> {
    v.get(key).and_then(Value::as_bool)
}

fn non_empty(val: Option<&Value>) -> Option<&str> {
    val.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn turn_error(message: String, will_retry: bool, fatal: bool) -> NormalizedTurnEvent {
    NormalizedTurnEvent::TurnError { message, will_retry, fatal }
}

fn is_busy_prompt_rejection(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("agent is already processing") || m.contains("while compaction is in progress")
}

fn pi_message_error(msg: &Value) -> Option<(TurnStopReason, String)> {
    let stop_reason = str_field(msg, "stopReason");
    let err_msg = extract_record_error(msg);
    if stop_reason == Some("error") || err_msg.is_some() {
        return Some((
            TurnStopReason::Error,
            err_msg.unwrap_or_else(|| "The turn ended with an error.".to_string()),
        ));
    }
    (stop_reason == Some("aborted"))
        .then(|| (TurnStopReason::Aborted, "The turn was aborted.".to_string()))
}

fn decode_pi_usage(msg: &Value) -> Option<WireUsage> {
    let u = msg.get("usage").and_then(Value::as_object)?;
    let cost_usd = u
        .get("cost")
        .and_then(|c| c.get("total"))
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c > 0.0);
    let usage = WireUsage {
        input_tokens: json_u64(u, "input"),
        output_tokens: json_u64(u, "output"),
        cache_read_tokens: json_u64(u, "cacheRead"),
        cache_write_tokens: json_u64(u, "cacheWrite"),
        cost_usd,
        is_total_cost: false,
    };
    (!usage.is_empty()).then_some(usage)
}

fn decode_claude_usage(obj: Option<&Value>, total_cost: Option<f64>, is_total_cost: bool) -> Option<WireUsage> {
    let (input_tokens, output_tokens, cache_read_tokens, cache_write_tokens) =
        match obj.and_then(Value::as_object) {
            Some(u) => (
                json_u64(u, "input_tokens"),
                json_u64(u, "output_tokens"),
                json_u64(u, "cache_read_input_tokens"),
                json_u64(u, "cache_creation_input_tokens"),
            ),
            None => (0, 0, 0, 0),
        };
    let usage = WireUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        cost_usd: total_cost.filter(|c| c.is_finite()),
        is_total_cost,
    };
    (!usage.is_empty()).then_some(usage)
}

impl AgentDriver for PiWireDriver {
    fn kind(&self) -> AgentKind { AgentKind::Pi }

    fn decode_record(&self, record: &Value) -> Vec<NormalizedTurnEvent> {
        let mut events = Vec::new();
        match str_field(record, "type").unwrap_or("") {
            "agent_start" => events.push(NormalizedTurnEvent::TurnStarted { thread_id: None, turn_id: None }),
            "message_update" => {
                if let Some(update) = record.get("assistantMessageEvent") {
                    if let Some(delta) = str_field(update, "delta") {
                        match str_field(update, "type").unwrap_or("") {
                            "thinking_delta" => events.push(NormalizedTurnEvent::ThinkingDelta(delta.to_string())),
                            "text_delta" | "" => events.push(NormalizedTurnEvent::TextDelta(delta.to_string())),
                            _ => {}
                        }
                    }
                }
            }
            "message_end" => {
                let Some(msg) = record.get("message") else { return events; };
                if str_field(msg, "role") != Some("assistant") {
                    return events;
                }
                if let Some(usage) = decode_pi_usage(msg) {
                    events.push(NormalizedTurnEvent::UsageObserved {
                        usage,
                        model: non_empty(msg.get("model")).map(str::to_string),
                    });
                }
                if let Some((_, err)) = pi_message_error(msg) {
                    events.push(turn_error(err, false, false));
                    return events;
                }
                let stop_reason = opt_string(msg, "stopReason");
                let text = extract_text_blocks(msg.get("content"), "");
                if !text.trim().is_empty() {
                    events.push(NormalizedTurnEvent::AssistantMessage { text, stop_reason });
                } else if stop_reason.is_some() {
                    events.push(NormalizedTurnEvent::TurnRecovered);
                }
            }
            "tool_execution_start" => events.push(NormalizedTurnEvent::ToolStarted {
                id: opt_string(record, "toolCallId"),
                name: str_field(record, "toolName").unwrap_or("").to_string(),
                args: record.get("args").cloned().unwrap_or(Value::Null),
                item_kind: None,
            }),
            "tool_execution_update" => events.push(NormalizedTurnEvent::ToolUpdated {
                id: opt_string(record, "toolCallId"),
                name: opt_string(record, "toolName"),
                delta: record.get("partialResult").or_else(|| record.get("delta")).cloned().unwrap_or(Value::Null),
            }),
            "tool_execution_end" => events.push(NormalizedTurnEvent::ToolFinished {
                id: opt_string(record, "toolCallId"),
                name: opt_string(record, "toolName"),
                output: record.get("result").cloned().unwrap_or(Value::Null),
                is_error: bool_field(record, "isError") == Some(true),
            }),
            "turn_end" => {
                if let Some(err) = record
                    .get("message")
                    .and_then(pi_message_error)
                    .map(|(_, msg)| msg)
                    .or_else(|| extract_record_error(record))
                {
                    events.push(turn_error(err, false, false));
                }
            }
            "auto_retry_end" => match bool_field(record, "success") {
                Some(true) => events.push(NormalizedTurnEvent::TurnRecovered),
                Some(false) => events.push(turn_error(
                    extract_record_error(record).unwrap_or_else(|| "Auto-retry failed.".to_string()),
                    false,
                    false,
                )),
                None => {}
            },
            "error" => events.push(turn_error(
                extract_record_error(record).unwrap_or_else(|| "The agent reported an error.".to_string()),
                false,
                false,
            )),
            "response" => {
                let command = opt_string(record, "command");
                let ok = bool_field(record, "success") == Some(true);
                let error = (!ok).then(|| extract_record_error(record)).flatten();
                events.push(NormalizedTurnEvent::ControlReply {
                    request_id: record.get("id").cloned(),
                    command: command.clone(),
                    ok,
                    payload: record.get("data").cloned().unwrap_or(Value::Null),
                    error: error.clone(),
                });
                if command.as_deref() == Some("prompt") && bool_field(record, "success") == Some(false) {
                    let msg = error.unwrap_or_else(|| "Prompt request failed.".to_string());
                    if is_busy_prompt_rejection(&msg) { return events; }
                    events.push(NormalizedTurnEvent::TurnEnded {
                        stop_reason: TurnStopReason::Error,
                        result_text: Some(msg.clone()),
                        error: Some(msg),
                        will_retry: false,
                    });
                }
            }
            "agent_end" => {
                let will_retry = bool_field(record, "willRetry") == Some(true);
                let messages = record.get("messages").and_then(Value::as_array);
                let last_assistant = messages.and_then(|msgs| {
                    msgs.iter().rev().find(|m| str_field(m, "role") == Some("assistant"))
                });
                if let Some((stop_reason, err)) = last_assistant
                    .and_then(pi_message_error)
                    .or_else(|| extract_record_error(record).map(|e| (TurnStopReason::Error, e)))
                {
                    events.push(NormalizedTurnEvent::TurnEnded {
                        stop_reason,
                        result_text: Some(err.clone()),
                        error: Some(err),
                        will_retry,
                    });
                    return events;
                }
                let fallback = messages.and_then(|msgs| {
                    msgs.iter().rev().find_map(|m| {
                        (str_field(m, "role") == Some("assistant"))
                            .then(|| m.get("content").and_then(extract_trimmed_text))
                            .flatten()
                    })
                });
                events.push(NormalizedTurnEvent::TurnEnded {
                    stop_reason: TurnStopReason::Completed,
                    result_text: fallback,
                    error: None,
                    will_retry,
                });
            }
            "agent_settled" => events.push(NormalizedTurnEvent::TurnSettled {
                aborted: bool_field(record, "aborted") == Some(true),
            }),
            _ => {}
        }
        events
    }
}

impl AgentDriver for ClaudeWireDriver {
    fn kind(&self) -> AgentKind { AgentKind::Claude }

    fn decode_record(&self, record: &Value) -> Vec<NormalizedTurnEvent> {
        let mut events = Vec::new();
        match str_field(record, "type").unwrap_or("") {
            "system" => {
                if let Some(session_id) = non_empty(record.get("session_id")) {
                    events.push(NormalizedTurnEvent::SessionDiscovered {
                        session_id: session_id.to_string(),
                        request_id: None,
                    });
                }
            }
            "stream_event" => {
                events.push(NormalizedTurnEvent::TurnStarted { thread_id: None, turn_id: None });
                if let Some(ev) = record.get("event").filter(|e| str_field(e, "type") == Some("content_block_delta")) {
                    if let Some(delta) = ev.get("delta") {
                        match str_field(delta, "type") {
                            Some("text_delta") => {
                                if let Some(text) = str_field(delta, "text") {
                                    events.push(NormalizedTurnEvent::TextDelta(text.to_string()));
                                }
                            }
                            Some("thinking_delta") => {
                                if let Some(thinking) = str_field(delta, "thinking") {
                                    events.push(NormalizedTurnEvent::ThinkingDelta(thinking.to_string()));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            "assistant" => {
                if let Some(err) = extract_record_error(record) {
                    events.push(turn_error(err, false, false));
                    return events;
                }
                let message = record.get("message");
                if let Some(usage) = decode_claude_usage(message.and_then(|m| m.get("usage")), None, false) {
                    events.push(NormalizedTurnEvent::UsageObserved {
                        usage,
                        model: non_empty(message.and_then(|m| m.get("model"))).map(str::to_string),
                    });
                }
                let content = message.and_then(|m| m.get("content"));
                let text = extract_text_blocks(content, "");
                if !text.trim().is_empty() {
                    events.push(NormalizedTurnEvent::AssistantMessage {
                        text,
                        stop_reason: message.and_then(|m| opt_string(m, "stop_reason")),
                    });
                } else {
                    events.push(NormalizedTurnEvent::TurnStarted { thread_id: None, turn_id: None });
                }
                if let Some(blocks) = content.and_then(Value::as_array) {
                    for block in blocks.iter().filter(|b| str_field(b, "type") == Some("tool_use")) {
                        events.push(NormalizedTurnEvent::ToolStarted {
                            id: opt_string(block, "id"),
                            name: str_field(block, "name").unwrap_or("").to_string(),
                            args: block.get("input").cloned().unwrap_or(Value::Null),
                            item_kind: None,
                        });
                    }
                }
            }
            "user" => {
                if let Some(blocks) = record.pointer("/message/content").and_then(Value::as_array) {
                    for block in blocks.iter().filter(|b| str_field(b, "type") == Some("tool_result")) {
                        events.push(NormalizedTurnEvent::ToolFinished {
                            id: opt_string(block, "tool_use_id"),
                            name: None,
                            output: block.get("content").cloned().unwrap_or(Value::Null),
                            is_error: bool_field(block, "is_error") == Some(true),
                        });
                    }
                }
            }
            "error" => events.push(turn_error(
                extract_record_error(record).unwrap_or_else(|| "Claude error".to_string()),
                false,
                false,
            )),
            "control_request" => {
                let request_id = record.get("request_id").cloned().unwrap_or(Value::Null);
                let req = record.get("request");
                let subtype = req.and_then(|r| str_field(r, "subtype")).unwrap_or("");
                let approval = if subtype == "can_use_tool" {
                    WireApproval {
                        request_id,
                        kind: WireApprovalKind::ToolUse,
                        tool_name: req.and_then(|r| opt_string(r, "tool_name")),
                        payload: req.and_then(|r| r.get("input")).cloned().unwrap_or_else(|| Value::Object(Map::new())),
                        is_approval_pause: true,
                    }
                } else {
                    WireApproval {
                        request_id,
                        kind: WireApprovalKind::Other(subtype.to_string()),
                        tool_name: None,
                        payload: req.cloned().unwrap_or(Value::Null),
                        is_approval_pause: false,
                    }
                };
                events.push(NormalizedTurnEvent::ApprovalRequested(approval));
            }
            "control_response" => {
                if let Some(resp) = record.get("response") {
                    events.push(NormalizedTurnEvent::ControlReply {
                        request_id: resp.get("request_id").cloned(),
                        command: None,
                        ok: str_field(resp, "subtype") == Some("success"),
                        payload: resp.get("response").cloned().unwrap_or(Value::Null),
                        error: non_empty(resp.get("error")).map(str::to_string),
                    });
                }
            }
            "result" => {
                let total_cost = record.get("total_cost_usd").and_then(Value::as_f64);
                if let Some(usage) = decode_claude_usage(record.get("usage"), total_cost, true) {
                    events.push(NormalizedTurnEvent::UsageObserved { usage, model: None });
                }
                let subtype = str_field(record, "subtype").unwrap_or("");
                let is_error = bool_field(record, "is_error").unwrap_or(false)
                    || (!subtype.is_empty() && subtype != "success");
                let result_text = non_empty(record.get("result"))
                    .map(str::to_string)
                    .or_else(|| is_error.then(|| extract_record_error(record)).flatten());
                events.push(NormalizedTurnEvent::TurnEnded {
                    stop_reason: if is_error { TurnStopReason::Error } else { TurnStopReason::Completed },
                    result_text: result_text.clone(),
                    error: is_error.then_some(result_text).flatten(),
                    will_retry: false,
                });
            }
            _ => {}
        }
        events
    }
}

fn classify_codex_server_request(method: &str) -> (WireApprovalKind, bool) {
    match method {
        "item/commandExecution/requestApproval" => (WireApprovalKind::CommandExecution, true),
        "item/fileChange/requestApproval" => (WireApprovalKind::FileChange, true),
        "item/permissions/requestApproval" => (WireApprovalKind::Permissions, true),
        "item/tool/requestUserInput" => (WireApprovalKind::UserInput, true),
        "mcpServer/elicitation/request" => (WireApprovalKind::McpElicitation, true),
        other => (WireApprovalKind::Other(other.to_string()), false),
    }
}

impl AgentDriver for CodexWireDriver {
    fn kind(&self) -> AgentKind { AgentKind::Codex }

    fn decode_record(&self, record: &Value) -> Vec<NormalizedTurnEvent> {
        let mut events = Vec::new();
        let method = str_field(record, "method").unwrap_or("");
        let req_id = record.get("id").filter(|id| !id.is_null());

        if method.is_empty() {
            if let Some(err_obj) = record.get("error") {
                let msg = non_empty(err_obj.get("message"))
                    .or_else(|| non_empty(Some(err_obj)))
                    .unwrap_or("codex JSON-RPC error")
                    .to_string();
                events.push(NormalizedTurnEvent::ControlReply {
                    request_id: req_id.cloned(),
                    command: None,
                    ok: false,
                    payload: Value::Null,
                    error: Some(msg),
                });
            } else if let Some(id) = req_id {
                let result = record.get("result").cloned().unwrap_or(Value::Null);
                if let Some(tid) = non_empty(result.pointer("/thread/id")) {
                    events.push(NormalizedTurnEvent::SessionDiscovered {
                        session_id: tid.to_string(),
                        request_id: Some(id.clone()),
                    });
                }
                events.push(NormalizedTurnEvent::ControlReply {
                    request_id: Some(id.clone()),
                    command: None,
                    ok: true,
                    payload: result,
                    error: None,
                });
            }
            return events;
        }

        let params = record.get("params");
        if let Some(id) = req_id {
            let (kind, is_approval_pause) = classify_codex_server_request(method);
            events.push(NormalizedTurnEvent::ApprovalRequested(WireApproval {
                request_id: id.clone(),
                kind,
                tool_name: Some(method.to_string()),
                payload: params.cloned().unwrap_or(Value::Null),
                is_approval_pause,
            }));
            return events;
        }

        match method {
            "thread/started" => {
                if let Some(tid) = non_empty(params.and_then(|p| p.pointer("/thread/id"))) {
                    events.push(NormalizedTurnEvent::SessionDiscovered {
                        session_id: tid.to_string(),
                        request_id: None,
                    });
                }
            }
            "turn/started" => events.push(NormalizedTurnEvent::TurnStarted {
                thread_id: non_empty(params.and_then(|p| p.get("threadId"))).map(str::to_string),
                turn_id: non_empty(
                    params.and_then(|p| p.pointer("/turn/id").or_else(|| p.get("turnId"))),
                )
                .map(str::to_string),
            }),
            "item/started" => {
                if let Some(item) = params.and_then(|p| p.get("item")) {
                    let kind = str_field(item, "type").unwrap_or("");
                    if !kind.is_empty() && kind != "agentMessage" && kind != "userMessage" {
                        events.push(NormalizedTurnEvent::ToolStarted {
                            id: opt_string(item, "id"),
                            name: kind.to_string(),
                            args: item.clone(),
                            item_kind: Some(kind.to_string()),
                        });
                    }
                }
            }
            "item/agentMessage/delta" | "item/plan/delta" => {
                if let Some(delta) = params.and_then(|p| str_field(p, "delta")) {
                    events.push(NormalizedTurnEvent::TextDelta(delta.to_string()));
                }
            }
            "item/reasoning/summaryTextDelta" => {
                if let Some(delta) = params.and_then(|p| str_field(p, "delta")) {
                    events.push(NormalizedTurnEvent::ThinkingDelta(delta.to_string()));
                }
            }
            "item/completed" => {
                if let Some(item) = params.and_then(|p| p.get("item")) {
                    let kind = str_field(item, "type").unwrap_or("");
                    if kind == "agentMessage" {
                        if let Some(text) = str_field(item, "text") {
                            events.push(NormalizedTurnEvent::AssistantMessage {
                                text: text.to_string(),
                                stop_reason: None,
                            });
                        }
                    } else if !kind.is_empty() && kind != "userMessage" {
                        let is_error = matches!(str_field(item, "status"), Some("failed" | "error"))
                            || item.get("error").is_some_and(|e| !e.is_null());
                        events.push(NormalizedTurnEvent::ToolFinished {
                            id: opt_string(item, "id"),
                            name: Some(kind.to_string()),
                            output: item.clone(),
                            is_error,
                        });
                    }
                }
            }
            "thread/tokenUsage/updated" => {
                if let Some(u) = params.and_then(|p| p.pointer("/tokenUsage/last")).and_then(Value::as_object) {
                    let cache_read = json_u64(u, "cachedInputTokens");
                    let cache_write = json_u64(u, "cacheWriteInputTokens");
                    let usage = WireUsage {
                        input_tokens: json_u64(u, "inputTokens").saturating_sub(cache_read).saturating_sub(cache_write),
                        output_tokens: json_u64(u, "outputTokens"),
                        cache_read_tokens: cache_read,
                        cache_write_tokens: cache_write,
                        cost_usd: None,
                        is_total_cost: false,
                    };
                    if usage.has_tokens() {
                        events.push(NormalizedTurnEvent::UsageObserved { usage, model: None });
                    }
                }
            }
            "serverRequest/resolved" => {
                if let Some(request_id) = params.and_then(|p| p.get("requestId")) {
                    events.push(NormalizedTurnEvent::ApprovalResolved { request_id: request_id.clone() });
                }
            }
            "turn/completed" => {
                let turn = params.and_then(|p| p.get("turn"));
                let stop_reason = match turn.and_then(|t| str_field(t, "status")).unwrap_or("") {
                    "failed" | "error" => TurnStopReason::Error,
                    "interrupted" => TurnStopReason::Aborted,
                    _ => TurnStopReason::Completed,
                };
                let err_msg = non_empty(turn.and_then(|t| t.pointer("/error/message"))).map(str::to_string);
                events.push(NormalizedTurnEvent::TurnEnded {
                    stop_reason,
                    result_text: err_msg.clone(),
                    error: (stop_reason == TurnStopReason::Error).then_some(err_msg).flatten(),
                    will_retry: false,
                });
            }
            "turn/failed" => {
                let err_msg = params.and_then(extract_record_error).or_else(|| extract_record_error(record));
                events.push(NormalizedTurnEvent::TurnEnded {
                    stop_reason: TurnStopReason::Error,
                    result_text: err_msg.clone(),
                    error: err_msg,
                    will_retry: false,
                });
            }
            "error" => {
                let will_retry = params.and_then(|p| bool_field(p, "willRetry")) == Some(true);
                let message = params
                    .and_then(extract_record_error)
                    .or_else(|| extract_record_error(record))
                    .unwrap_or_else(|| "Codex error".to_string());
                events.push(turn_error(message, will_retry, !will_retry));
            }
            _ => {}
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decode_wire_line_handles_blank_malformed_and_non_object_lines() {
        assert_eq!(decode_wire_line(AgentKind::Pi, "   \r\n").unwrap(), Vec::new());
        assert!(decode_wire_line(AgentKind::Pi, "not json").is_err());
        assert!(decode_wire_line(AgentKind::Claude, "[1, 2, 3]").is_err());
        assert!(decode_wire_line(AgentKind::Codex, "\"plain\"").is_err());
    }

    #[test]
    fn pi_decodes_streaming_tools_usage_errors_retries_and_settlement() {
        let dec = AgentWireDecoder::new(AgentKind::Pi);
        assert_eq!(dec.agent(), AgentKind::Pi);
        assert_eq!(dec.driver().kind(), AgentKind::Pi);

        assert_eq!(
            dec.decode_record(&json!({ "type": "agent_start" })),
            vec![NormalizedTurnEvent::TurnStarted {
                thread_id: None,
                turn_id: None,
            }]
        );

        assert_eq!(
            dec.decode_record(&json!({
                "type": "message_update",
                "assistantMessageEvent": { "type": "text_delta", "delta": "hello " }
            })),
            vec![NormalizedTurnEvent::TextDelta("hello ".into())]
        );

        assert_eq!(
            dec.decode_record(&json!({
                "type": "message_update",
                "assistantMessageEvent": { "type": "thinking_delta", "delta": "hmm" }
            })),
            vec![NormalizedTurnEvent::ThinkingDelta("hmm".into())]
        );

        assert_eq!(
            dec.decode_record(&json!({
                "type": "tool_execution_start",
                "toolCallId": "tc-1",
                "toolName": "Bash",
                "args": { "command": "cargo test" }
            })),
            vec![NormalizedTurnEvent::ToolStarted {
                id: Some("tc-1".into()),
                name: "Bash".into(),
                args: json!({ "command": "cargo test" }),
                item_kind: None,
            }]
        );

        assert_eq!(
            dec.decode_record(&json!({
                "type": "tool_execution_update",
                "toolCallId": "tc-1",
                "toolName": "Bash",
                "partialResult": "running..."
            })),
            vec![NormalizedTurnEvent::ToolUpdated {
                id: Some("tc-1".into()),
                name: Some("Bash".into()),
                delta: json!("running..."),
            }]
        );

        assert_eq!(
            dec.decode_record(&json!({
                "type": "tool_execution_end",
                "toolCallId": "tc-1",
                "toolName": "Bash",
                "isError": true,
                "result": "blocked by read-only policy"
            })),
            vec![NormalizedTurnEvent::ToolFinished {
                id: Some("tc-1".into()),
                name: Some("Bash".into()),
                output: json!("blocked by read-only policy"),
                is_error: true,
            }]
        );

        let msg_end = dec.decode_record(&json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-4-5",
                "stopReason": "stop",
                "content": [{ "type": "text", "text": "Done." }],
                "usage": {
                    "input": 420,
                    "output": 85,
                    "cacheRead": 1200,
                    "cacheWrite": 100,
                    "cost": { "total": 0.0042 }
                }
            }
        }));
        assert_eq!(
            msg_end,
            vec![
                NormalizedTurnEvent::UsageObserved {
                    usage: WireUsage {
                        input_tokens: 420,
                        output_tokens: 85,
                        cache_read_tokens: 1200,
                        cache_write_tokens: 100,
                        cost_usd: Some(0.0042),
                        is_total_cost: false,
                    },
                    model: Some("claude-sonnet-4-5".into()),
                },
                NormalizedTurnEvent::AssistantMessage {
                    text: "Done.".into(),
                    stop_reason: Some("stop".into()),
                },
            ]
        );

        // Pi error and aborted stopReason on message_end.
        assert_eq!(
            dec.decode_record(&json!({
                "type": "message_end",
                "message": {
                    "role": "assistant",
                    "stopReason": "error",
                    "errorMessage": "400 Bad Request",
                    "content": []
                }
            })),
            vec![NormalizedTurnEvent::TurnError {
                message: "400 Bad Request".into(),
                will_retry: false,
                fatal: false,
            }]
        );
        assert_eq!(
            dec.decode_record(&json!({
                "type": "message_end",
                "message": {
                    "role": "assistant",
                    "stopReason": "aborted",
                    "content": []
                }
            })),
            vec![NormalizedTurnEvent::TurnError {
                message: "The turn was aborted.".into(),
                will_retry: false,
                fatal: false,
            }]
        );

        // Intermediate agent_end with willRetry = true preserves will_retry flag and error.
        assert_eq!(
            dec.decode_record(&json!({
                "type": "agent_end",
                "willRetry": true,
                "messages": [{
                    "role": "assistant",
                    "stopReason": "error",
                    "errorMessage": "502 Bad Gateway"
                }]
            })),
            vec![NormalizedTurnEvent::TurnEnded {
                stop_reason: TurnStopReason::Error,
                result_text: Some("502 Bad Gateway".into()),
                error: Some("502 Bad Gateway".into()),
                will_retry: true,
            }]
        );

        // Final agent_end with aborted stopReason.
        assert_eq!(
            dec.decode_record(&json!({
                "type": "agent_end",
                "willRetry": false,
                "messages": [{
                    "role": "assistant",
                    "stopReason": "aborted"
                }]
            })),
            vec![NormalizedTurnEvent::TurnEnded {
                stop_reason: TurnStopReason::Aborted,
                result_text: Some("The turn was aborted.".into()),
                error: Some("The turn was aborted.".into()),
                will_retry: false,
            }]
        );

        // Auto-retry success/failure and agent_settled.
        assert_eq!(
            dec.decode_record(&json!({ "type": "auto_retry_end", "success": true })),
            vec![NormalizedTurnEvent::TurnRecovered]
        );
        assert_eq!(
            dec.decode_record(&json!({
                "type": "auto_retry_end",
                "success": false,
                "finalError": "retries exhausted"
            })),
            vec![NormalizedTurnEvent::TurnError {
                message: "retries exhausted".into(),
                will_retry: false,
                fatal: false,
            }]
        );
        assert_eq!(
            dec.decode_record(&json!({ "type": "agent_settled", "aborted": true })),
            vec![NormalizedTurnEvent::TurnSettled { aborted: true }]
        );

        // Failed prompt response ends turn with error.
        let resp = dec.decode_record(&json!({
            "type": "response",
            "id": "p-1",
            "command": "prompt",
            "success": false,
            "error": "HTTP 400 invalid model"
        }));
        assert_eq!(resp.len(), 2);
        assert!(matches!(
            &resp[0],
            NormalizedTurnEvent::ControlReply {
                ok: false,
                command: Some(cmd),
                ..
            } if cmd == "prompt"
        ));
        assert_eq!(
            resp[1],
            NormalizedTurnEvent::TurnEnded {
                stop_reason: TurnStopReason::Error,
                result_text: Some("HTTP 400 invalid model".into()),
                error: Some("HTTP 400 invalid model".into()),
                will_retry: false,
            }
        );
    }

    #[test]
    fn claude_decodes_system_stream_assistant_tools_usage_approvals_and_result() {
        let dec = AgentWireDecoder::new(AgentKind::Claude);

        assert_eq!(
            dec.decode_line(r#"{"type":"system","session_id":"8e74119c-3a07-4b1c-9caf-c55e8b24c309"}"#)
                .unwrap(),
            vec![NormalizedTurnEvent::SessionDiscovered {
                session_id: "8e74119c-3a07-4b1c-9caf-c55e8b24c309".into(),
                request_id: None,
            }]
        );

        assert_eq!(
            dec.decode_record(&json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": { "type": "text_delta", "text": "Hi" }
                }
            })),
            vec![
                NormalizedTurnEvent::TurnStarted {
                    thread_id: None,
                    turn_id: None,
                },
                NormalizedTurnEvent::TextDelta("Hi".into()),
            ]
        );

        assert_eq!(
            dec.decode_record(&json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": { "type": "thinking_delta", "thinking": "planning" }
                }
            })),
            vec![
                NormalizedTurnEvent::TurnStarted {
                    thread_id: None,
                    turn_id: None,
                },
                NormalizedTurnEvent::ThinkingDelta("planning".into()),
            ]
        );

        // Assistant message with text, usage, and tool_use blocks.
        let assistant = dec.decode_record(&json!({
            "type": "assistant",
            "message": {
                "model": "claude-opus-4-6",
                "stop_reason": "tool_use",
                "usage": {
                    "input_tokens": 100,
                    "output_tokens": 40,
                    "cache_read_input_tokens": 500,
                    "cache_creation_input_tokens": 50
                },
                "content": [
                    { "type": "text", "text": "Checking files." },
                    { "type": "tool_use", "id": "tu_1", "name": "Read", "input": { "file_path": "Cargo.toml" } }
                ]
            }
        }));
        assert_eq!(
            assistant,
            vec![
                NormalizedTurnEvent::UsageObserved {
                    usage: WireUsage {
                        input_tokens: 100,
                        output_tokens: 40,
                        cache_read_tokens: 500,
                        cache_write_tokens: 50,
                        cost_usd: None,
                        is_total_cost: false,
                    },
                    model: Some("claude-opus-4-6".into()),
                },
                NormalizedTurnEvent::AssistantMessage {
                    text: "Checking files.".into(),
                    stop_reason: Some("tool_use".into()),
                },
                NormalizedTurnEvent::ToolStarted {
                    id: Some("tu_1".into()),
                    name: "Read".into(),
                    args: json!({ "file_path": "Cargo.toml" }),
                    item_kind: None,
                },
            ]
        );

        // User tool_result block.
        assert_eq!(
            dec.decode_record(&json!({
                "type": "user",
                "message": {
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "tu_1",
                        "is_error": false,
                        "content": "[workspace]"
                    }]
                }
            })),
            vec![NormalizedTurnEvent::ToolFinished {
                id: Some("tu_1".into()),
                name: None,
                output: json!("[workspace]"),
                is_error: false,
            }]
        );

        // Control request approval + initialize control response.
        assert_eq!(
            dec.decode_record(&json!({
                "type": "control_request",
                "request_id": "req-1",
                "request": {
                    "subtype": "can_use_tool",
                    "tool_name": "Bash",
                    "input": { "command": "ls" }
                }
            })),
            vec![NormalizedTurnEvent::ApprovalRequested(WireApproval {
                request_id: json!("req-1"),
                kind: WireApprovalKind::ToolUse,
                tool_name: Some("Bash".into()),
                payload: json!({ "command": "ls" }),
                is_approval_pause: true,
            })]
        );

        assert_eq!(
            dec.decode_record(&json!({
                "type": "control_response",
                "response": {
                    "request_id": "initialize",
                    "subtype": "success",
                    "response": { "models": [{ "id": "sonnet" }] }
                }
            })),
            vec![NormalizedTurnEvent::ControlReply {
                request_id: Some(json!("initialize")),
                command: None,
                ok: true,
                payload: json!({ "models": [{ "id": "sonnet" }] }),
                error: None,
            }]
        );

        // Result with usage and total_cost_usd.
        let result = dec.decode_record(&json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "All checks passed.",
            "total_cost_usd": 0.0123,
            "usage": {
                "input_tokens": 200,
                "output_tokens": 60,
                "cache_read_input_tokens": 1000,
                "cache_creation_input_tokens": 80
            }
        }));
        assert_eq!(
            result,
            vec![
                NormalizedTurnEvent::UsageObserved {
                    usage: WireUsage {
                        input_tokens: 200,
                        output_tokens: 60,
                        cache_read_tokens: 1000,
                        cache_write_tokens: 80,
                        cost_usd: Some(0.0123),
                        is_total_cost: true,
                    },
                    model: None,
                },
                NormalizedTurnEvent::TurnEnded {
                    stop_reason: TurnStopReason::Completed,
                    result_text: Some("All checks passed.".into()),
                    error: None,
                    will_retry: false,
                },
            ]
        );

        // Result error via subtype != success.
        assert_eq!(
            dec.decode_record(&json!({
                "type": "result",
                "subtype": "error_during_execution",
                "result": "502 upstream error"
            })),
            vec![NormalizedTurnEvent::TurnEnded {
                stop_reason: TurnStopReason::Error,
                result_text: Some("502 upstream error".into()),
                error: Some("502 upstream error".into()),
                will_retry: false,
            }]
        );
    }

    #[test]
    fn codex_decodes_thread_turn_items_usage_approvals_and_errors() {
        let dec = AgentWireDecoder::new(AgentKind::Codex);

        // Thread id discovery from both notification and JSON-RPC result.
        assert_eq!(
            dec.decode_record(&json!({
                "method": "thread/started",
                "params": { "thread": { "id": "th-1" } }
            })),
            vec![NormalizedTurnEvent::SessionDiscovered {
                session_id: "th-1".into(),
                request_id: None,
            }]
        );
        let start_reply = dec.decode_record(&json!({
            "id": 2,
            "result": { "thread": { "id": "th-2" } }
        }));
        assert_eq!(start_reply.len(), 2);
        assert_eq!(
            start_reply[0],
            NormalizedTurnEvent::SessionDiscovered {
                session_id: "th-2".into(),
                request_id: Some(json!(2)),
            }
        );

        // Turn lifecycle & deltas.
        assert_eq!(
            dec.decode_record(&json!({
                "method": "turn/started",
                "params": { "threadId": "th-1", "turn": { "id": "turn-1" } }
            })),
            vec![NormalizedTurnEvent::TurnStarted {
                thread_id: Some("th-1".into()),
                turn_id: Some("turn-1".into()),
            }]
        );
        assert_eq!(
            dec.decode_record(&json!({
                "method": "item/agentMessage/delta",
                "params": { "delta": "part 1" }
            })),
            vec![NormalizedTurnEvent::TextDelta("part 1".into())]
        );
        assert_eq!(
            dec.decode_record(&json!({
                "method": "item/reasoning/summaryTextDelta",
                "params": { "delta": "thinking" }
            })),
            vec![NormalizedTurnEvent::ThinkingDelta("thinking".into())]
        );

        // Tool item start & complete, agentMessage complete.
        assert_eq!(
            dec.decode_record(&json!({
                "method": "item/started",
                "params": { "item": { "id": "it-1", "type": "commandExecution", "command": "cargo check" } }
            })),
            vec![NormalizedTurnEvent::ToolStarted {
                id: Some("it-1".into()),
                name: "commandExecution".into(),
                args: json!({ "id": "it-1", "type": "commandExecution", "command": "cargo check" }),
                item_kind: Some("commandExecution".into()),
            }]
        );
        assert_eq!(
            dec.decode_record(&json!({
                "method": "item/completed",
                "params": { "item": { "type": "agentMessage", "text": "Done." } }
            })),
            vec![NormalizedTurnEvent::AssistantMessage {
                text: "Done.".into(),
                stop_reason: None,
            }]
        );

        // Token usage subtracts cached + cacheWrite from inputTokens.
        assert_eq!(
            dec.decode_record(&json!({
                "method": "thread/tokenUsage/updated",
                "params": {
                    "tokenUsage": {
                        "last": {
                            "inputTokens": 2000,
                            "cachedInputTokens": 1500,
                            "cacheWriteInputTokens": 200,
                            "outputTokens": 150
                        }
                    }
                }
            })),
            vec![NormalizedTurnEvent::UsageObserved {
                usage: WireUsage {
                    input_tokens: 300,
                    output_tokens: 150,
                    cache_read_tokens: 1500,
                    cache_write_tokens: 200,
                    cost_usd: None,
                    is_total_cost: false,
                },
                model: None,
            }]
        );

        // Server approval request (requires `id`) and resolution.
        assert_eq!(
            dec.decode_record(&json!({
                "id": 4,
                "method": "item/commandExecution/requestApproval",
                "params": { "command": "git status" }
            })),
            vec![NormalizedTurnEvent::ApprovalRequested(WireApproval {
                request_id: json!(4),
                kind: WireApprovalKind::CommandExecution,
                tool_name: Some("item/commandExecution/requestApproval".into()),
                payload: json!({ "command": "git status" }),
                is_approval_pause: true,
            })]
        );
        assert_eq!(
            dec.decode_record(&json!({
                "method": "item/commandExecution/requestApproval"
            })),
            Vec::new()
        );
        assert_eq!(
            dec.decode_record(&json!({
                "method": "serverRequest/resolved",
                "params": { "requestId": 4 }
            })),
            vec![NormalizedTurnEvent::ApprovalResolved {
                request_id: json!(4),
            }]
        );

        // Turn completed (failed & ok), retryable vs fatal error, JSON-RPC error.
        assert_eq!(
            dec.decode_record(&json!({
                "method": "turn/completed",
                "params": { "turn": { "status": "failed", "error": { "message": "rate limited" } } }
            })),
            vec![NormalizedTurnEvent::TurnEnded {
                stop_reason: TurnStopReason::Error,
                result_text: Some("rate limited".into()),
                error: Some("rate limited".into()),
                will_retry: false,
            }]
        );
        assert_eq!(
            dec.decode_record(&json!({
                "method": "turn/completed",
                "params": { "turn": { "status": "completed" } }
            })),
            vec![NormalizedTurnEvent::TurnEnded {
                stop_reason: TurnStopReason::Completed,
                result_text: None,
                error: None,
                will_retry: false,
            }]
        );
        assert_eq!(
            dec.decode_record(&json!({
                "method": "error",
                "params": { "willRetry": true, "message": "retrying" }
            })),
            vec![NormalizedTurnEvent::TurnError {
                message: "retrying".into(),
                will_retry: true,
                fatal: false,
            }]
        );
        let rpc_err = dec.decode_record(&json!({
            "id": 9,
            "error": { "code": -32000, "message": "auth expired" }
        }));
        assert_eq!(
            rpc_err,
            vec![NormalizedTurnEvent::ControlReply {
                request_id: Some(json!(9)),
                command: None,
                ok: false,
                payload: Value::Null,
                error: Some("auth expired".into()),
            }]
        );
    }

    #[test]
    fn pi_claude_and_codex_edge_cases_and_jsonl_line_decoding() {
        // Pi empty assistant message_end with stopReason signals recovery; turn_end error falls back cleanly.
        assert_eq!(
            decode_wire_line(
                AgentKind::Pi,
                r#"{"type":"message_end","message":{"role":"assistant","stopReason":"stop","content":[]}}"#,
            )
            .unwrap(),
            vec![NormalizedTurnEvent::TurnRecovered]
        );
        assert_eq!(
            decode_wire_record(
                AgentKind::Pi,
                &json!({ "type": "turn_end", "message": { "role": "assistant", "stopReason": "error" } }),
            ),
            vec![NormalizedTurnEvent::TurnError {
                message: "The turn ended with an error.".into(),
                will_retry: false,
                fatal: false,
            }]
        );

        // Claude tool-only assistant emits TurnStarted + ToolStarted; unknown control_request is non-pause.
        let tool_only = decode_wire_record(
            AgentKind::Claude,
            &json!({
                "type": "assistant",
                "message": { "content": [{ "type": "tool_use", "id": "tu_2", "name": "Glob", "input": { "pattern": "*.rs" } }] }
            }),
        );
        assert_eq!(
            tool_only,
            vec![
                NormalizedTurnEvent::TurnStarted { thread_id: None, turn_id: None },
                NormalizedTurnEvent::ToolStarted {
                    id: Some("tu_2".into()),
                    name: "Glob".into(),
                    args: json!({ "pattern": "*.rs" }),
                    item_kind: None,
                },
            ]
        );
        assert_eq!(
            decode_wire_record(
                AgentKind::Claude,
                &json!({ "type": "control_request", "request_id": "r-9", "request": { "subtype": "hook_callback" } }),
            ),
            vec![NormalizedTurnEvent::ApprovalRequested(WireApproval {
                request_id: json!("r-9"),
                kind: WireApprovalKind::Other("hook_callback".into()),
                tool_name: None,
                payload: json!({ "subtype": "hook_callback" }),
                is_approval_pause: false,
            })]
        );

        // Codex failed tool item, interrupted turn, turn/failed, and non-retryable fatal error.
        assert_eq!(
            decode_wire_record(
                AgentKind::Codex,
                &json!({
                    "method": "item/completed",
                    "params": { "item": { "id": "cmd-1", "type": "commandExecution", "status": "failed" } }
                }),
            ),
            vec![NormalizedTurnEvent::ToolFinished {
                id: Some("cmd-1".into()),
                name: Some("commandExecution".into()),
                output: json!({ "id": "cmd-1", "type": "commandExecution", "status": "failed" }),
                is_error: true,
            }]
        );
        assert_eq!(
            decode_wire_record(
                AgentKind::Codex,
                &json!({ "method": "turn/completed", "params": { "turn": { "status": "interrupted" } } }),
            ),
            vec![NormalizedTurnEvent::TurnEnded {
                stop_reason: TurnStopReason::Aborted,
                result_text: None,
                error: None,
                will_retry: false,
            }]
        );
        assert_eq!(
            decode_wire_record(
                AgentKind::Codex,
                &json!({ "method": "turn/failed", "params": { "message": "sandbox denied" } }),
            ),
            vec![NormalizedTurnEvent::TurnEnded {
                stop_reason: TurnStopReason::Error,
                result_text: Some("sandbox denied".into()),
                error: Some("sandbox denied".into()),
                will_retry: false,
            }]
        );
        assert_eq!(
            decode_wire_line(
                AgentKind::Codex,
                r#"{"method":"error","params":{"willRetry":false,"message":"context window exceeded"}}"#,
            )
            .unwrap(),
            vec![NormalizedTurnEvent::TurnError {
                message: "context window exceeded".into(),
                will_retry: false,
                fatal: true,
            }]
        );
    }

    #[test]
    fn busy_pi_prompt_rejection_is_control_only_not_turn_end() {
        let dec = AgentWireDecoder::new(AgentKind::Pi);
        for error in [
            "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message.",
            "Cannot submit a prompt while compaction is in progress. Wait for compaction to finish and retry.",
        ] {
            let events = dec.decode_record(&json!({
                "type": "response",
                "command": "prompt",
                "success": false,
                "error": error
            }));
            assert_eq!(events.len(), 1, "{error}");
            assert!(matches!(&events[0], NormalizedTurnEvent::ControlReply { ok: false, .. }));
        }
    }
}
