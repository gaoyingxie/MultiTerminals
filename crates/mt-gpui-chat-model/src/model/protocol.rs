//! Wire builders and control-request correlation for the three agents.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::model::codex::codex_permission_config;
use crate::model::types::{ChatImage, ChatPermission};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlPurpose {
    McpStatus, McpReconnect(String), McpToggle { server: String, enabled: bool }, McpAuthenticate(String),
    SetModel(Option<String>), SetPermissionMode(String), SetEffort(String), GetSettings,
    RewindFiles { message_id: String, dry_run: bool }, GenerateTitle, Other(String),
}

impl ControlPurpose {
    pub fn timeout_ms(&self) -> u64 {
        match self {
            Self::McpStatus | Self::McpAuthenticate(_) => 20_000,
            Self::McpReconnect(_) | Self::McpToggle { .. } | Self::GenerateTitle => 30_000,
            _ => 10_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingControl { pub id: String, pub purpose: ControlPurpose, pub deadline_ms: u64 }

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlTracker { pending: Vec<PendingControl>, counter: u64 }

impl ControlTracker {
    pub fn new() -> Self { Self::default() }
    pub fn track(&mut self, purpose: ControlPurpose, now_ms: u64) -> PendingControl {
        self.counter += 1;
        let id = format!("control-{}", self.counter);
        self.track_with_id(id, purpose, now_ms)
    }
    pub fn track_with_id(&mut self, id: impl Into<String>, purpose: ControlPurpose, now_ms: u64) -> PendingControl {
        let p = PendingControl { id: id.into(), deadline_ms: now_ms.saturating_add(purpose.timeout_ms()), purpose };
        self.pending.push(p.clone());
        p
    }
    pub fn pending(&self) -> &[PendingControl] { &self.pending }
    pub fn is_empty(&self) -> bool { self.pending.is_empty() }
    pub fn resolve(&mut self, id: &str) -> Option<PendingControl> {
        self.pending.iter().position(|p| p.id == id).map(|i| self.pending.remove(i))
    }
    pub fn expire(&mut self, now_ms: u64) -> Vec<PendingControl> {
        let mut expired = Vec::new();
        self.pending.retain(|p| if now_ms >= p.deadline_ms { expired.push(p.clone()); false } else { true });
        expired
    }
    pub fn clear(&mut self) { self.pending.clear(); }
}

// ------------------------------------------------------------ Claude control

pub fn claude_control_line(request_id: &str, request: Value) -> String {
    json!({"type": "control_request", "request_id": request_id, "request": request}).to_string()
}
pub fn claude_mcp_status_request(id: &str) -> (String, ControlPurpose) {
    (claude_control_line(id, json!({"subtype": "mcp_status"})), ControlPurpose::McpStatus)
}
pub fn claude_mcp_reconnect_request(id: &str, server: &str) -> (String, ControlPurpose) {
    (claude_control_line(id, json!({"subtype": "mcp_reconnect", "serverName": server})), ControlPurpose::McpReconnect(server.into()))
}
pub fn claude_mcp_toggle_request(id: &str, server: &str, enabled: bool) -> (String, ControlPurpose) {
    (claude_control_line(id, json!({"subtype": "mcp_toggle", "serverName": server, "enabled": enabled})), ControlPurpose::McpToggle { server: server.into(), enabled })
}
pub fn claude_mcp_authenticate_request(id: &str, server: &str) -> (String, ControlPurpose) {
    (claude_control_line(id, json!({"subtype": "mcp_authenticate", "serverName": server})), ControlPurpose::McpAuthenticate(server.into()))
}
pub fn claude_set_permission_mode_request(id: &str, mode: &str) -> (String, ControlPurpose) {
    (claude_control_line(id, json!({"subtype": "set_permission_mode", "mode": mode})), ControlPurpose::SetPermissionMode(mode.into()))
}
pub fn claude_set_model_request(id: &str, model: Option<&str>) -> (String, ControlPurpose) {
    let model = model.filter(|m| !m.trim().is_empty());
    let val = model.map_or(Value::Null, |m| Value::String(m.into()));
    (claude_control_line(id, json!({"subtype": "set_model", "model": val})), ControlPurpose::SetModel(model.map(str::to_string)))
}
pub fn claude_set_effort_request(id: &str, level: &str) -> (String, ControlPurpose) {
    (claude_control_line(id, json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": level}})), ControlPurpose::SetEffort(level.into()))
}
pub fn claude_get_settings_request(id: &str) -> (String, ControlPurpose) {
    (claude_control_line(id, json!({"subtype": "get_settings"})), ControlPurpose::GetSettings)
}
pub fn claude_rewind_files_request(id: &str, message_id: &str, dry_run: bool) -> (String, ControlPurpose) {
    let mut req = json!({"subtype": "rewind_files", "user_message_id": message_id});
    if dry_run { req["dry_run"] = Value::Bool(true); }
    (claude_control_line(id, req), ControlPurpose::RewindFiles { message_id: message_id.into(), dry_run })
}
pub fn claude_generate_session_title_request(id: &str, description: &str) -> (String, ControlPurpose) {
    (claude_control_line(id, json!({"subtype": "generate_session_title", "description": description, "persist": true})), ControlPurpose::GenerateTitle)
}
pub fn claude_interrupt_request(id: &str, send_now: bool) -> (String, ControlPurpose) {
    let mut req = json!({"subtype": "interrupt"});
    if send_now { req["send_now"] = Value::Bool(true); }
    (claude_control_line(id, req), ControlPurpose::Other("interrupt".into()))
}

#[derive(Debug, Clone, PartialEq)]
pub struct ControlResponse {
    pub request_id: String, pub subtype: String, pub success: bool, pub data: Value, pub error: Option<String>,
}

pub fn parse_control_response(record: &Value) -> Option<ControlResponse> {
    if record.get("type").and_then(Value::as_str) != Some("control_response") { return None; }
    let resp = record.get("response")?;
    let request_id = resp.get("request_id").and_then(Value::as_str)?.into();
    let subtype = resp.get("subtype").and_then(Value::as_str).unwrap_or("").to_string();
    let success = subtype == "success";
    let error = (!success).then(|| resp.get("error").and_then(Value::as_str).unwrap_or("request failed").into());
    let data = resp.get("response").cloned().unwrap_or_else(|| resp.clone());
    Some(ControlResponse { request_id, subtype, success, data, error })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindFilesResult { pub can_rewind: bool, pub files_changed: usize, pub error: Option<String> }

pub fn parse_rewind_files_result(data: &Value) -> RewindFilesResult {
    RewindFilesResult {
        can_rewind: data.get("canRewind").and_then(Value::as_bool) == Some(true),
        error: data.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
        files_changed: data.get("filesChanged").and_then(Value::as_array).map_or(0, Vec::len),
    }
}

// ------------------------------------------------------------------ Pi RPC

pub fn pi_command_line(id: &str, mut command: Value) -> String {
    if let Some(obj) = command.as_object_mut() { obj.insert("id".into(), Value::String(id.into())); }
    command.to_string()
}
pub fn pi_get_state_line(id: &str) -> String { pi_command_line(id, json!({"type": "get_state"})) }
pub fn pi_get_commands_line(id: &str) -> String { pi_command_line(id, json!({"type": "get_commands"})) }
pub fn pi_get_available_thinking_levels_line(id: &str) -> String { pi_command_line(id, json!({"type": "get_available_thinking_levels"})) }
pub fn pi_get_available_models_line(id: &str) -> String { pi_command_line(id, json!({"type": "get_available_models"})) }
pub fn pi_set_model_line(id: &str, provider: &str, model_id: &str) -> String { pi_command_line(id, json!({"type": "set_model", "provider": provider, "modelId": model_id})) }
pub fn pi_set_thinking_level_line(id: &str, level: &str) -> String { pi_command_line(id, json!({"type": "set_thinking_level", "level": level})) }
pub fn pi_fork_line(id: &str, entry_id: &str) -> String { pi_command_line(id, json!({"type": "fork", "entryId": entry_id})) }
pub fn pi_switch_session_line(id: &str, session_path: &str) -> String { pi_command_line(id, json!({"type": "switch_session", "sessionPath": session_path})) }
pub fn pi_new_session_line(id: &str) -> String { pi_command_line(id, json!({"type": "new_session"})) }
pub fn pi_get_session_stats_line(id: &str) -> String { pi_command_line(id, json!({"type": "get_session_stats"})) }
pub fn pi_clear_queue_line(id: &str) -> String { pi_command_line(id, json!({"type": "clear_queue"})) }
pub fn pi_compact_line(id: &str, instructions: Option<&str>) -> String {
    let mut cmd = json!({"type": "compact"});
    if let Some(t) = instructions.map(str::trim).filter(|t| !t.is_empty()) { cmd["customInstructions"] = Value::String(t.into()); }
    pi_command_line(id, cmd)
}
pub fn pi_prompt_line(id: &str, message: &str, images: &[ChatImage], streaming_behavior: Option<&str>) -> String {
    let mut cmd = json!({"type": "prompt", "message": message});
    if !images.is_empty() {
        cmd["images"] = Value::Array(images.iter().map(|i| json!({"type": "image", "data": i.data, "mimeType": i.mime_type})).collect());
    }
    if let Some(b) = streaming_behavior.filter(|b| !b.is_empty()) { cmd["streamingBehavior"] = Value::String(b.into()); }
    pi_command_line(id, cmd)
}

// ---------------------------------------------------------------- Codex RPC

pub fn codex_request_line(id: u64, method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

pub fn codex_thread_params(cwd: &str, model: Option<&str>, permission: ChatPermission, dev: Option<&str>) -> Value {
    let cfg = codex_permission_config(permission);
    let mut p = json!({
        "cwd": cwd,
        "approvalPolicy": serde_json::to_value(cfg.approval_policy).unwrap_or(Value::Null),
        "sandbox": serde_json::to_value(cfg.sandbox).unwrap_or(Value::Null),
    });
    if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) { p["model"] = Value::String(m.into()); }
    if let Some(i) = dev.filter(|i| !i.trim().is_empty()) { p["developerInstructions"] = Value::String(i.into()); }
    p
}
pub fn codex_thread_start_params(cwd: &str, model: Option<&str>, permission: ChatPermission, dev: Option<&str>) -> Value {
    let mut p = codex_thread_params(cwd, model, permission, dev);
    p["ephemeral"] = Value::Bool(false);
    p
}
pub fn codex_thread_resume_params(thread_id: &str, cwd: &str, model: Option<&str>, permission: ChatPermission, dev: Option<&str>) -> Value {
    let mut p = codex_thread_params(cwd, model, permission, dev);
    p["threadId"] = Value::String(thread_id.into());
    p["excludeTurns"] = Value::Bool(false);
    p
}
pub fn codex_thread_fork_before_params(thread_id: &str, before_turn_id: &str, cwd: &str, model: Option<&str>, permission: ChatPermission, dev: Option<&str>) -> Value {
    let mut p = codex_thread_params(cwd, model, permission, dev);
    p["threadId"] = Value::String(thread_id.into());
    p["beforeTurnId"] = Value::String(before_turn_id.into());
    p["ephemeral"] = Value::Bool(false);
    p["excludeTurns"] = Value::Bool(true);
    p
}
pub fn codex_thread_fork_copy_params(thread_id: &str, last_turn_id: Option<&str>, cwd: &str, model: Option<&str>, permission: ChatPermission, dev: Option<&str>) -> Value {
    let mut p = codex_thread_params(cwd, model, permission, dev);
    p["threadId"] = Value::String(thread_id.into());
    if let Some(last) = last_turn_id.filter(|id| !id.is_empty()) { p["lastTurnId"] = Value::String(last.into()); }
    p["ephemeral"] = Value::Bool(false);
    p["excludeTurns"] = Value::Bool(true);
    p
}
pub fn codex_thread_revert_params(thread_id: &str, before_turn_id: &str) -> Value { json!({"threadId": thread_id, "beforeTurnId": before_turn_id}) }
pub fn codex_thread_rollback_params(thread_id: &str, num_turns: usize) -> Value { json!({"threadId": thread_id, "numTurns": num_turns}) }
pub fn codex_settings_update_params(thread_id: &str, mut patch: Value) -> Value {
    if let Some(obj) = patch.as_object_mut() { obj.insert("threadId".into(), Value::String(thread_id.into())); }
    patch
}
pub fn codex_permission_patch(permission: ChatPermission) -> Value {
    let cfg = codex_permission_config(permission);
    json!({"approvalPolicy": cfg.approval_policy, "sandboxPolicy": cfg.sandbox_policy})
}
pub fn codex_review_start_params(thread_id: &str, instructions: Option<&str>) -> Value {
    let target = match instructions.map(str::trim).filter(|t| !t.is_empty()) {
        Some(text) => json!({"type": "custom", "instructions": text}),
        None => json!({"type": "uncommittedChanges"}),
    };
    json!({"threadId": thread_id, "target": target})
}
pub fn codex_review_notice(instructions: Option<&str>) -> String {
    match instructions.map(str::trim).filter(|t| !t.is_empty()) {
        Some(text) => format!("/review {text}"),
        None => "/review".into(),
    }
}
pub fn codex_turn_start_params(thread_id: &str, client_id: Option<&str>, input: Vec<Value>, permission: ChatPermission, model: Option<&str>, effort: Option<&str>) -> Value {
    let cfg = codex_permission_config(permission);
    let mut p = json!({"threadId": thread_id, "input": input, "approvalPolicy": cfg.approval_policy, "sandboxPolicy": cfg.sandbox_policy});
    if let Some(cid) = client_id.filter(|s| !s.is_empty()) { p["clientUserMessageId"] = Value::String(cid.into()); }
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) { p["model"] = Value::String(m.into()); }
    if let Some(e) = effort.map(str::trim).filter(|s| !s.is_empty()) { p["effort"] = Value::String(e.into()); }
    p
}
pub fn codex_turn_interrupt_params(thread_id: &str, turn_id: &str) -> Value { json!({"threadId": thread_id, "turnId": turn_id}) }
pub fn codex_turn_steer_params(thread_id: &str, turn_id: &str, input: Vec<Value>) -> Value { json!({"threadId": thread_id, "expectedTurnId": turn_id, "input": input}) }
pub fn codex_thread_unsubscribe_params(thread_id: &str) -> Value { json!({"threadId": thread_id}) }
#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::types::ChatPermission;

    #[test]
    fn claude_mcp_request_lines_carry_subtypes_and_timeouts() {
        let (line, purpose) = claude_mcp_status_request("mt-gpui-mcp-status");
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["type"], "control_request");
        assert_eq!(value["request_id"], "mt-gpui-mcp-status");
        assert_eq!(value["request"]["subtype"], "mcp_status");
        assert_eq!(purpose.timeout_ms(), 20_000);

        let (line, _) = claude_mcp_reconnect_request("c1", "docs");
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["request"]["subtype"], "mcp_reconnect");
        assert_eq!(value["request"]["serverName"], "docs");

        let (line, purpose) = claude_mcp_toggle_request("c2", "docs", false);
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["request"]["subtype"], "mcp_toggle");
        assert_eq!(value["request"]["enabled"], false);
        assert_eq!(purpose.timeout_ms(), 30_000);

        let (line, _) = claude_mcp_authenticate_request("c3", "docs");
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["request"]["subtype"], "mcp_authenticate");
        assert_eq!(value["request"]["serverName"], "docs");
    }

