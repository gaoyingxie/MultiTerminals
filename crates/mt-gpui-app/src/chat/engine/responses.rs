//! Claude control-channel responses, Pi RPC responses, and Codex app-server responses.

use serde_json::{json, Value};

use mt_gpui_chat::model::capabilities::{
    apply_codex_mcp_status_update, merge_mcp_servers, parse_claude_mcp_servers,
    parse_codex_mcp_servers, skills_from_commands, ChatSkillInfo,
};
use mt_gpui_chat::model::codex::{codex_commands, codex_history_records, codex_models_from_response, codex_skills};
use mt_gpui_chat::model::context::{compact_tokens, explicit_context_window};
use mt_gpui_chat::model::delivery::pi_disposition_evidence;
use mt_gpui_chat::model::fork::{codex_fork_thread_id, ForkTarget};
use mt_gpui_chat::model::mcp_panel::{degraded_mcp_servers, McpSourceKind};
use mt_gpui_chat::model::persist::records_to_messages;
use mt_gpui_chat::model::protocol::{
    claude_get_settings_request, codex_thread_resume_params, codex_thread_rollback_params,
    codex_thread_start_params, codex_thread_unsubscribe_params, parse_control_response,
    parse_rewind_files_result, pi_get_available_thinking_levels_line, pi_get_session_stats_line,
    pi_get_state_line, ControlPurpose, ControlResponse, RewindFilesResult,
};
use mt_gpui_chat::model::rpc::{usage_from, ForkMessage};
use mt_gpui_chat::model::types::{ChatCommand, ChatPermission, ModelChoice};
use mt_gpui_chat::view::state::Role;

use super::helpers::truncate;
use super::protocol::{non_empty, pi_queue_texts};
use super::{ChatSessionState, Effect, QueueEntry, MCP_STATUS_REQUEST_ID};

const REWOUND_NOTICE: &str =
    "Rewound to before this message; everything after it was removed from the current session.";

pub(super) fn json_token_count(v: Option<&Value>) -> u64 {
    v.and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_f64().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f.round() as u64))
    })
    .unwrap_or(0)
}
impl ChatSessionState {
    pub fn apply_control_response(&mut self, record: &Value) -> Vec<Effect> {
        let Some(resp) = parse_control_response(record) else { return Vec::new(); };
        if resp.request_id == "initialize" {
            if resp.success { self.apply_claude_initialize(&resp.data); }
            return Vec::new();
        }
        if resp.request_id == MCP_STATUS_REQUEST_ID {
            let err = resp.error.clone().unwrap_or_else(|| "MCP status request failed".into());
            return self.finish_mcp_status(&resp, &err);
        }
        let purpose = self.controls.resolve(&resp.request_id).map(|p| p.purpose)
            .unwrap_or_else(|| ControlPurpose::Other(resp.request_id.clone()));
        let err = resp.error.clone().unwrap_or_else(|| "the switch request was denied".into());
        match purpose {
            ControlPurpose::McpStatus => self.finish_mcp_status(&resp, &err),
            ControlPurpose::McpReconnect { .. } | ControlPurpose::McpToggle { .. } => {
                self.mcp_panel.finish_action((!resp.success).then_some(err.as_str()));
                if !resp.success { self.add_system(format!("MCP request failed: {err}")); return Vec::new(); }
                self.mcp_panel_live_refresh()
            }
            ControlPurpose::McpAuthenticate(server) => {
                if !resp.success {
                    self.mcp_panel.finish_action(Some(err.as_str()));
                    self.add_system(format!("MCP sign-in failed: {err}"));
                    return Vec::new();
                }
                if self.mcp_panel.finish_sign_in(&server, &resp.data).is_some() {
                    if let Some(url) = self.mcp_panel.sign_in.as_ref().map(|s| s.url.clone()) { self.pending_open_url = Some(url); }
                }
                self.mcp_panel_live_refresh()
            }
            ControlPurpose::SetModel(_) => {
                if resp.success {
                    if let Some(m) = non_empty(resp.data.get("model")) { self.model = Some(m.into()); }
                    self.pending_model_revert = None;
                } else {
                    if let Some(prev) = self.pending_model_revert.take() { self.model = prev; }
                    self.add_system(format!("Switching model failed: {err}"));
                }
                Vec::new()
            }
            ControlPurpose::SetPermissionMode(_) => {
                if resp.success { self.pending_permission_revert = None; }
                else {
                    if let Some(prev) = self.pending_permission_revert.take() { self.permission = prev; }
                    self.add_system(format!("Switching permission failed: {err}"));
                }
                Vec::new()
            }
            ControlPurpose::SetEffort(_) => {
                if resp.success {
                    self.pending_effort_revert = None;
                    self.pending_effort_extra_args_revert = None;
                    vec![self.send_claude_control(claude_get_settings_request)]
                } else {
                    if let Some(prev) = self.pending_effort_revert.take() { self.effort = prev; }
                    if let Some(prev) = self.pending_effort_extra_args_revert.take() { self.extra_args = prev; }
                    self.add_system(format!("Switching reasoning effort failed: {err}"));
                    Vec::new()
                }
            }
            ControlPurpose::GetSettings => {
                if resp.success {
                    if let Some(e) = non_empty(resp.data.pointer("/applied/effort").or_else(|| resp.data.get("effort"))) {
                        self.effort = Some(e.into());
                    }
                }
                Vec::new()
            }
            ControlPurpose::RewindFiles { dry_run, .. } => {
                self.last_rewind_files_probe = dry_run;
                self.last_rewind_files_failed = !resp.success;
                self.last_rewind_files = Some(if resp.success {
                    parse_rewind_files_result(&resp.data)
                } else {
                    RewindFilesResult { can_rewind: false, files_changed: 0, error: Some(err) }
                });
                Vec::new()
            }
            ControlPurpose::GenerateTitle => {
                if resp.success {
                    if let Some(t) = resp.data.get("title").and_then(Value::as_str) { self.apply_agent_title(t); }
                }
                Vec::new()
            }
            ControlPurpose::Other(_) => Vec::new(),
        }
    }

