//! Unified Pi / Claude / Codex wire-event reducer backed by `mt_core::agent_wire`.
//!
//! Common streaming, tool, usage, approval, control-reply, error and turn-end
//! records are decoded once via [`mt_core::agent_wire::decode_wire_record`].
//! Thin agent hooks handle UI-only extensions not covered by `agent_wire`.

use mt_core::agent_wire::{
    decode_wire_record, NormalizedTurnEvent, TurnStopReason, WireApproval, WireApprovalKind,
    WireUsage,
};
use mt_gpui_chat::model::approval::{
    needs_approval, TuiPermissionMode, TuiPermissionOption, TuiPermissionPrompt,
};
use mt_gpui_chat::model::context::{compact_tokens, explicit_context_window, prompt_usage};
use mt_gpui_chat::model::delivery::SendEvidenceKind;
use mt_gpui_chat::model::protocol::{codex_request_line, codex_turn_interrupt_params};
use mt_gpui_chat::model::task_dock::{codex_plan_snapshot, task_snapshot};
use mt_gpui_chat::model::timeline::{cap_tool_output, MAX_TOOL_OUTPUT_BYTES};
use mt_gpui_chat::model::types::{ChatPermission, ChatRowModel, ChatTraceEntry, SubagentStep};
use mt_gpui_chat::view::state::{ChatMessage, MessageStatus, Role};
use serde_json::{json, Value};

use super::approval::{
    parse_claude_questions, parse_codex_questions, question_prompt_for, question_title_for,
};
use mt_gpui_chat::model::codex::{codex_diff, codex_tool_end_of, codex_tool_of, codex_user_message_parts};
use mt_gpui_chat::model::persist::{content_text, content_thinking};
use super::helpers::{extract_text, images_of_value, trace_entries, truncate};
use super::responses::json_token_count;
use super::{AgentKind, ApprovalKind, ChatSessionState, Effect, PendingApproval};

const QUEUE_HOLD_NOTICE: &str =
    "The last turn failed, so the queue stopped here. Nothing was sent.";

fn str_at<'a>(v: &'a Value, ptr: &str) -> &'a str {
    v.pointer(ptr).and_then(Value::as_str).unwrap_or("")
}

fn extract_tag_inner<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)?;
    let inner = text[start..start + end].trim();
    (!inner.is_empty()).then_some(inner)
}

fn strip_error_prefix(text: &str) -> &str {
    let t = text.trim();
    t.strip_prefix("Error:").or_else(|| t.strip_prefix("error:")).map_or(t, str::trim)
}
pub(super) fn non_empty<'a>(v: Option<&'a Value>) -> Option<&'a str> {
    v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