    #[test]
    fn claude_switch_requests_match_old_control_shapes() {
        let (line, _) = claude_set_permission_mode_request("c1", "plan");
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["request"]["subtype"], "set_permission_mode");
        assert_eq!(value["request"]["mode"], "plan");

        let (line, _) = claude_set_model_request("c2", None);
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["request"]["subtype"], "set_model");
        assert!(value["request"]["model"].is_null());
        let (line, _) = claude_set_model_request("c3", Some("sonnet"));
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["request"]["model"], "sonnet");

        let (line, _) = claude_set_effort_request("c4", "high");
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["request"]["subtype"], "apply_flag_settings");
        assert_eq!(value["request"]["settings"]["effortLevel"], "high");

        let (line, _) = claude_rewind_files_request("c5", "uuid-1", true);
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["request"]["subtype"], "rewind_files");
        assert_eq!(value["request"]["user_message_id"], "uuid-1");
        assert_eq!(value["request"]["dry_run"], true);

    }

    #[test]
    fn control_tracker_tracks_resolves_and_expires() {
        let mut tracker = ControlTracker::new();
        let first = tracker.track(ControlPurpose::SetModel(Some("sonnet".into())), 1_000);
        assert_eq!(first.id, "control-1");
        assert_eq!(first.deadline_ms, 11_000);
        let second = tracker.track(ControlPurpose::McpStatus, 1_000);
        assert_eq!(second.id, "control-2");
        assert_eq!(second.deadline_ms, 21_000);
        assert_eq!(tracker.pending().len(), 2);
        assert_eq!(tracker.resolve("control-1").unwrap().purpose, ControlPurpose::SetModel(Some("sonnet".into())));
        assert!(tracker.resolve("control-1").is_none());
        assert!(tracker.expire(11_000).is_empty());
        let expired = tracker.expire(21_000);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].id, "control-2");
        tracker.track(ControlPurpose::GetSettings, 0);
        tracker.clear();
        assert!(tracker.is_empty());
        let fixed = tracker.track_with_id("mt-gpui-mcp-status", ControlPurpose::McpStatus, 0);
        assert_eq!(fixed.deadline_ms, 20_000);
    }

    #[test]
    fn control_response_parses_success_and_error() {
        let ok = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "control-1",
                "response": {"mcpServers": [{"name": "a"}]}
            }
        });
        let parsed = parse_control_response(&ok).unwrap();
        assert!(parsed.success);
        assert_eq!(parsed.request_id, "control-1");
        assert_eq!(parsed.data["mcpServers"][0]["name"], "a");
        assert!(parsed.error.is_none());

        let failed = json!({
            "type": "control_response",
            "response": {"subtype": "error", "request_id": "control-2", "error": "boom"}
        });
        let parsed = parse_control_response(&failed).unwrap();
        assert!(!parsed.success);
        assert_eq!(parsed.error.as_deref(), Some("boom"));
        assert!(parse_control_response(&json!({"type": "other"})).is_none());
        assert!(parse_control_response(&json!({"type": "control_response"})).is_none());
    }

    #[test]
    fn rewind_files_result_normalizes_files_changed() {
        let result = parse_rewind_files_result(&json!({
            "canRewind": true, "filesChanged": ["a.rs", "b.rs"]
        }));
        assert!(result.can_rewind);
        assert_eq!(result.files_changed, 2);
        assert!(result.error.is_none());
        let refused = parse_rewind_files_result(&json!({
            "canRewind": false, "error": "File rewinding is not enabled."
        }));
        assert!(!refused.can_rewind);
        assert_eq!(refused.error.as_deref(), Some("File rewinding is not enabled."));
        assert_eq!(refused.files_changed, 0);
    }

    #[test]
    fn pi_command_builders_match_wire_shapes() {
        let value: Value = serde_json::from_str(&pi_set_model_line("ui1", "deepseek", "flash")).unwrap();
        assert_eq!(value["id"], "ui1");
        assert_eq!(value["type"], "set_model");
        assert_eq!(value["provider"], "deepseek");
        assert_eq!(value["modelId"], "flash");

        let value: Value = serde_json::from_str(&pi_set_thinking_level_line("ui2", "high")).unwrap();
        assert_eq!(value["type"], "set_thinking_level");
        assert_eq!(value["level"], "high");

        let value: Value = serde_json::from_str(&pi_fork_line("ui3", "entry-1")).unwrap();
        assert_eq!(value["type"], "fork");
        assert_eq!(value["entryId"], "entry-1");

        let value: Value = serde_json::from_str(&pi_compact_line("ui4", Some(" focus "))).unwrap();
        assert_eq!(value["type"], "compact");
        assert_eq!(value["customInstructions"], "focus");
        let value: Value = serde_json::from_str(&pi_compact_line("ui5", None)).unwrap();
        assert!(value.get("customInstructions").is_none());

        for line in [
            pi_get_state_line("a"),
            pi_get_commands_line("b"),
            pi_get_available_thinking_levels_line("c"),
            pi_get_available_models_line("d"),
            pi_switch_session_line("e", "/tmp/x"),
            pi_new_session_line("f"),
            pi_get_session_stats_line("g"),
        ] {
            let value: Value = serde_json::from_str(&line).unwrap();
            assert!(value.get("type").is_some());
            assert!(value.get("id").is_some());
        }
        let value: Value = serde_json::from_str(&pi_switch_session_line("e", "/tmp/x")).unwrap();
        assert_eq!(value["sessionPath"], "/tmp/x");
    }

    #[test]
    fn codex_request_builders_match_thread_shapes() {
        let line = codex_request_line(7, "thread/fork", codex_thread_fork_before_params(
            "thread-1",
            "turn-2",
            "C:/work",
            Some("gpt-5"),
            ChatPermission::AcceptEdits,
            Some("be helpful"),
        ));
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["jsonrpc"], "2.0");
        assert_eq!(value["id"], 7);
        assert_eq!(value["method"], "thread/fork");
        assert_eq!(value["params"]["threadId"], "thread-1");
        assert_eq!(value["params"]["beforeTurnId"], "turn-2");
        assert_eq!(value["params"]["cwd"], "C:/work");
        assert_eq!(value["params"]["model"], "gpt-5");
        assert_eq!(value["params"]["approvalPolicy"], "on-request");
        assert_eq!(value["params"]["sandbox"], "workspace-write");
        assert_eq!(value["params"]["excludeTurns"], true);
        assert_eq!(value["params"]["ephemeral"], false);
        assert_eq!(value["params"]["developerInstructions"], "be helpful");

        let start: Value = serde_json::from_str(&codex_request_line(
            1,
            "thread/start",
            codex_thread_start_params("C:/work", None, ChatPermission::BypassPermissions, None),
        ))
        .unwrap();
        assert!(start["params"].get("model").is_none());
        assert_eq!(start["params"]["approvalPolicy"], "never");
        assert_eq!(start["params"]["sandbox"], "danger-full-access");

        let resume: Value = serde_json::from_str(&codex_request_line(
            2,
            "thread/resume",
            codex_thread_resume_params("t1", "C:/w", Some("m"), ChatPermission::Plan, None),
        ))
        .unwrap();
        assert_eq!(resume["params"]["threadId"], "t1");
        assert_eq!(resume["params"]["excludeTurns"], false);
        assert_eq!(resume["params"]["sandbox"], "read-only");

        let revert: Value = serde_json::from_str(&codex_request_line(
            3,
            "thread/revert",
            codex_thread_revert_params("t1", "turn-9"),
        ))
        .unwrap();
        assert_eq!(revert["params"]["beforeTurnId"], "turn-9");
        let rollback: Value = serde_json::from_str(&codex_request_line(
            4,
            "thread/rollback",
            codex_thread_rollback_params("t1", 3),
        ))
        .unwrap();
        assert_eq!(rollback["params"]["numTurns"], 3);

        let patch = codex_permission_patch(ChatPermission::Auto);
        assert_eq!(patch["approvalPolicy"], "never");
        assert_eq!(patch["sandboxPolicy"]["type"], "workspaceWrite");
        let settings = codex_settings_update_params("t1", patch);
        assert_eq!(settings["threadId"], "t1");

        let review = codex_review_start_params("t1", Some(" check diffs "));
        assert_eq!(review["target"]["type"], "custom");
        assert_eq!(review["target"]["instructions"], "check diffs");
        let review_default = codex_review_start_params("t1", None);
        assert_eq!(review_default["target"]["type"], "uncommittedChanges");
        assert_eq!(codex_review_notice(None), "/review");
        assert_eq!(codex_review_notice(Some(" x ")), "/review x");
    }
}