    fn finish_mcp_status(&mut self, resp: &ControlResponse, err: &str) -> Vec<Effect> {
        if resp.success {
            if self.mcp_panel.open {
                let cycle = self.mcp_panel.cycle;
                let _ = self.mcp_panel.apply_live_list(cycle, &resp.data);
                self.mcp_panel.loading = false;
                self.mcp_note = self.mcp_panel.note.clone();
                self.mirror_mcp_rows();
            } else {
                let rows: Vec<String> = resp.data.get("mcpServers").unwrap_or(&resp.data).as_array().map(|list| {
                    list.iter().filter_map(|r| {
                        let name = r.get("name").and_then(Value::as_str)?;
                        let status = r.get("status").and_then(Value::as_str).unwrap_or("unknown");
                        let tools = r.get("tools").and_then(Value::as_array).map_or(0, Vec::len);
                        Some(format!("{name}: {status} ({tools} tools)"))
                    }).collect()
                }).unwrap_or_default();
                if rows.is_empty() { self.mcp_note = "MCP status answered with no servers.".into(); self.mcp_rows.clear(); }
                else { self.mcp_rows = rows; self.mcp_note = "Live status from this Claude session.".into(); }
            }
        } else if self.mcp_panel.open {
            let cycle = self.mcp_panel.cycle;
            if self.mcp_panel.fail_live_read(cycle, err) {
                let servers = degraded_mcp_servers(&self.capabilities.mcp_servers, true);
                self.mcp_panel.apply_fallback(cycle, servers);
                self.mirror_mcp_rows();
            }
            self.mcp_note = self.mcp_panel.note.clone();
        } else {
            self.mcp_note = format!("MCP status not available: {err}");
            self.mcp_rows.clear();
        }
        Vec::new()
    }