pub(super) fn pi_queue_texts(value: &Value) -> Vec<String> {
    ["steering", "followUp"]
        .iter()
        .filter_map(|k| value.get(*k).and_then(Value::as_array))
        .flatten()
        .filter_map(|item| item.as_str().or_else(|| item.get("text").and_then(Value::as_str)))
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

fn prompt_options(title: String, labels: &[&str], mode: TuiPermissionMode) -> TuiPermissionPrompt {
    TuiPermissionPrompt {
        title,
        options: labels
            .iter()
            .enumerate()
            .map(|(index, label)| TuiPermissionOption { label: (*label).to_string(), index, digit: None })
            .collect(),
        selected: 0,
        mode,
    }
}

fn wire_usage_json(u: &WireUsage, total_override: Option<f64>) -> Value {
    let sum = (u.input_tokens + u.output_tokens + u.cache_read_tokens + u.cache_write_tokens) as f64;
    json!({
        "input": u.input_tokens as f64,
        "output": u.output_tokens as f64,
        "cacheRead": u.cache_read_tokens as f64,
        "cacheWrite": u.cache_write_tokens as f64,
        "totalTokens": total_override.unwrap_or(sum),
    })
}

impl ChatSessionState {
    pub(super) fn apply_wire_record(&mut self, record: &Value) -> Vec<Effect> {
        if self.agent == AgentKind::Claude {
            if let Some(parent_id) = non_empty(record.get("parent_tool_use_id")) {
                self.apply_claude_child_record(parent_id, record);
                return Vec::new();
            }
        }
        let kind = record.get("type").and_then(Value::as_str).unwrap_or("");
        let method = record.get("method").and_then(Value::as_str).unwrap_or("");

        // Codex: ignore notifications from another thread (forked copy or subagent).
        if self.agent == AgentKind::Codex
            && !method.is_empty()
            && method != "thread/started"
            && record.get("id").is_none_or(Value::is_null)
            && non_empty(record.pointer("/params/threadId"))
                .zip(self.codex_thread_id.as_deref())
                .is_some_and(|(ev, ours)| ev != ours)
        {
            return Vec::new();
        }

        if kind == "turn_duration" {
            let ms = record.get("durationMs").or_else(|| record.get("duration_ms")).and_then(Value::as_f64);
            if let Some(ms) = ms { self.note_turn_duration(ms); }
            return Vec::new();
        }

        // Pre-hooks for record headers that agent_wire folds or omits.
        match (self.agent, kind) {
            (AgentKind::Pi, "message_start") => {
                match str_at(record, "/message/role") {
                    "assistant" => {
                        self.echoed_users.retain(|e| e.queued);
                        self.begin_reasoning_message();
                        self.note_busy(true);
                        self.speed_clock_open();
                        self.streamed_text.clear();
                        self.stream_model = self.assistant_record_model(record);
                        self.settle_pending_send(SendEvidenceKind::Taken, "");
                    }
                    "user" => self.apply_pi_user_message(record),
                    _ => {}
                }
                return Vec::new();
            }
            (AgentKind::Claude, "stream_event") if str_at(record, "/event/type") == "message_start" => {
                if !self.busy { self.speed_banked_ms = 0.0; }
                self.bank_speed_window();
                self.streamed_text.clear();
                self.begin_reasoning_message();
                self.note_busy(true);
                self.speed_clock_open();
                self.stream_model = self.assistant_record_model(record);
                if let Some(u) = record.pointer("/event/message/usage") {
                    self.apply_claude_usage(record, u);
                }
                return Vec::new();
            }
            (AgentKind::Claude, "stream_event") if str_at(record, "/event/type") == "message_delta" => {
                // Per-request prompt usage arrives here on --include-partial-messages streams (assistant snapshots can carry zeros).
                if let Some(u) = record.pointer("/event/usage") {
                    self.apply_claude_usage(record, u);
                }
            }
            (AgentKind::Claude, "assistant") => {
                self.note_busy(true);
                self.note_assistant_model(record);
                if let Some(u) = record.pointer("/message/usage") {
                    self.apply_claude_usage(record, u);
                }
                if !self.reasoning_streamed {
                    if let Some(blocks) = record.pointer("/message/content").and_then(Value::as_array) {
                        for (i, b) in blocks.iter().enumerate() {
                            if b.get("type").and_then(Value::as_str) == Some("thinking") {
                                if let Some(t) = b.get("thinking").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                                    let key = format!("{}:thinking:{i}", self.current_reasoning_key);
                                    self.push_reasoning_block(&key, t);
                                }
                            }
                        }
                    }
                }
            }
            (AgentKind::Claude, "system") => {
                match record.get("subtype").and_then(Value::as_str).unwrap_or("") {
                    "background_tasks_changed" => {
                        self.replace_background_tasks(record.get("tasks").unwrap_or(&Value::Null));
                    }
                    "conversation_reset" => {
                        self.messages.clear();
                        self.task_dock = Default::default();
                        self.title_auto = None;
                        self.claude_title_requested = false;
                        self.usage = None; self.pending_tps = None;
                        self.hint_bar = None;
                    }
                    _ => self.apply_claude_system(record),
                }
                return Vec::new();
            }
            (AgentKind::Pi, "message_end") => {
                if str_at(record, "/message/role") != "assistant" {
                    return Vec::new();
                }
                if !matches!(str_at(record, "/message/stopReason"), "error" | "aborted") {
                    self.pi_turn_failed = false;
                }
                if let Some(u) = record.pointer("/message/usage") {
                    self.observe_usage(u);
                    let out = u.get("output").or_else(|| u.get("outputTokens")).or_else(|| u.get("output_tokens")).and_then(Value::as_f64).unwrap_or(0.0);
                    let ms = record.pointer("/message/durationMs").or_else(|| record.get("durationMs")).and_then(Value::as_f64);
                    self.speed_apply(out, ms);
                }
                self.note_assistant_model(record);
                self.apply_pi_message_end_blocks(record);
            }
            _ => {}
        }

        let mut handled_usage = false;
        for event in decode_wire_record(self.agent.to_wire(), record) {
            match event {
                NormalizedTurnEvent::SessionDiscovered { session_id, request_id } => {
                    if self.agent == AgentKind::Codex && request_id.is_none() {
                        if self.codex_thread_id.is_none() {
                            self.codex_thread_id = Some(session_id.clone());
                            self.conversation_id = Some(session_id);
                        }
                        return self.flush_pending_codex_turn();
                    }
                }
                NormalizedTurnEvent::TurnStarted { turn_id, .. } => {
                    if let Some(eff) = self.on_turn_started(kind, turn_id.as_deref()) {
                        return eff;
                    }
                }
                NormalizedTurnEvent::TextDelta(delta) => {
                    self.speed_clock_delta();
                    match self.agent {
                        AgentKind::Claude => {
                            self.streamed_text.push_str(&delta);
                            self.push_assistant_delta(&delta);
                        }
                        AgentKind::Codex => {
                            let item_id = record.pointer("/params/itemId").and_then(Value::as_str);
                            if !self.pending_codex_steers.is_empty() && !self.has_codex_assistant_item(item_id) {
                                self.flush_accepted_codex_steers();
                            }
                            self.push_assistant_delta_with_id(item_id, &delta);
                        }
                        AgentKind::Pi => { self.streamed_text.push_str(&delta); self.push_assistant_delta(&delta); }
                    }
                }
                NormalizedTurnEvent::ThinkingDelta(delta) => {
                    self.speed_clock_delta();
                    if self.agent == AgentKind::Codex {
                        let block = record.pointer("/params/summaryIndex").and_then(Value::as_u64).unwrap_or(0);
                        self.push_codex_reasoning_delta(str_at(record, "/params/itemId"), block, &delta);
                    } else {
                        if self.agent == AgentKind::Pi { self.streamed_text.push_str(&delta); }
                        self.push_reasoning_delta(&delta);
                    }
                }
                NormalizedTurnEvent::AssistantMessage { text, .. } => {
                    self.on_assistant_message(record, &text);
                }
                NormalizedTurnEvent::ToolStarted { id, name, args, item_kind } => {
                    self.on_tool_started(id.as_deref(), &name, &args, item_kind.as_deref());
                }
                NormalizedTurnEvent::ToolUpdated { id, name, delta } => {
                    self.on_tool_updated(record, id.as_deref().unwrap_or(""), name.as_deref().unwrap_or(""), &delta);
                }
                NormalizedTurnEvent::ToolFinished { id, name, output, is_error } => {
                    self.on_tool_finished(record, id.as_deref(), name.as_deref(), &output, is_error);
                }
                NormalizedTurnEvent::ApprovalRequested(approval) => {
                    return match self.agent {
                        AgentKind::Claude => self.on_claude_approval(approval),
                        AgentKind::Codex => self.on_codex_approval(approval),
                        AgentKind::Pi => Vec::new(),
                    };
                }
                NormalizedTurnEvent::ApprovalResolved { request_id } => {
                    self.clear_matching_codex_approval(Some(&request_id));
                }
                NormalizedTurnEvent::ControlReply { .. } => {
                    return match self.agent {
                        AgentKind::Pi => self.apply_pi_response(record),
                        AgentKind::Claude => self.apply_control_response(record),
                        AgentKind::Codex => self.apply_codex_response(record),
                    };
                }
                NormalizedTurnEvent::UsageObserved { usage, .. } => {
                    handled_usage = true;
                    if self.agent == AgentKind::Codex {
                        self.apply_codex_usage(record, Some(&usage));
                    }
                }
                NormalizedTurnEvent::TurnError { message, will_retry, .. } => {
                    self.on_turn_error(record, kind, &message, will_retry);
                }
                NormalizedTurnEvent::TurnRecovered => {
                    if self.agent == AgentKind::Pi {
                        self.pi_turn_failed = false;
                    }
                }
                NormalizedTurnEvent::TurnEnded { stop_reason, result_text, error, .. } => {
                    if let Some(eff) = self.on_turn_ended(record, stop_reason, result_text, error) {
                        return eff;
                    }
                }
                NormalizedTurnEvent::TurnSettled { aborted } => {
                    if aborted {
                        self.add_system("Stopped this turn.");
                    }
                    self.note_busy(false);
                    self.echoed_users.clear();
                    self.needs_pi_stats_refresh = true;
                    if std::mem::take(&mut self.pi_turn_failed) {
                        self.hold_queue_on_failure(QUEUE_HOLD_NOTICE);
                        return Vec::new();
                    }
                    return if self.pi_queue_held { Vec::new() } else { self.drain_after_turn() };
                }
            }
        }

        // Post-hooks & UI-only extensions not represented in NormalizedTurnEvent.
        match self.agent {
            AgentKind::Pi => {
                if kind == "message_end" {
                    self.finish_streaming(MessageStatus::Complete);
                    self.finish_reasoning(MessageStatus::Complete);
                    self.reasoning_streamed = false;
                    return Vec::new();
                }
                if kind == "message_update" {
                    if str_at(record, "/assistantMessageEvent/type") == "text_end" {
                        let text = str_at(record, "/assistantMessageEvent/content");
                        if !text.is_empty() && self.trailing_assistant_empty() {
                            self.push_assistant_delta(text);
                        }
                    }
                    if matches!(str_at(record, "/assistantMessageEvent/type"), "text_delta" | "thinking_delta") {
                        let output = record.pointer("/message/usage").and_then(|u| u.get("output").or_else(|| u.get("outputTokens")).or_else(|| u.get("output_tokens"))).and_then(Value::as_f64).filter(|v| *v > 0.0)
                            .unwrap_or(self.streamed_text.len() as f64 / 4.0);
                        self.speed_apply_live(output);
                    }
                    return Vec::new();
                }
                self.apply_pi_ui_extension(record, kind);
                Vec::new()
            }
            AgentKind::Claude => {
                if kind == "assistant" {
                    self.finish_reasoning(MessageStatus::Complete);
                    self.reasoning_streamed = false;
                } else if kind == "user" {
                    let text = extract_text(record.get("message"));
                    if text.contains("[Request interrupted by user]") {
                        self.add_system("Stopped this turn.");
                    } else if let Some(err) = extract_tag_inner(&text, "local-command-stderr") {
                        self.compacting = false;
                        self.compact_reported = true;
                        self.add_error(strip_error_prefix(err));
                    }
                } else if kind == "command_lifecycle" {
                    self.apply_claude_command_lifecycle(record);
                }
                Vec::new()
            }
            AgentKind::Codex => {
                if method.is_empty() {
                    return self.apply_codex_response(record);
                }
                if method == "thread/tokenUsage/updated" && !handled_usage {
                    self.apply_codex_usage(record, None);
                } else if method == "serverRequest/resolved" && record.pointer("/params/requestId").is_none() {
                    self.clear_matching_codex_approval(record.pointer("/params/id"));
                } else if method == "item/completed"
                    && str_at(record, "/params/item/type") == "agentMessage"
                    && record.pointer("/params/item/text").is_none()
                {
                    self.settle_pending_send(SendEvidenceKind::Taken, "");
                    self.finish_streaming(MessageStatus::Complete);
                } else if matches!(method, "item/started" | "item/completed")
                    && str_at(record, "/params/item/type") == "userMessage"
                {
                    self.apply_codex_user_message(record, method == "item/started");
                } else {
                    return self.apply_codex_ui_extension(record, method);
                }
                Vec::new()
            }
        }
    }

    // --------------------------------------------------- shared event reducers

    fn assistant_record_model(&self, record: &Value) -> Option<ChatRowModel> {
        let msg = record.pointer("/event/message").or_else(|| record.get("message")).unwrap_or(record);
        match self.agent {
            AgentKind::Pi => ChatRowModel::clean(msg.get("provider").and_then(Value::as_str), msg.get("model").and_then(Value::as_str)?),
            AgentKind::Claude => ChatRowModel::clean(Some("claude"), non_empty(record.get("requestedModel")).or_else(|| msg.get("model").and_then(Value::as_str))?),
            AgentKind::Codex => self.current_row_model(),
        }
    }
    fn note_assistant_model(&mut self, record: &Value) { if let Some(m) = self.assistant_record_model(record) { self.stream_model = Some(m); } self.sync_streaming_assistant_model(); }

    fn trailing_assistant_empty(&self) -> bool {
        self.messages
            .iter()
            .rev()
            .find(|m| m.role == Role::Assistant)
            .map(|m| m.text.is_empty())
            .unwrap_or(true)
    }

    fn on_turn_started(&mut self, kind: &str, turn_id: Option<&str>) -> Option<Vec<Effect>> {
        match self.agent {
            AgentKind::Pi => {
                self.note_busy(true);
                self.settle_pending_send(SendEvidenceKind::Taken, "");
            }
            AgentKind::Claude if kind == "assistant" => self.note_busy(true),
            AgentKind::Claude => {}
            AgentKind::Codex => {
                self.note_busy(true);
                self.speed_clock_open();
                self.settle_pending_send(SendEvidenceKind::Taken, "");
                if let Some(turn_id) = turn_id.filter(|id| !id.is_empty()) {
                    self.current_codex_turn_id = Some(turn_id.to_string());
                    if !self.codex_turns.iter().any(|existing| existing == turn_id) {
                        self.codex_turns.push(turn_id.to_string());
                    }
                    if std::mem::take(&mut self.codex_interrupt_requested) {
                        if let Some(thread_id) = self.codex_thread_id.clone() {
                            let req_id = self.next_codex_request("turn/interrupt");
                            return Some(vec![Effect::SendLine(codex_request_line(
                                req_id,
                                "turn/interrupt",
                                codex_turn_interrupt_params(&thread_id, turn_id),
                            ))]);
                        }
                    }
                }
            }
        }
        None
    }

    fn on_assistant_message(&mut self, record: &Value, text: &str) {
        match self.agent {
            AgentKind::Pi => {
                if !text.is_empty() && self.trailing_assistant_empty() {
                    self.push_assistant_delta(text);
                }
            }
            AgentKind::Claude => {
                let local_failed = record.pointer("/local_command_outcome/kind").and_then(Value::as_str) == Some("failed")
                    || record.get("local_command_source").and_then(Value::as_str).is_some_and(|s| s.contains("<local-command-stderr>"));
                if local_failed {
                    self.compacting = false;
                    self.compact_reported = true;
                    if !text.trim().is_empty() { self.add_error(strip_error_prefix(text.trim())); }
                    return;
                }
                if text.is_empty() || (!self.streamed_text.is_empty() && self.streamed_text.contains(text)) {
                    return;
                }
                let rest = if !self.streamed_text.is_empty() && text.starts_with(&self.streamed_text) {
                    &text[self.streamed_text.len()..]
                } else {
                    text
                };
                if !rest.is_empty() {
                    if rest.trim_start().starts_with("API Error") {
                        self.add_error(rest);
                    } else {
                        self.push_assistant_delta(rest);
                    }
                    self.streamed_text.push_str(rest);
                }
            }
            AgentKind::Codex => self.finish_codex_text_item(str_at(record, "/params/item/id"), text),
        }
    }

    fn on_tool_started(&mut self, id: Option<&str>, name: &str, args: &Value, item_kind: Option<&str>) {
        match self.agent {
            AgentKind::Pi => {
                self.start_tool(id, if name.is_empty() { "tool" } else { name }, (!args.is_null()).then_some(args));
            }
            AgentKind::Claude => {
                let n = if name.is_empty() { "tool" } else { name };
                let args_opt = (!args.is_null()).then_some(args);
                self.observe_task(n, args_opt, None);
                self.start_tool(id, n, args_opt);
            }
            AgentKind::Codex => {
                if item_kind == Some("contextCompaction") {
                    self.busy = true;
                    self.status = "Compacting…".into();
                    if !self.compacting {
                        self.compacting = true;
                        self.compact_reported = false;
                        self.codex_compaction_usage_updated = false;
                        self.add_system("Compacting conversation…");
                    }
                    return;
                }
                if matches!(item_kind, Some("plan" | "reasoning")) {
                    return;
                }
                if let Some(tool) = codex_tool_of(args) {
                    let id = id.filter(|s| !s.is_empty());
                    if let Some(id) = id {
                        self.tool_names.insert(id.to_string(), tool.name.clone());
                    }
                    self.start_tool(id, &tool.name, Some(&Value::Object(tool.args)));
                }
            }
        }
    }

    fn on_tool_updated(&mut self, record: &Value, id: &str, name: &str, delta: &Value) {
        if delta.is_null() {
            return;
        }
        let text = extract_text(Some(delta));
        if text.is_empty() {
            return;
        }
        self.update_tool_partial(id, name, &text);
        if let Some(index) = self.find_tool_index(id) {
            let images = images_of_value(Some(delta));
            let trace = trace_entries(record.get("trace"));
            if let Some(tool) = self.messages[index].tool.as_mut() {
                if !images.is_empty() {
                    tool.images = images;
                }
                if !trace.is_empty() {
                    tool.trace = trace;
                }
            }
        }
    }

    fn on_tool_finished(&mut self, record: &Value, id: Option<&str>, name: Option<&str>, output: &Value, is_error: bool) {
        match self.agent {
            AgentKind::Pi => {
                let n = name.filter(|s| !s.is_empty()).unwrap_or("tool");
                let res = (!output.is_null()).then_some(output);
                let text = extract_text(res);
                if !is_error {
                    let details = res
                        .and_then(|v| v.get("details").or_else(|| v.get("result")))
                        .or_else(|| record.get("details"));
                    self.observe_task(n, record.get("args"), details);
                }
                self.finish_tool(id, n, record.get("args"), res, text, is_error);
                if let Some(index) = self.find_tool_index(id.unwrap_or("")) {
                    let trace = trace_entries(record.get("trace"));
                    if let Some(tool) = self.messages[index].tool.as_mut() {
                        if !trace.is_empty() {
                            tool.trace = trace;
                        }
                    }
                }
            }
            AgentKind::Claude => {
                let id_str = id.unwrap_or("");
                self.note_background_task_model(record);
                let n = self.tool_names.get(id_str).cloned().unwrap_or_else(|| "tool".to_string());
                let content = (!output.is_null()).then_some(output);
                let text = extract_text(content);
                if is_error && needs_approval(&text) && self.permission != ChatPermission::BypassPermissions {
                    let (label, action_id) = match self.permission {
                        ChatPermission::Auto | ChatPermission::AcceptEdits => ("Switch to Full access", "permission:bypassPermissions"),
                        _ => ("Switch to Auto", "permission:auto"),
                    };
                    self.hint_bar = Some(mt_gpui_chat::view::ChatHintBar {
                        text: "A tool was denied for lack of permission.".to_string(),
                        action_label: Some(label.to_string()),
                        action_id: Some(action_id.to_string()),
                    });
                }
                let result = content.map(|c| json!({ "content": c }));
                let args = self.tool_args_for(id_str);
                self.finish_tool(Some(id_str).filter(|s| !s.is_empty()), &n, args.as_ref(), result.as_ref(), text, is_error);
            }
            AgentKind::Codex => {
                let id_str = id.unwrap_or("");
                match name.unwrap_or("") {
                    "plan" => self.finish_codex_text_item(id_str, output.get("text").and_then(Value::as_str).unwrap_or("")),
                    "contextCompaction" => {
                        self.compacting = false;
                        self.compact_reported = true;
                        if is_error {
                            self.codex_compaction_usage_updated = false;
                            self.add_error("Compacting conversation failed.");
                        } else {
                            self.mark_codex_compacted_usage(Some(output));
                            self.add_system("Context compacted.");
                        }
                    }
                    "reasoning" => self.finish_codex_reasoning_item(id_str, output),
                    _ => self.finish_codex_tool_item(id_str, output),
                }
            }
        }
    }

    fn on_turn_error(&mut self, record: &Value, kind: &str, message: &str, will_retry: bool) {
        match self.agent {
            AgentKind::Pi => match kind {
                "message_end" => {}
                "turn_end" => match str_at(record, "/message/stopReason") {
                    "aborted" => self.add_system("Stopped this turn."),
                    "error" => {
                        self.pi_turn_failed = true;
                        self.add_error(message);
                    }
                    _ => {}
                },
                "auto_retry_end" => self.add_error(format!("Retry failed: {message}")),
                _ => self.add_error(message),
            },
            AgentKind::Claude => self.add_error(message),
            AgentKind::Codex => {
                if will_retry {
                    self.add_system(format!("Retrying: {message}"));
                } else {
                    self.codex_last_error = Some(message.to_string());
                    if !self.busy {
                        self.add_error(message);
                    }
                }
            }
        }
    }

    fn on_turn_ended(
        &mut self,
        record: &Value,
        stop_reason: TurnStopReason,
        result_text: Option<String>,
        error: Option<String>,
    ) -> Option<Vec<Effect>> {
        match self.agent {
            AgentKind::Pi => {
                self.needs_pi_stats_refresh = true;
                None
            }
            AgentKind::Claude => Some(self.finish_claude_result(record, stop_reason)),
            AgentKind::Codex => {
                let status = str_at(record, "/params/turn/status");
                if let Some(ms) = record.pointer("/params/turn/durationMs").and_then(Value::as_f64) {
                    self.note_turn_duration(ms);
                }
                self.current_codex_turn_id = None;
                self.codex_interrupt_requested = false;
                let was_busy = self.busy;
                self.compacting = false;
                self.compact_reported = false;
                self.codex_compaction_usage_updated = false;
                self.flush_accepted_codex_steers();
                self.clear_user_echo_tracking();
                self.note_busy(false);
                self.speed_clock_reset();
                match stop_reason {
                    TurnStopReason::Error => {
                        let msg = error
                            .or(result_text)
                            .or_else(|| self.codex_last_error.take())
                            .unwrap_or_else(|| "The Codex turn failed.".to_string());
                        self.add_error(msg);
                        self.hold_queue_on_failure(QUEUE_HOLD_NOTICE);
                        return Some(Vec::new());
                    }
                    TurnStopReason::Aborted => self.add_system("Stopped this turn."),
                    TurnStopReason::Completed => {}
                }
                self.codex_last_error = None;
                // A pending user turn deferred behind `pending_codex_compact` is
                // sent once the compaction turn settles.
                let mut effects = self.flush_pending_codex_turn();
                if was_busy || status == "completed" {
                    effects.extend(self.drain_after_turn());
                }
                Some(effects)
            }
        }
    }

    /// Claude sends `background_tasks_changed` before the Agent tool result; the result's
    /// `tool_use_result.resolvedModel` keyed by `agentId` (= background task_id) supplies the model.
    fn note_background_task_model(&mut self, record: &Value) {
        let text_at = |key: &str| record.pointer(&format!("/tool_use_result/{key}")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        if let (Some(id), Some(model)) = (text_at("agentId"), text_at("resolvedModel")) {
            self.background_task_models.insert(id.to_string(), model.to_string());
            for task in self.background_tasks.iter_mut().filter(|t| t.id == id) { task.model = Some(model.to_string()); }
        }
    }

    pub(super) fn observe_task(&mut self, name: &str, args: Option<&Value>, details: Option<&Value>) {
        if let Some(snapshot) = task_snapshot(name, args, details) {
            self.task_dock.observe(snapshot);
        }
    }

    // --------------------------------------------------- Pi UI-only extensions

    fn consume_echoed_user(&mut self, text: &str, images: &[mt_gpui_chat::model::types::ChatImage], allow_expanded_tail: bool) -> bool {
        if let Some(pos) = self.echoed_users.iter().position(|e| {
            (e.text == text || e.text.trim() == text.trim()) && e.images == images
        }) {
            self.echoed_users.remove(pos);
            return true;
        }
        if allow_expanded_tail
            && self.messages.last().is_some_and(|m| m.role == Role::User)
            && self.echoed_users.front().is_some_and(|e| e.images == images)
        {
            self.echoed_users.pop_front();
            return true;
        }
        false
    }

    fn apply_pi_user_message(&mut self, record: &Value) {
        let content = record.pointer("/message/content");
        let text = content_text(content);
        let images = images_of_value(content);
        if text.trim().is_empty() && images.is_empty() {
            return;
        }
        if self.consume_echoed_user(&text, &images, true) {
            return;
        }
        // Pi steer prompts are not echoed optimistically; a user message arriving
        // from the wire while a timed turn is still busy is a mid-turn steer.
        let is_steer = self.busy && self.live_turn_started_ms.is_some();
        self.finish_streaming(MessageStatus::Complete);
        self.finish_reasoning(MessageStatus::Complete);
        if is_steer {
            self.push_steer_user_message(&text, &images);
        } else {
            self.push_user_message(&text, &images);
        }
    }

    fn apply_pi_message_end_blocks(&mut self, record: &Value) {
        if !self.reasoning_streamed {
            let base = self.current_reasoning_key.clone();
            for (i, thinking) in content_thinking(record.pointer("/message/content")).into_iter().enumerate() {
                self.push_reasoning_block(&format!("{base}:thinking:{i}"), &thinking);
            }
        }
        let Some(blocks) = record.pointer("/message/content").and_then(Value::as_array) else {
            return;
        };
        for b in blocks.iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("toolCall")) {
            let id = b.get("id").and_then(Value::as_str);
            let name = b.get("name").and_then(Value::as_str).unwrap_or("tool");
            let args = b.get("arguments");
            if let Some(index) = id.and_then(|id| self.find_tool_index(id)) {
                if let Some(tool) = self.messages[index].tool.as_mut() {
                    if tool.args.is_none() {
                        tool.args = args.cloned();
                    }
                }
            } else {
                self.start_tool(id, name, args);
            }
        }
    }

    fn apply_pi_ui_extension(&mut self, record: &Value, kind: &str) {
        match kind {
            "extension_ui_request" => match record.get("method").and_then(Value::as_str).unwrap_or("") {
                "notify" => {
                    if let Some(msg) = non_empty(record.get("message")) {
                        self.add_system(msg);
                    }
                }
                "setStatus" => {
                    if record.get("statusKey").and_then(Value::as_str) == Some("mt-subagents") {
                        let text = record.get("statusText").cloned().unwrap_or(Value::Null);
                        self.background_tasks = mt_gpui_chat::model::rpc::background_subagents(&text, Self::now_ms());
                    } else if let Some(text) = non_empty(record.get("statusText")) {
                        self.status = text.to_string();
                    } else {
                        self.status = if self.busy { "Working…" } else { "Idle" }.to_string();
                    }
                }
                method @ ("select" | "confirm" | "input" | "editor") => self.open_pi_approval(record, method),
                _ => {}
            },
            "thinking_level_changed" => {
                if let Some(level) = non_empty(record.get("level").or_else(|| record.get("thinkingLevel"))) {
                    self.thinking_level = Some(level.to_string());
                    self.effort = Some(level.to_string());
                }
            }
            "compaction_start" => {
                self.busy = true;
                self.status = "Compacting…".into();
                if !self.compacting {
                    self.compacting = true;
                    self.compact_reported = false;
                    self.add_system("Compacting conversation…");
                }
            }
            "compaction_end" => {
                let was_manual = std::mem::take(&mut self.pi_manual_compacting)
                    || record.get("reason").and_then(Value::as_str) == Some("manual");
                self.compacting = false;
                self.compact_reported = true;
                let aborted = record.get("aborted").and_then(Value::as_bool) == Some(true);
                let err = non_empty(record.get("errorMessage"));
                if aborted {
                    self.add_system("Compaction cancelled.");
                } else if let Some(msg) = err {
                    let clean = msg.strip_prefix("Compaction failed: ").unwrap_or(msg);
                    self.add_error(format!("Compacting conversation failed: {clean}"));
                } else {
                    let result = record.get("result");
                    let before = json_token_count(result.and_then(|r| r.get("tokensBefore")));
                    let after = json_token_count(result.and_then(|r| r.get("estimatedTokensAfter")));
                    if after > 0 { self.apply_compacted_tokens(after); }
                    let summary = str_at(record, "/result/summary");
                    let range = if before > 0 && after > 0 {
                        format!(" ({} → {} tokens)", compact_tokens(before), compact_tokens(after))
                    } else { String::new() };
                    if summary.is_empty() {
                        self.add_system(format!("Context compacted{range}."));
                    } else {
                        self.add_system(format!("Context compacted{range}: {}", truncate(summary, 240)));
                    }
                }
                self.needs_pi_stats_refresh = true;
                if was_manual { self.note_busy(false); }
            }
            "auto_retry_start" => self.status = "Retrying…".to_string(),
            "session_info_changed" => {
                if let Some(name) = record.get("name").and_then(Value::as_str) {
                    self.apply_agent_title(name);
                }
            }
            "bash_execution_update" => {
                if let Some(output) = non_empty(record.get("output")) {
                    self.status = truncate(output, 80);
                }
            }
            _ => {}
        }
    }

    fn open_pi_approval(&mut self, record: &Value, method: &str) {
        let id = record.get("id").and_then(Value::as_str).unwrap_or("");
        if id.is_empty() {
            return;
        }
        let fallback = if matches!(method, "input" | "editor") { "Input required" } else { "Question" };
        let title = non_empty(record.get("title")).unwrap_or(fallback).to_string();
        let mut options: Vec<TuiPermissionOption> = record
            .get("options")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .enumerate()
                    .map(|(index, label)| TuiPermissionOption { label: label.to_string(), index, digit: None })
                    .collect()
            })
            .unwrap_or_default();
        if options.is_empty() && !matches!(method, "input" | "editor") {
            let labels: &[&str] = if method == "confirm" { &["Yes", "No"] } else { &["Allow", "Deny"] };
            options = prompt_options(String::new(), labels, TuiPermissionMode::Arrow).options;
        }
        self.approval = Some(PendingApproval {
            kind: ApprovalKind::PiExtension { request_id: id.to_string(), method: method.to_string() },
            prompt: TuiPermissionPrompt { title: title.clone(), options, selected: 0, mode: TuiPermissionMode::Arrow },
            title,
        });
        self.status = "Waiting for approval".to_string();
    }

    // ----------------------------------------------- Claude UI-only extensions

    fn apply_claude_child_record(&mut self, parent_id: &str, record: &Value) {
        let Some(index) = self.find_tool_index(parent_id) else {
            return;
        };
        for event in decode_wire_record(mt_core::agent_kind::AgentKind::Claude, record) {
            match event {
                NormalizedTurnEvent::AssistantMessage { text, .. } => {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        if let Some(tool) = self.messages[index].tool.as_mut() {
                            tool.trace.push(ChatTraceEntry {
                                kind: "text".into(),
                                text: Some(trimmed.into()),
                                id: None,
                                name: None,
                                args: None,
                                output: None,
                                is_error: None,
                            });
                        }
                        if let Some(run) = self.messages[index].subagent.as_mut() {
                            run.set_reply(trimmed, false);
                        }
                    }
                }
                NormalizedTurnEvent::ToolStarted { id, name, args, .. } => {
                    let cname = if name.is_empty() { "tool".into() } else { name };
                    let cargs = (!args.is_null()).then_some(args);
                    if let Some(tool) = self.messages[index].tool.as_mut() {
                        tool.trace.push(ChatTraceEntry {
                            kind: "tool".into(),
                            text: Some(cname.clone()),
                            id: id.clone(),
                            name: Some(cname.clone()),
                            args: cargs.clone(),
                            output: None,
                            is_error: None,
                        });
                    }
                    if let Some(run) = self.messages[index].subagent.as_mut() {
                        let key = id.unwrap_or_else(|| format!("step:{}", run.steps.len()));
                        let detail = cargs.as_ref().map(|v| truncate(&v.to_string(), 160)).unwrap_or_default();
                        run.steps.push(SubagentStep {
                            key,
                            kind: "tool".into(),
                            title: cname,
                            detail,
                            output: String::new(),
                            is_error: false,
                        });
                    }
                }
                NormalizedTurnEvent::ToolFinished { id, output, is_error, .. } => {
                    let cid = id.as_deref().unwrap_or("");
                    let text = extract_text((!output.is_null()).then_some(&output));
                    if let Some(tool) = self.messages[index].tool.as_mut() {
                        if let Some(e) = tool.trace.iter_mut().rev().find(|e| e.kind == "tool" && e.id.as_deref() == Some(cid)) {
                            e.output = Some(text.clone());
                            e.is_error = Some(is_error);
                        }
                    }
                    if let Some(run) = self.messages[index].subagent.as_mut() {
                        if let Some(s) = run.steps.iter_mut().rev().find(|s| s.key == cid) {
                            s.output = text;
                            s.is_error = is_error;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn claude_explicit_window(&self, record: &Value, usage: &Value, model_hint: Option<&str>) -> Option<u64> {
        explicit_context_window(usage)
            .or_else(|| record.get("message").and_then(explicit_context_window))
            .or_else(|| explicit_context_window(record))
            .or_else(|| {
                let mu = record.get("modelUsage").and_then(Value::as_object)?;
                model_hint
                    .as_deref()
                    .and_then(|name| mu.get(name).and_then(explicit_context_window))
                    .or_else(|| (mu.len() == 1).then(|| mu.values().next().and_then(explicit_context_window)).flatten())
                    .or_else(|| mu.values().find_map(explicit_context_window))
            })
    }

    fn apply_claude_usage(&mut self, record: &Value, usage: &Value) {
        let prompt: f64 = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]
            .iter()
            .map(|k| usage.get(*k).and_then(Value::as_f64).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0))
            .sum();
        if prompt <= 0.0 { return; }
        let model_hint = non_empty(record.get("requestedModel"))
            .or_else(|| self.model.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .or_else(|| non_empty(record.pointer("/message/model")))
            .or_else(|| non_empty(record.pointer("/event/message/model")))
            .map(str::to_string);
        let explicit_window = self.claude_explicit_window(record, usage, model_hint.as_deref());
        let catalog_window = model_hint.as_deref().and_then(|id| self.model_context_window_for(id));
        if let Some(parsed) = mt_gpui_chat::model::claude::claude_usage(usage, model_hint.as_deref(), explicit_window, catalog_window) {
            self.set_usage(parsed);
        }
    }

    fn apply_claude_command_lifecycle(&mut self, record: &Value) {
        let uuid = record.get("command_uuid").or_else(|| record.get("uuid")).and_then(Value::as_str).unwrap_or("");
        let detail = record.get("reason").or_else(|| record.get("error")).and_then(Value::as_str).unwrap_or("");
        let evidence = match record.get("state").and_then(Value::as_str).unwrap_or("") {
            "started" | "running" | "completed" => Some(SendEvidenceKind::Taken),
            "queued" => Some(SendEvidenceKind::Queued),
            "cancelled" | "discarded" | "refused" | "failed" => Some(SendEvidenceKind::Refused),
            _ => None,
        };
        if let Some(kind) = evidence {
            if !uuid.is_empty() && self.delivery.state_of(uuid).is_some() {
                self.delivery.evidence(uuid, kind, detail);
                if self.pending_send.as_deref() == Some(uuid) {
                    self.pending_send = None;
                }
            } else {
                self.settle_pending_send(kind, detail);
            }
        }
    }

    fn finish_claude_result(&mut self, record: &Value, stop_reason: TurnStopReason) -> Vec<Effect> {
        if let Some(uuids) = record.get("user_message_uuids").and_then(Value::as_array) {
            for uuid in uuids.iter().filter_map(Value::as_str).filter(|u| !u.is_empty()) {
                if self.delivery.state_of(uuid).is_some() {
                    self.delivery.evidence(uuid, SendEvidenceKind::Taken, "");
                    if self.pending_send.as_deref() == Some(uuid) {
                        self.pending_send = None;
                    }
                }
            }
        }
        let subtype = record.get("subtype").and_then(Value::as_str).unwrap_or("");
        let interrupted = matches!(
            record.get("terminal_reason").and_then(Value::as_str).unwrap_or(""),
            "aborted_streaming" | "aborted_tools"
        ) || subtype == "interrupted";
        let superseded = record.get("superseded").and_then(Value::as_bool) == Some(true);
        let failed = !interrupted && !superseded && stop_reason == TurnStopReason::Error;
        let was_compacting = self.compacting;
        let compact_reported = std::mem::take(&mut self.compact_reported);
        let is_compact_cmd = record.get("local_command").and_then(Value::as_str) == Some("compact");
        if let Some(ms) = record.get("duration_ms").or_else(|| record.get("durationMs")).and_then(Value::as_f64) {
            self.note_turn_duration(ms);
        }
        self.note_busy(false);
        if failed {
            let msg = non_empty(record.get("result"))
                .or_else(|| (!subtype.is_empty()).then_some(subtype))
                .unwrap_or("Claude returned an error.");
            self.add_error(msg);
            self.refuse_pending_send(msg);
        } else {
            self.settle_pending_send(SendEvidenceKind::Taken, "");
            if (is_compact_cmd || was_compacting) && !compact_reported {
                if let Some(res) = non_empty(record.get("result")) {
                    if res.starts_with("Error:") || res.starts_with("error:") {
                        self.add_error(strip_error_prefix(res));
                    } else {
                        self.add_system(res);
                    }
                } else {
                    self.add_system("Context compacted.");
                }
            }
        }
        let raw_usage = record.get("usage").or_else(|| record.pointer("/message/usage"));
        // `result.usage` sums every API request of the turn; keep the last per-request context reading
        // and only fall back to the totals when no per-request usage arrived at all.
        if self.usage.is_none() {
            if let Some(usage) = raw_usage {
                self.apply_claude_usage(record, usage);
            }
        } else if let Some(usage) = raw_usage {
            let hint = self.model.as_deref();
            let window = self.claude_explicit_window(record, usage, hint);
            if let (Some(w), Some(u)) = (window, self.usage.as_mut()) {
                u.window = w as f64;
                u.percent = ((u.context / (w as f64).max(1.0)) * 100.0).round().min(100.0);
            }
        }
        let produced = raw_usage
            .and_then(|u| u.get("output_tokens").or_else(|| u.get("output")).or_else(|| u.get("outputTokens")).and_then(Value::as_f64))
            .unwrap_or(0.0);
        let api_ms = record.get("duration_api_ms").and_then(Value::as_f64).filter(|ms| *ms > 0.0);
        let fallback = api_ms.or_else(|| record.get("duration_ms").and_then(Value::as_f64).filter(|ms| *ms >= 250.0));
        self.bank_speed_window();
        let gen_ms = std::mem::take(&mut self.speed_banked_ms);
        let elapsed = (gen_ms > 100.0).then_some(gen_ms).or(fallback);
        if produced > 0.0 {
            if let Some(ms) = elapsed.filter(|m| *m > 0.0) {
                self.apply_tps(produced / (ms / 1000.0));
            }
        } else {
            self.speed_clock_reset();
        }
        if failed {
            self.hold_queue_on_failure(QUEUE_HOLD_NOTICE);
            return Vec::new();
        }
        self.drain_after_turn()
    }

    fn on_claude_approval(&mut self, approval: WireApproval) -> Vec<Effect> {
        let id = approval.request_id.as_str().unwrap_or("");
        if id.is_empty() {
            return Vec::new();
        }
        match approval.kind {
            WireApprovalKind::ToolUse => {
                let tool = approval
                    .tool_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("tool")
                    .to_string();
                let input = approval.payload;
                if tool != "AskUserQuestion" && self.claude_allow_always.contains(&tool) {
                    return vec![Effect::SendLine(json!({
                        "type": "control_response",
                        "response": {
                            "subtype": "success",
                            "request_id": id,
                            "response": { "behavior": "allow", "updatedInput": input }
                        }
                    }).to_string())];
                }
                if tool == "AskUserQuestion" {
                    let questions = parse_claude_questions(&input);
                    if !questions.is_empty() {
                        let title = question_title_for(&questions[0], 0, questions.len());
                        let prompt = question_prompt_for(&questions[0], title.clone());
                        self.approval = Some(PendingApproval {
                            kind: ApprovalKind::ClaudeQuestion {
                                request_id: id.to_string(),
                                input,
                                questions,
                                index: 0,
                                answers: serde_json::Map::new(),
                            },
                            prompt,
                            title,
                        });
                        self.status = "Waiting for approval".to_string();
                        return Vec::new();
                    }
                }
                let (title, labels): (String, &[&str]) = if tool == "AskUserQuestion" {
                    ("Claude has a question".into(), &["Allow", "Deny"])
                } else {
                    (format!("Allow {tool}?"), &["Allow once", "Allow always", "Deny"])
                };
                let heading = if tool == "AskUserQuestion" { title.clone() } else { "Permission required".into() };
                self.approval = Some(PendingApproval {
                    kind: ApprovalKind::ClaudePermission { request_id: id.to_string(), tool, input },
                    prompt: prompt_options(heading, labels, TuiPermissionMode::Digit),
                    title,
                });
                self.status = "Waiting for approval".to_string();
                Vec::new()
            }
            WireApprovalKind::Other(subtype) => vec![Effect::SendLine(json!({
                "type": "control_response",
                "response": {
                    "subtype": "error",
                    "request_id": id,
                    "error": format!("The GPUI chat does not support control request: {subtype}")
                }
            }).to_string())],
            _ => Vec::new(),
        }
    }

    // ------------------------------------------------ Codex UI-only extensions

    fn apply_codex_user_message(&mut self, record: &Value, is_started: bool) {
        let Some(item) = record.pointer("/params/item") else {
            return;
        };
        let id = str_at(item, "/id");
        if is_started && id.is_empty() {
            return;
        }
        if !id.is_empty() && !self.seen_codex_user_items.insert(id.to_string()) {
            return;
        }
        let (text, images) = codex_user_message_parts(item);
        if text.trim().is_empty() && images.is_empty() {
            return;
        }
        if let Some(pos) = self.pending_codex_steers.iter().position(|s| {
            (s.text == text || s.text.trim() == text.trim()) && s.images == images
        }) {
            self.pending_codex_steers.remove(pos);
            self.finish_streaming(MessageStatus::Complete);
            self.finish_reasoning(MessageStatus::Complete);
            self.push_steer_user_message(&text, &images);
            return;
        }
        if self.consume_echoed_user(&text, &images, false) {
            return;
        }
        let is_steer = self.busy && self.live_turn_started_ms.is_some();
        self.finish_streaming(MessageStatus::Complete);
        self.finish_reasoning(MessageStatus::Complete);
        if is_steer {
            self.push_steer_user_message(&text, &images);
        } else {
            self.push_user_message(&text, &images);
        }
    }

    fn has_codex_assistant_item(&self, id: Option<&str>) -> bool {
        match id.filter(|v| !v.is_empty()) {
            Some(id) => self.messages.iter().rev().any(|m| m.role == Role::Assistant && m.id.as_deref() == Some(id)),
            None => self.messages.last().is_some_and(|m| m.role == Role::Assistant && m.status == MessageStatus::Streaming),
        }
    }

    fn flush_accepted_codex_steers(&mut self) {
        let mut remaining = std::collections::VecDeque::new();
        while let Some(steer) = self.pending_codex_steers.pop_front() {
            if steer.accepted {
                self.finish_streaming(MessageStatus::Complete);
                self.finish_reasoning(MessageStatus::Complete);
                self.echo_steer_user_tracked(&steer.text, &steer.images);
            } else {
                remaining.push_back(steer);
            }
        }
        self.pending_codex_steers = remaining;
    }

    fn push_codex_reasoning_delta(&mut self, item_id: &str, block: u64, delta: &str) {
        let key = format!("{item_id}:reasoning:{block}");
        self.streamed_reasoning.insert(key.clone());
        self.push_reasoning_key(&key, delta);
    }

    fn finish_codex_text_item(&mut self, id: &str, text: &str) {
        self.settle_pending_send(SendEvidenceKind::Taken, "");
        let model = self.current_row_model();
        if !text.is_empty() {
            let target = (!id.is_empty())
                .then(|| self.messages.iter().rposition(|m| m.role == Role::Assistant && m.id.as_deref() == Some(id)))
                .flatten()
                .or_else(|| self.messages.iter().rposition(|m| m.role == Role::Assistant && m.status == MessageStatus::Streaming));
            if target.is_none() {
                self.flush_accepted_codex_steers();
            }
            if let Some(idx) = target {
                let row = &mut self.messages[idx];
                row.text = text.to_string();
                row.status = MessageStatus::Complete;
                if model.is_some() { row.model = model.clone(); }
                if row.id.is_none() && !id.is_empty() {
                    row.id = Some(id.to_string());
                }
            } else {
                let mut row = ChatMessage::new(Role::Assistant, text).with_status(MessageStatus::Complete).with_timestamp_ms(Self::now_ms_u64() as i64);
                row.model = model;
                if !id.is_empty() {
                    row = row.with_id(id);
                }
                self.messages.push(row);
            }
        }
        self.finish_streaming(MessageStatus::Complete);
    }

    fn finish_codex_reasoning_item(&mut self, id: &str, item: &Value) {
        for (offset, field) in [(0u64, "summary"), (1000u64, "content")] {
            if let Some(items) = item.get(field).and_then(Value::as_array) {
                for (i, block) in items.iter().enumerate() {
                    if let Some(text) = block.as_str().filter(|s| !s.is_empty()) {
                        let key = format!("{id}:reasoning:{}", offset + i as u64);
                        let streamed = self.streamed_reasoning.remove(&key);
                        let exists = self.messages.iter().any(|m| m.role == Role::Reasoning && m.id.as_deref() == Some(key.as_str()));
                        if streamed || exists {
                            self.finish_reasoning_key(&key, text);
                        } else {
                            self.push_reasoning_block(&key, text);
                        }
                    }
                }
            }
        }
    }

    fn finish_codex_tool_item(&mut self, id: &str, item: &Value) {
        let Some(tool) = codex_tool_of(item) else {
            return;
        };
        let name = if !id.is_empty() {
            self.tool_names.remove(id).unwrap_or(tool.name)
        } else {
            tool.name
        };
        let args = Value::Object(tool.args);
        let end = codex_tool_end_of(item, "");
        let output = extract_text(Some(&end.result));
        self.finish_tool(
            (!id.is_empty()).then_some(id),
            &name,
            Some(&args),
            Some(&end.result),
            output,
            end.is_error,
        );
    }

    fn apply_codex_usage(&mut self, record: &Value, wire_usage: Option<&WireUsage>) {
        let Some(tu) = record.pointer("/params/tokenUsage") else {
            return;
        };
        let window = self.resolve_context_window(explicit_context_window(tu)) as f64;
        let last = tu.get("last").or_else(|| tu.get("total")).unwrap_or(tu);
        let total_override = last.get("totalTokens").or_else(|| last.get("total_tokens")).and_then(Value::as_f64);
        let (normalized, output, total) = if let Some(u) = wire_usage {
            let norm = wire_usage_json(u, total_override);
            let total = norm.get("totalTokens").and_then(Value::as_f64).unwrap_or(0.0);
            (norm, u.output_tokens as f64, total)
        } else {
            let g = |a: &str, b: &str| last.get(a).or_else(|| last.get(b)).and_then(Value::as_f64).unwrap_or(0.0);
            let (input, output, cached, cache_write) = (
                g("inputTokens", "input_tokens"), g("outputTokens", "output_tokens"),
                g("cachedInputTokens", "cached_input_tokens"), g("cacheWriteInputTokens", "cache_write_input_tokens"),
            );
            let total = total_override.unwrap_or(input + output);
            (json!({ "input": (input - cached - cache_write).max(0.0), "output": output, "cacheRead": cached, "cacheWrite": cache_write, "totalTokens": total }), output, total)
        };
        if total > 0.0 {
            if let Some(mut parsed) = prompt_usage(&normalized, window) {
                parsed.estimated = Some(false);
                self.set_usage(parsed);
                if self.compacting {
                    self.codex_compaction_usage_updated = true;
                }
            }
            let reasoning = last.get("reasoningOutputTokens").or_else(|| last.get("reasoning_output_tokens")).and_then(Value::as_f64).unwrap_or(0.0);
            self.speed_apply_live((output - reasoning).max(0.0));
        }
    }

    fn clear_matching_codex_approval(&mut self, id: Option<&Value>) {
        let matches = self.approval.as_ref().is_some_and(|pending| match &pending.kind {
            ApprovalKind::CodexServer { rpc_id, .. } | ApprovalKind::CodexUserInput { rpc_id, .. } => {
                id.is_some_and(|r| {
                    r == rpc_id
                        || r.as_str().zip(rpc_id.as_str()).is_some_and(|(a, b)| a == b)
                        || r.to_string().trim_matches('"') == rpc_id.to_string().trim_matches('"')
                })
            }
            _ => false,
        });
        if matches {
            self.approval = None;
            if self.status == "Waiting for approval" {
                self.status = if self.busy { "Working…" } else { "Idle" }.to_string();
            }
        }
    }

    fn on_codex_approval(&mut self, approval: WireApproval) -> Vec<Effect> {
        let (rpc_id, params, method) = (approval.request_id, approval.payload, approval.tool_name.unwrap_or_default());
        if matches!(approval.kind, WireApprovalKind::UserInput) {
            let questions = parse_codex_questions(&params);
            if !questions.is_empty() {
                let title = question_title_for(&questions[0], 0, questions.len());
                let prompt = question_prompt_for(&questions[0], title.clone());
                self.approval = Some(PendingApproval {
                    kind: ApprovalKind::CodexUserInput { rpc_id, questions, index: 0, answers: serde_json::Map::new() },
                    prompt,
                    title,
                });
                self.status = "Waiting for approval".to_string();
                return Vec::new();
            }
        }
        let (title, labels): (String, &[&str]) = match approval.kind {
            WireApprovalKind::CommandExecution => ("Allow Bash?".into(), &["Allow", "Always allow", "Deny"]),
            WireApprovalKind::FileChange => ("Allow Edit?".into(), &["Allow", "Always allow", "Deny"]),
            WireApprovalKind::Permissions => ("Allow more access?".into(), &["Allow", "Always allow", "Deny"]),
            WireApprovalKind::McpElicitation => {
                let server = params.get("serverName").and_then(Value::as_str).unwrap_or("MCP server");
                (format!("Allow {server}?"), &["Approve", "Always approve", "Decline"])
            }
            WireApprovalKind::UserInput => ("Codex has a question".into(), &["Accept", "Decline"]),
            _ => {
                return vec![Effect::SendLine(json!({
                    "jsonrpc": "2.0",
                    "id": rpc_id,
                    "error": { "code": -32601, "message": format!("MultiTerminals cannot answer {method}") }
                }).to_string())];
            }
        };
        let heading = if method == "item/tool/requestUserInput" { title.clone() } else { "Permission required".into() };
        self.approval = Some(PendingApproval {
            kind: ApprovalKind::CodexServer { rpc_id, method, params },
            prompt: prompt_options(heading, labels, TuiPermissionMode::Arrow),
            title,
        });
        self.status = "Waiting for approval".to_string();
        Vec::new()
    }

    fn apply_codex_ui_extension(&mut self, record: &Value, method: &str) -> Vec<Effect> {
        match method {
            "item/reasoning/textDelta" => {
                if let Some(delta) = record.pointer("/params/delta").and_then(Value::as_str) {
                    self.speed_clock_delta();
                    let block = record.pointer("/params/contentIndex").and_then(Value::as_u64).unwrap_or(0) + 1000;
                    self.push_codex_reasoning_delta(str_at(record, "/params/itemId"), block, delta);
                }
            }
            "item/commandExecution/outputDelta" | "item/fileChange/outputDelta" => {
                if let Some(delta) = record.pointer("/params/delta").and_then(Value::as_str) {
                    if let Some(index) = self.find_tool_index(str_at(record, "/params/itemId")) {
                        let msg = &mut self.messages[index];
                        if let Some(tool) = msg.tool.as_mut() {
                            if tool.output.len() < MAX_TOOL_OUTPUT_BYTES {
                                tool.output.push_str(delta);
                                if tool.output.len() > MAX_TOOL_OUTPUT_BYTES {
                                    tool.output = cap_tool_output(&tool.output);
                                }
                            }
                            msg.text = format!("Tool: {}", truncate(&tool.output, 400));
                        }
                    }
                }
            }
            "item/mcpToolCall/progress" => {
                let (item_id, msg) = (str_at(record, "/params/itemId"), str_at(record, "/params/message"));
                if !item_id.is_empty() && !msg.is_empty() {
                    let name = self.tool_names.get(item_id).cloned().unwrap_or_default();
                    self.update_tool_partial(item_id, &name, msg);
                }
            }
            "item/fileChange/patchUpdated" => {
                let item_id = str_at(record, "/params/itemId");
                let diff = record.pointer("/params/changes").map(codex_diff).unwrap_or_default();
                if !item_id.is_empty() && !diff.is_empty() {
                    if let Some(index) = self.find_tool_index(item_id) {
                        if let Some(tool) = self.messages[index].tool.as_mut() {
                            tool.diff = diff;
                        }
                    }
                }
            }
            "turn/plan/updated" => {
                if let Some(plan) = record.pointer("/params/plan").and_then(Value::as_array) {
                    if let Some(snapshot) = codex_plan_snapshot(plan) {
                        self.task_dock.observe(snapshot);
                    }
                }
            }
            "thread/name/updated" if self.title_auto != Some(false) => {
                if let Some(name) = non_empty(record.pointer("/params/threadName")) {
                    self.title = name.to_string();
                    self.title_auto = Some(true);
                }
            }
            "thread/settings/updated" => {
                if let Some(s) = record.pointer("/params/threadSettings") {
                    if let Some(model) = non_empty(s.get("model")) {
                        self.model = Some(model.to_string());
                        self.refresh_effort_levels();
                    }
                    if let Some(eff) = s.get("effort") {
                        if eff.is_null() {
                            self.effort = None;
                        } else if let Some(effort) = non_empty(Some(eff)) {
                            self.effort = Some(effort.to_string());
                        }
                    }
                }
            }
            "model/rerouted" => {
                if let Some(to) = non_empty(record.pointer("/params/toModel")) {
                    let from = str_at(record, "/params/fromModel");
                    let reason = non_empty(record.pointer("/params/reason")).unwrap_or("");
                    self.model = Some(to.to_string());
                    self.refresh_effort_levels();
                    let notice = if reason.is_empty() {
                        format!("Codex switched from {from} to {to}")
                    } else {
                        format!("Codex switched from {from} to {to}: {reason}")
                    };
                    self.add_system(notice);
                }
            }
            "warning" => {
                if let Some(msg) = non_empty(record.pointer("/params/message")) {
                    self.add_system(msg);
                }
            }
            "configWarning" => {
                if let Some(summary) = non_empty(record.pointer("/params/summary")) {
                    let details = non_empty(record.pointer("/params/details")).unwrap_or("");
                    if details.is_empty() {
                        self.add_system(summary);
                    } else {
                        self.add_system(format!("{summary}: {details}"));
                    }
                }
            }
            "skills/changed" => {
                let id = self.next_codex_request("skills/list");
                return vec![Effect::SendLine(codex_request_line(id, "skills/list", json!({"cwds": [self.cwd]})))];
            }
            "enteredReviewMode" => self.add_system("Entered review mode."),
            "exitedReviewMode" => self.add_system("Exited review mode."),
            "thread/compacted" => {
                self.compacting = false;
                if !self.compact_reported {
                    self.compact_reported = true;
                    self.mark_codex_compacted_usage(record.get("params"));
                    self.add_system("Context compacted.");
                }
                if self.current_codex_turn_id.is_none() {
                    return self.flush_pending_codex_turn();
                }
            }
            "mcpServer/status/updated" => {
                self.apply_codex_mcp_status(record.get("params").unwrap_or(&Value::Null));
            }
            _ => {}
        }
        Vec::new()
    }
}