    pub fn apply_claude_initialize(&mut self, data: &Value) {
        if let Some(commands) = data.get("commands").and_then(Value::as_array) { self.set_claude_commands(commands, &[]); }
        if let Some(models) = data.get("models").and_then(Value::as_array) {
            let choices: Vec<ModelChoice> = models.iter().filter_map(|m| {
                let o = m.as_object()?;
                let id = o.get("value").or_else(|| o.get("id")).and_then(Value::as_str).unwrap_or("");
                let name = o.get("displayName").or_else(|| o.get("name")).and_then(Value::as_str).unwrap_or(id);
                (!id.is_empty() || !name.is_empty()).then(|| ModelChoice {
                    provider: "claude".into(), id: id.into(),
                    name: if name.is_empty() { id } else { name }.into(),
                    context_window: explicit_context_window(m), effort_levels: None,
                })
            }).collect();
            if !choices.is_empty() { self.set_models(choices); }
        }
    }

    fn set_claude_commands(&mut self, commands: &[Value], skill_names: &[String]) {
        let skills: std::collections::HashSet<&str> = skill_names.iter().map(String::as_str).collect();
        self.reported_commands = commands.iter().filter_map(|c| {
            if let Some(name) = c.as_str().map(|s| s.trim().trim_start_matches('/')).filter(|s| !s.is_empty()) {
                return Some(ChatCommand {
                    name: name.into(), description: String::new(),
                    source: if skills.contains(name) { "skill" } else { "command" }.into(), argument_hint: None,
                });
            }
            let o = c.as_object()?;
            let name = o.get("name").or_else(|| o.get("command")).and_then(Value::as_str).unwrap_or("").trim().trim_start_matches('/');
            if name.is_empty() { return None; }
            let source = if skills.contains(name) { "skill" } else { o.get("source").and_then(Value::as_str).unwrap_or("command") };
            Some(ChatCommand {
                name: name.into(),
                description: o.get("description").and_then(Value::as_str).unwrap_or("").into(),
                source: source.into(),
                argument_hint: o.get("argumentHint").or_else(|| o.get("argument_hint")).and_then(Value::as_str).map(str::to_string),
            })
        }).collect();
        self.capabilities.skills = skills_from_commands(self.agent.command(), &self.reported_commands);
    }

    pub fn apply_claude_system(&mut self, record: &Value) {
        match record.get("subtype").and_then(Value::as_str).unwrap_or("") {
            "init" => {
                if !self.compacting { self.status = "Connected".into(); }
                if let Some(id) = non_empty(record.get("session_id")) { self.conversation_id = Some(id.into()); }
                if self.model.is_none() {
                    if let Some(m) = non_empty(record.get("model")) { self.model = Some(m.into()); self.provider = Some("claude".into()); }
                }
                if let Some(mcp) = record.get("mcp_servers") { self.capabilities.mcp_servers = parse_claude_mcp_servers(mcp); }
                let skills: Vec<String> = record.get("skills").and_then(Value::as_array)
                    .map(|l| l.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
                if let Some(cmds) = record.get("slash_commands").or_else(|| record.get("commands")).and_then(Value::as_array) {
                    if self.reported_commands.is_empty() || !cmds.is_empty() { self.set_claude_commands(cmds, &skills); }
                } else if !skills.is_empty() {
                    self.capabilities.skills = skills.into_iter().map(|name| ChatSkillInfo { name, description: None, scope: None }).collect();
                }
            }
            "commands_changed" => {
                let cmds = record.get("commands").or_else(|| record.get("slash_commands")).and_then(Value::as_array).cloned().unwrap_or_default();
                let skills: Vec<String> = record.get("skills").and_then(Value::as_array)
                    .map(|l| l.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
                self.set_claude_commands(&cmds, &skills);
            }
            "session_title_changed" => if let Some(t) = record.get("title").and_then(Value::as_str) { self.apply_agent_title(t); },
            "status" => {
                if let Some(mode) = non_empty(record.get("permissionMode")).and_then(ChatPermission::parse) {
                    self.permission = mode;
                }
                match record.get("status").and_then(Value::as_str) {
                    Some("requesting") => self.busy = true,
                    Some("compacting") => {
                        self.busy = true;
                        self.status = "Compacting…".into();
                        if !self.compacting {
                            self.compacting = true;
                            self.compact_reported = false;
                            self.add_system("Compacting conversation…");
                        }
                    }
                    _ => {}
                }
                if record.get("compact_result").and_then(Value::as_str) == Some("failed") {
                    self.compacting = false;
                    self.compact_reported = true;
                    let reason = non_empty(record.get("compact_error")).unwrap_or("unknown reason");
                    self.add_error(format!("Compacting conversation failed: {reason}"));
                }
            }
            "compact_boundary" => {
                self.compacting = false;
                self.compact_reported = true;
                let meta = record.get("compact_metadata").unwrap_or(&Value::Null);
                let trigger = if meta.get("trigger").and_then(Value::as_str) == Some("auto") { "auto" } else { "manual" };
                let pre = json_token_count(meta.get("pre_tokens"));
                let post = json_token_count(meta.get("post_tokens"));
                if post > 0 { self.apply_compacted_tokens(post); }
                let notice = if pre > 0 && post > 0 {
                    format!("Context compacted ({trigger}): {} → {} tokens.", compact_tokens(pre), compact_tokens(post))
                } else if post > 0 {
                    format!("Context compacted ({trigger}): {} tokens.", compact_tokens(post))
                } else {
                    format!("Context compacted ({trigger}).")
                };
                self.add_system(notice);
            }
            "session_state_changed" => match record.get("state").and_then(Value::as_str).unwrap_or("") {
                "running" | "requires_action" => self.busy = true,
                "idle" => if !self.compacting { self.busy = false; },
                _ => {}
            },
            "turn_duration" => {
                let ms = record.get("duration_ms").or_else(|| record.get("durationMs")).and_then(Value::as_f64);
                if let Some(ms) = ms { self.note_turn_duration(ms); }
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------- Pi answers

    fn pi_refresh_state_and_stats(&mut self) -> Vec<Effect> {
        let (id1, id2) = (self.next_pi_id(), self.next_pi_id());
        vec![Effect::SendLine(pi_get_state_line(&id1)), Effect::SendLine(pi_get_session_stats_line(&id2))]
    }

    fn pi_apply_rewind_reset(&mut self, composer_text: String, replay: bool) -> Vec<Effect> {
        self.reset_conversation_state();
        if replay { self.pending_history_replay = true; }
        self.set_pending_composer(composer_text);
        self.add_system(REWOUND_NOTICE);
        self.pi_refresh_state_and_stats()
    }

    pub fn apply_pi_response(&mut self, record: &Value) -> Vec<Effect> {
        let command = record.get("command").and_then(Value::as_str).unwrap_or("");
        let success = record.get("success").and_then(Value::as_bool) != Some(false);
        let data = record.get("data").unwrap_or(record);
        let is_steer = command == "prompt"
            && record
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| self.pi_steer_request_ids.remove(id));
        if !success {
            let error = record.get("error").and_then(Value::as_str).unwrap_or("command failed");
            if command == "prompt" {
                let fact = self.note_pi_prompt_failure(error);
                if !is_steer {
                    self.echoed_users.pop_back();
                    self.refuse_pending_send(error);
                    self.note_busy(false);
                    if fact.never_reached_agent && self.messages.last().is_some_and(|m| m.role == Role::User) { self.messages.pop(); }
                }
                if fact.notice.is_empty() { self.add_system(format!("Request failed: {error}")); }
                return Vec::new();
            }
            match command {
                "get_commands" | "get_available_models" | "get_available_thinking_levels" | "get_session_stats" | "get_state" | "clear_queue" => {}
                "set_model" => self.add_system(format!("Switching model failed: {error}")),
                "set_thinking_level" => self.add_system(format!("Switching thinking effort failed: {error}")),
                "compact" => {
                    self.compacting = false;
                    self.pi_manual_compacting = false;
                    self.note_busy(false);
                    if !std::mem::take(&mut self.compact_reported) {
                        self.add_error(format!("Compacting conversation failed: {error}"));
                    }
                }
                _ => {
                    if command == "switch_session" { self.pending_pi_resume = None; }
                    self.add_system(format!("Request failed: {error}"));
                }
            }
            return Vec::new();
        }
        match command {
            "prompt" => {
                let disp = data.get("disposition").or_else(|| record.get("disposition")).and_then(Value::as_str).unwrap_or("started");
                if !is_steer {
                    if let Some(kind) = pi_disposition_evidence(disp) { self.settle_pending_send(kind, ""); }
                    if disp == "queued" {
                        if let Some(last) = self.echoed_users.back_mut() { last.queued = true; }
                    } else if disp == "handled" {
                        self.echoed_users.pop_back();
                        self.note_busy(false);
                    }
                }
                Vec::new()
            }
            "get_session_stats" => {
                let explicit = explicit_context_window(data);
                if let Some(mut parsed) = usage_from(data) {
                    // Session stats carry cumulative tokens; keep the latest-turn cache hit
                    // aligned with context usage and output speed once a live turn produced one.
                    if let Some(prev) = self.usage.as_ref().and_then(|u| u.cache_hit_rate) {
                        parsed.cache_hit_rate = Some(prev);
                    }
                    if explicit.is_none() {
                        let resolved = self.resolve_context_window(None) as f64;
                        if (resolved - parsed.window).abs() >= 1.0 {
                            parsed.window = resolved;
                            parsed.percent = ((parsed.context / resolved.max(1.0)) * 100.0).round().min(100.0);
                        }
                    }
                    self.set_usage(parsed);
                } else if let Some(u) = data.get("contextUsage").or_else(|| data.get("usage")) {
                    self.observe_usage_with_window(u, explicit, None);
                }
                Vec::new()
            }
            "get_commands" => {
                self.reported_commands = data.get("commands").and_then(Value::as_array).map(|list| {
                    list.iter().filter_map(|item| {
                        let o = item.as_object()?;
                        let name = o.get("name").and_then(Value::as_str).unwrap_or("").trim().trim_start_matches('/');
                        (!name.is_empty()).then(|| ChatCommand {
                            name: name.into(),
                            description: o.get("description").and_then(Value::as_str).unwrap_or("").into(),
                            source: o.get("source").and_then(Value::as_str).unwrap_or("").into(),
                            argument_hint: o.get("argumentHint").and_then(Value::as_str).map(str::to_string),
                        })
                    }).collect()
                }).unwrap_or_default();
                self.capabilities.skills = skills_from_commands(self.agent.command(), &self.reported_commands);
                Vec::new()
            }
            "get_available_thinking_levels" => {
                let levels: Vec<String> = data.get("levels").and_then(Value::as_array)
                    .map(|l| l.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string).collect())
                    .unwrap_or_default();
                if !levels.is_empty() { self.thinking_levels = levels; }
                Vec::new()
            }
            "get_available_models" => {
                let models: Vec<ModelChoice> = data
                    .get("models")
                    .and_then(Value::as_array)
                    .map(|raw| {
                        mt_core::chat_process::parse_pi_models(raw)
                            .into_iter()
                            .map(|m| ModelChoice {
                                provider: m.provider,
                                id: m.id,
                                name: m.name,
                                context_window: m.context_window,
                                effort_levels: None,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !models.is_empty() {
                    self.set_models(models);
                }
                Vec::new()
            }
            "get_state" => {
                if let Some(m) = data.get("model") {
                    if let Some(id) = non_empty(m.get("id")) { self.model = Some(id.into()); }
                    if let Some(p) = m.get("provider").and_then(Value::as_str) { self.provider = (!p.is_empty()).then(|| p.into()); }
                }
                if let Some(l) = non_empty(data.get("thinkingLevel")) { self.thinking_level = Some(l.into()); }
                if let Some(id) = non_empty(data.get("sessionId")) { self.conversation_id = Some(id.into()); }
                if let Some(name) = non_empty(data.get("sessionName")) { self.apply_agent_title(name); }
                self.pi_ready = true;
                if data.get("isStreaming").and_then(Value::as_bool) == Some(true) { self.busy = true; }
                Vec::new()
            }
            "set_model" => {
                if let Some(id) = non_empty(data.get("id")) { self.model = Some(id.into()); }
                if let Some(p) = data.get("provider").and_then(Value::as_str) { self.provider = (!p.is_empty()).then(|| p.into()); }
                let req_id = self.next_pi_id();
                vec![Effect::SendLine(pi_get_available_thinking_levels_line(&req_id))]
            }
            "set_thinking_level" => {
                if let Some(l) = non_empty(data.get("level").or_else(|| record.get("level"))) {
                    self.thinking_level = Some(l.into());
                    self.effort = Some(l.into());
                }
                Vec::new()
            }
            "get_fork_messages" => {
                self.fork_messages = data.get("messages").and_then(Value::as_array).map(|list| {
                    list.iter().filter_map(|i| {
                        let o = i.as_object()?;
                        Some(ForkMessage { entry_id: non_empty(o.get("entryId"))?.into(), text: o.get("text").and_then(Value::as_str).unwrap_or("").into() })
                    }).collect()
                }).unwrap_or_default();
                Vec::new()
            }
            "clear_queue" => {
                let resp_id = record.get("id").and_then(Value::as_str);
                let matches_drain = resp_id.is_some() && self.pi_drain_clear_id.as_deref() == resp_id;
                if matches_drain { self.pi_drain_clear_id = None; }
                if !matches_drain || self.pi_queue_held || self.queue_paused { return Vec::new(); }
                let mut texts = pi_queue_texts(data);
                if texts.is_empty() { return Vec::new(); }
                let first = texts.remove(0);
                for text in texts {
                    self.queue.push(QueueEntry { id: format!("q-drain-{}", self.queue.len() + 1), text, images: Vec::new() });
                }
                self.sync_delivery_mirror();
                self.send(&first)
            }
            "fork" => {
                if data.get("cancelled").and_then(Value::as_bool) == Some(true) {
                    self.add_system("An extension cancelled the fork.");
                    return Vec::new();
                }
                if let Some(id) = non_empty(data.get("sessionId").or_else(|| data.get("session_id"))) { self.conversation_id = Some(id.into()); }
                let text = data.get("text").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| self.pending_fork_text.clone());
                self.pi_apply_rewind_reset(text, true)
            }
            "switch_session" => {
                if data.get("cancelled").and_then(Value::as_bool) == Some(true) {
                    let msg = if self.pending_pi_resume.take().is_some() { "Resume was cancelled." } else { "An extension cancelled the rewind." };
                    self.add_system(msg);
                    Vec::new()
                } else if let Some((id, path)) = self.pending_pi_resume.take() {
                    self.apply_resume_target(&id, Some(&path));
                    self.pi_refresh_state_and_stats()
                } else {
                    let text = self.pending_fork_text.clone();
                    self.pi_apply_rewind_reset(text, true)
                }
            }
            "new_session" => {
                if std::mem::take(&mut self.pi_new_session_is_rewind) {
                    let text = self.pending_fork_text.clone();
                    self.pi_apply_rewind_reset(text, false)
                } else {
                    self.reset_conversation_state();
                    self.pi_refresh_state_and_stats()
                }
            }
            "compact" => {
                self.compacting = false;
                self.pi_manual_compacting = false;
                self.note_busy(false);
                if !std::mem::take(&mut self.compact_reported) {
                    let before = json_token_count(data.get("tokensBefore"));
                    let after = json_token_count(data.get("estimatedTokensAfter"));
                    if after > 0 { self.apply_compacted_tokens(after); }
                    let summary = non_empty(data.get("summary")).unwrap_or("");
                    let range = if before > 0 && after > 0 {
                        format!(" ({} → {} tokens)", compact_tokens(before), compact_tokens(after))
                    } else { String::new() };
                    if summary.is_empty() {
                        self.add_system(format!("Context compacted{range}."));
                    } else {
                        self.add_system(format!("Context compacted{range}: {}", truncate(summary, 240)));
                    }
                }
                let stats_id = self.next_pi_id();
                let mut effects = vec![Effect::SendLine(pi_get_session_stats_line(&stats_id))];
                effects.extend(self.drain_after_turn());
                effects
            }
            _ => Vec::new(),
        }
    }

    // ------------------------------------------------------- Codex answers

    fn apply_codex_turns(&mut self, result: &Value) {
        let Some(turns) = result.pointer("/thread/turns").or_else(|| result.get("turns")).and_then(Value::as_array) else { return; };
        let mut rows = records_to_messages(&codex_history_records(turns));
        self.fill_row_models(&mut rows);
        if !rows.is_empty() {
            let trailing_system: Vec<_> = self.messages.drain(..).filter(|m| m.role == Role::System).collect();
            self.messages = rows;
            self.messages.extend(trailing_system);
            if !self.busy { self.settle_running(); }
            self.clear_user_echo_tracking();
        }
        self.codex_turns = turns.iter().filter_map(|t| t.get("id").and_then(Value::as_str).map(str::to_string)).collect();
    }

    pub fn apply_codex_response(&mut self, record: &Value) -> Vec<Effect> {
        let req_id = record.get("id").and_then(Value::as_u64);
        let request = req_id.and_then(|id| {
            self.codex_requests.iter().position(|(rid, _)| *rid == id).map(|pos| self.codex_requests.remove(pos).1)
        });
        if let Some(error) = record.get("error") {
            let msg = error.get("message").and_then(Value::as_str).unwrap_or("Codex request failed");
            match request.as_deref() {
                Some("turn/start") => { self.echoed_users.pop_back(); self.note_busy(false); self.refuse_pending_send(msg); self.add_error(msg); }
                Some("turn/steer") => {
                    if let Some(id) = req_id {
                        self.pending_codex_steers.retain(|s| s.req_id != id);
                    }
                    self.add_system(format!("Codex: {msg}"));
                }
                Some("thread/revert") => {
                    let is_missing = error.get("code").and_then(Value::as_i64) == Some(-32601)
                        || msg.contains("method not found") || msg.contains("unknown method") || msg.contains("-32601");
                    if is_missing {
                        if let (Some((_, drop_count)), Some(thread)) = (self.pending_codex_rewind, self.codex_thread_id.clone()) {
                            if drop_count > 0 {
                                return vec![self.send_codex_request("thread/rollback", codex_thread_rollback_params(&thread, drop_count))];
                            }
                        }
                    }
                    self.pending_codex_rewind = None;
                    self.add_system(format!("Rewind failed: {msg}"));
                }
                Some("thread/settings/update") => self.add_system(format!("Codex settings update failed: {msg}")),
                Some("initialize") => {
                    self.pending_codex_turn = None; self.note_busy(false);
                    self.refuse_pending_send(&format!("Codex initialization failed: {msg}"));
                    self.add_error(msg);
                }
                Some("thread/resume") => {
                    self.pending_codex_compact = false;
                    self.compacting = false;
                    self.add_system(format!("Could not resume that Codex thread ({msg}); started a new one."));
                    self.codex_thread_id = None; self.conversation_id = None;
                    let params = codex_thread_start_params(&self.cwd, self.model.as_deref(), self.permission, self.codex_developer_instructions.as_deref());
                    return vec![self.send_codex_request("thread/start", params)];
                }
                Some("thread/start") => { self.pending_codex_compact = false; self.compacting = false; self.pending_codex_turn = None; self.note_busy(false); self.refuse_pending_send(msg); self.add_error(msg); }
                Some("thread/compact/start") => {
                    self.compacting = false;
                    self.compact_reported = true;
                    self.note_busy(false);
                    self.add_error(format!("Compacting conversation failed: {msg}"));
                    let mut effects = self.flush_pending_codex_turn();
                    effects.extend(self.drain_after_turn());
                    return effects;
                }
                _ => self.add_system(format!("Codex: {msg}")),
            }
            return Vec::new();
        }
        let result = record.get("result").cloned().unwrap_or(Value::Null);
        match request.as_deref() {
            Some("model/list") => {
                let catalog = codex_models_from_response(&result, self.model.as_deref());
                if self.model.is_none() {
                    self.model = catalog.default_model.clone().or_else(|| catalog.models.first().map(|m| m.id.clone()));
                }
                self.set_models(catalog.models);
                if self.effort.is_none() {
                    if let Some(d) = self.model.as_deref().and_then(|id| catalog.default_efforts.get(id)) { self.effort = Some(d.clone()); }
                }
                Vec::new()
            }
            Some("skills/list") => {
                let skills = codex_skills(&result);
                self.capabilities.skills = skills.iter().map(|s| ChatSkillInfo {
                    name: s.name.clone(), description: (!s.description.trim().is_empty()).then(|| s.description.trim().into()), scope: None,
                }).collect();
                self.reported_commands = codex_commands(&skills);
                Vec::new()
            }
            Some("mcpServerStatus/list") => {
                self.capabilities.mcp_servers = merge_mcp_servers(&[parse_codex_mcp_servers(&result)]);
                if self.mcp_panel.open {
                    let cycle = self.mcp_panel.cycle;
                    let degraded = degraded_mcp_servers(&self.capabilities.mcp_servers, true);
                    self.mcp_panel.apply_live_list(cycle, &result);
                    if self.mcp_panel.source != McpSourceKind::Live { self.mcp_panel.apply_fallback(cycle, degraded); }
                    self.mirror_mcp_rows();
                }
                Vec::new()
            }
            Some("initialize") => {
                let mut effects = vec![Effect::SendLine(r#"{"jsonrpc":"2.0","method":"initialized"}"#.into())];
                let dev = self.codex_developer_instructions.clone();
                let open_effect = match self.conversation_id.clone().filter(|id| mt_core::agent_session::is_agent_session_id(id)) {
                    Some(thread) => {
                        let p = codex_thread_resume_params(&thread, &self.cwd, self.model.as_deref(), self.permission, dev.as_deref());
                        self.send_codex_request("thread/resume", p)
                    }
                    None => {
                        let p = codex_thread_start_params(&self.cwd, self.model.as_deref(), self.permission, dev.as_deref());
                        self.send_codex_request("thread/start", p)
                    }
                };
                effects.push(open_effect);
                effects.extend(self.codex_handshake_requests());
                effects
            }
            Some("thread/fork") => {
                self.pending_codex_fork = None;
                if let Some(new_id) = codex_fork_thread_id(record) {
                    let unsub = self.send_codex_request("thread/unsubscribe", codex_thread_unsubscribe_params(&new_id));
                    self.pending_fork = Some(ForkTarget::codex(new_id, self.pending_fork_text.clone()));
                    vec![unsub]
                } else {
                    self.add_system("Codex did not name the forked thread.");
                    Vec::new()
                }
            }
            Some("thread/revert") | Some("thread/rollback") => {
                let drop_count = self.pending_codex_rewind.take().map_or(0, |(_, d)| d);
                if drop_count > 0 { self.codex_turns.truncate(self.codex_turns.len().saturating_sub(drop_count)); }
                self.messages.clear();
                self.task_dock = Default::default();
                self.pending_history_replay = true;
                let text = self.pending_fork_text.clone();
                self.set_pending_composer(text);
                self.add_system(REWOUND_NOTICE);
                self.codex_thread_id.clone()
                    .map(|t| vec![self.send_codex_request("thread/read", json!({"threadId": t, "includeTurns": true}))])
                    .unwrap_or_default()
            }
            Some("thread/read") => { self.apply_codex_turns(&result); Vec::new() }
            Some("thread/start") | Some("thread/resume") => {
                if let Some(t) = non_empty(result.pointer("/thread/id")).or_else(|| non_empty(result.get("threadId"))) {
                    self.codex_thread_id = Some(t.into());
                    self.conversation_id = Some(t.into());
                }
                if let Some(m) = non_empty(result.get("model")).or_else(|| non_empty(result.pointer("/thread/model"))) {
                    self.model = Some(m.into());
                }
                if let Some(e) = non_empty(result.get("reasoningEffort")).or_else(|| non_empty(result.pointer("/thread/reasoningEffort"))) {
                    self.effort = Some(e.into());
                }
                self.apply_codex_turns(&result);
                self.flush_pending_codex_turn()
            }
            Some("turn/steer") => {
                if let Some(id) = req_id {
                    if let Some(steer) = self.pending_codex_steers.iter_mut().find(|s| s.req_id == id) {
                        steer.accepted = true;
                    }
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    pub fn apply_codex_mcp_status(&mut self, params: &Value) {
        self.capabilities.mcp_servers = apply_codex_mcp_status_update(&self.capabilities.mcp_servers, params);
        if self.mcp_panel.open && self.mcp_panel.source != McpSourceKind::Live {
            let cycle = self.mcp_panel.cycle;
            let servers = degraded_mcp_servers(&self.capabilities.mcp_servers, true);
            self.mcp_panel.apply_fallback(cycle, servers);
            self.mirror_mcp_rows();
        }
    }
}
