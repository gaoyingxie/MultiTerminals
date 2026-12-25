//! Unified ChatSession commands, delivery ledger, persistence/history, context, resources, and fork/rewind operations.

use std::collections::HashSet;

use mt_core::agent_policy::{effort_from_args, with_effort_args, with_thinking_args};
use mt_core::chat_process::{effort_levels, normalize_effort, normalize_launch_spec, ChatProcessSpec, LaunchSpecInput, LaunchSurface};
use mt_gpui_chat::model::at_rest::{merge_commands, AtRestAnswer};
use mt_gpui_chat::model::capabilities::{format_capability_summary, skill_slash_command, ChatMcpServerStatus};
use mt_gpui_chat::model::context::{
    context_report, context_usage, explicit_context_window, meter_label, prompt_usage,
    resolve_context_window, usage_to_context, ContextReportInput, ContextReportRow, ContextUsage, UsageRow,
};
use mt_gpui_chat::model::continuation::ContinuationSource;
use mt_gpui_chat::model::delivery::{
    unanswered_note, unproven_after_restart_note, HeldRow, QueuePause, QueuePauseReason, RestartReport, SendAttempt, SendEvidenceKind,
};
use mt_gpui_chat::model::find::visible_row;
use mt_gpui_chat::model::fork::{parse_model_argument, permission_options, ForkTarget};
use mt_gpui_chat::model::mcp_panel::{degraded_mcp_servers, degraded_note, mcp_server_line, McpAction, McpSourceKind};
use mt_gpui_chat::model::persist::{replay_messages, replay_pi_messages, PersistedChatSession};
use mt_gpui_chat::model::protocol::{
    claude_mcp_authenticate_request, claude_mcp_reconnect_request, claude_mcp_status_request,
    claude_mcp_toggle_request, claude_rewind_files_request, claude_set_effort_request,
    claude_set_model_request, claude_set_permission_mode_request, codex_permission_patch,
    codex_request_line, codex_review_notice, codex_review_start_params, codex_settings_update_params,
    codex_thread_fork_before_params, codex_thread_fork_copy_params, codex_thread_revert_params,
    codex_thread_start_params, pi_clear_queue_line, pi_compact_line, pi_fork_line,
    pi_get_available_thinking_levels_line, pi_new_session_line, pi_set_model_line,
    pi_set_thinking_level_line, pi_switch_session_line, ControlPurpose,
};
use mt_gpui_chat::model::reply::{decode_reply, with_reply, ChatReplyRef};
use mt_gpui_chat::model::resources::{resource_sections, update_boxes_for_version, LoadedResources, PiUpdates, ResourceGroup, UpdateBox};
use mt_gpui_chat::model::rpc::{align_fork_points, ForkMessage};
use mt_gpui_chat::model::session::{auto_title, with_own_commands};
use mt_gpui_chat::model::signin::{prompt_failure_fact, sign_in_hint_text, sign_in_refusal, AuthFacts, PromptFailureFact};
use mt_gpui_chat::model::task_dock::{custom_todo_snapshot, TaskSnapshot};
use mt_gpui_chat::model::types::{ChatCommand, ChatPermission, ChatUsage, ModelChoice};
use mt_gpui_chat::view::state::Role;
use serde_json::{json, Value};

use crate::chat::session_rules::{clean_model, clean_provider, new_session_id, state_launch_input};

use super::{AgentKind, ChatSessionState, Effect};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnCommand {
    Side { name: String, question: String },
    Mcp,
    Compact { instructions: Option<String> },
    Model { argument: String },
    Thinking { level: String },
    Context { argument: String },
    NewSession,
    Clear,
    Review { instructions: Option<String> },
    Fork,
    Resume,
}

pub(crate) fn format_compact_prompt(instructions: Option<&str>) -> String {
    match instructions.map(str::trim).filter(|s| !s.is_empty()) {
        Some(focus) => format!("/compact {focus}"),
        None => "/compact".to_string(),
    }
}

pub fn compact_start_notice(agent: AgentKind, instructions: Option<&str>) -> &'static str {
    if agent == AgentKind::Codex && instructions.is_some_and(|s| !s.trim().is_empty()) {
        "Compacting conversation… (Codex does not support custom compact instructions.)"
    } else {
        "Compacting conversation…"
    }
}

const BUSY_SWITCH_HINT_PREFIX: &str = "Wait for this turn to finish before switching ";

/// True only for the transient hint produced by `wait_busy` (no action button),
/// never for actionable notices such as permission-denied "Switch to Auto".
pub(super) fn is_busy_switch_hint(hint: &mt_gpui_chat::view::ChatHintBar) -> bool {
    hint.action_label.is_none()
        && hint.action_id.is_none()
        && hint.text.starts_with(BUSY_SWITCH_HINT_PREFIX)
}

pub fn parse_own_command(text: &str) -> Option<OwnCommand> {
    let rest = text.trim().strip_prefix('/')?;
    let (name, arg) = match rest.split_once(char::is_whitespace) {
        Some((n, a)) => (n, a.trim().to_string()),
        None => (rest, String::new()),
    };
    let opt = || (!arg.is_empty()).then(|| arg.clone());
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "btw" | "side" => Some(OwnCommand::Side { name: lower, question: arg }),
        "mcp" => Some(OwnCommand::Mcp),
        "compact" => Some(OwnCommand::Compact { instructions: opt() }),
        "model" => Some(OwnCommand::Model { argument: arg }),
        "thinking" => Some(OwnCommand::Thinking { level: arg }),
        "context" => Some(OwnCommand::Context { argument: arg }),
        "new" => Some(OwnCommand::NewSession),
        "clear" => Some(OwnCommand::Clear),
        "review" => Some(OwnCommand::Review { instructions: opt() }),
        "fork" => Some(OwnCommand::Fork),
        "resume" => Some(OwnCommand::Resume),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryStatus {
    pub open: Vec<SendAttempt>,
    pub held: Vec<HeldRow>,
    pub pause: Option<QueuePause>,
}

/// Keep valid row clocks from live state when a replay row lacks its own stamp/duration.
/// Matching is by stable `id` first (ordered queue on duplicate ids), then by
/// monotone `(role, text)` alignment inside anchor brackets — never by raw array
/// position, so shifted or repeated prompts (e.g. two `"继续"` rows) cannot
/// inherit another turn's clock. Existing non-`None` fields are never overwritten.
pub(crate) fn preserve_turn_metadata(
    rows: &mut [mt_gpui_chat::view::ChatMessage],
    existing: &[mt_gpui_chat::view::ChatMessage],
) {
    use std::collections::{HashMap, VecDeque};

    if rows.is_empty() || existing.is_empty() { return; }
    fn clean_id(id: &Option<String>) -> Option<&str> {
        id.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }

    let mut id_map: HashMap<&str, VecDeque<usize>> = HashMap::new();
    for (j, old) in existing.iter().enumerate() {
        if let Some(id) = clean_id(&old.id) { id_map.entry(id).or_default().push_back(j); }
    }
    let mut consumed = vec![false; existing.len()];
    let mut matched: Vec<Option<usize>> = vec![None; rows.len()];
    for (i, row) in rows.iter().enumerate() {
        let Some(id) = clean_id(&row.id) else { continue; };
        if let Some(queue) = id_map.get_mut(id) {
            while let Some(j) = queue.pop_front() {
                if !consumed[j] {
                    consumed[j] = true;
                    matched[i] = Some(j);
                    break;
                }
            }
        }
    }

    // Unique (role, text) pairs anchor the two sequences; a longest strictly
    // increasing subsequence over `existing` indices keeps anchors monotone.
    let mut row_counts: HashMap<(Role, &str), usize> = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        if matched[i].is_none() { *row_counts.entry((row.role, row.text.as_str())).or_insert(0) += 1; }
    }
    let mut old_positions: HashMap<(Role, &str), Vec<usize>> = HashMap::new();
    for (j, old) in existing.iter().enumerate() {
        if !consumed[j] { old_positions.entry((old.role, old.text.as_str())).or_default().push(j); }
    }
    let mut candidates: Vec<(usize, usize)> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if matched[i].is_some() { continue; }
        let key = (row.role, row.text.as_str());
        if row_counts.get(&key) == Some(&1) {
            if let Some(pos) = old_positions.get(&key).filter(|p| p.len() == 1) {
                candidates.push((i, pos[0]));
            }
        }
    }
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; candidates.len()];
    for idx in 0..candidates.len() {
        let value = candidates[idx].1;
        let pos = tails.partition_point(|&t| candidates[t].1 < value);
        if pos > 0 { prev[idx] = Some(tails[pos - 1]); }
        if pos == tails.len() { tails.push(idx); } else { tails[pos] = idx; }
    }
    let mut anchors: Vec<(usize, usize)> = Vec::with_capacity(tails.len());
    let mut cursor_anchor = tails.last().copied();
    while let Some(idx) = cursor_anchor {
        anchors.push(candidates[idx]);
        cursor_anchor = prev[idx];
    }
    anchors.reverse();
    for &(ri, oi) in &anchors {
        if ri < matched.len() && oi < existing.len() && !consumed[oi] {
            consumed[oi] = true;
            matched[ri] = Some(oi);
        }
    }

    let mut bounds: Vec<(Option<usize>, Option<usize>)> = Vec::with_capacity(anchors.len() + 2);
    bounds.push((None, None));
    for &(ri, oi) in &anchors { bounds.push((Some(ri), Some(oi))); }
    bounds.push((Some(rows.len()), Some(existing.len())));

    for window in bounds.windows(2) {
        let row_start = window[0].0.map_or(0, |v| v.saturating_add(1));
        let row_end = window[1].0.unwrap_or(rows.len()).min(rows.len());
        let old_start = window[0].1.map_or(0, |v| v.saturating_add(1));
        let old_end = window[1].1.unwrap_or(existing.len()).min(existing.len());
        let mut cursor = old_start;
        if row_start >= row_end || old_start >= old_end { continue; }
        for i in row_start..row_end {
            if matched[i].is_some() { continue; }
            let row = &rows[i];
            let found = (cursor..old_end).find(|&j| {
                !consumed[j] && existing[j].role == row.role && existing[j].text == row.text
            });
            if let Some(j) = found {
                consumed[j] = true;
                matched[i] = Some(j);
                cursor = j + 1;
            }
        }
    }

    for (i, row) in rows.iter_mut().enumerate() {
        let Some(j) = matched[i] else { continue; };
        let old = &existing[j];
        if row.timestamp_ms.is_none() { row.timestamp_ms = old.timestamp_ms; }
        if row.duration_ms.is_none() { row.duration_ms = old.duration_ms; }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LoadedHistory {
    pub messages: Vec<mt_gpui_chat::view::ChatMessage>,
    pub usage: Option<ChatUsage>,
    pub tasks: Option<TaskSnapshot>,
}

fn normalize_persisted_effort(agent: AgentKind, effort: Option<&str>, thinking: Option<&str>) -> (Option<String>, Option<String>) {
    match agent {
        AgentKind::Pi => {
            let eff = normalize_effort("pi", effort).or_else(|| normalize_effort("pi", thinking));
            let think = normalize_effort("pi", thinking).or_else(|| eff.clone());
            (eff, think)
        }
        AgentKind::Claude | AgentKind::Codex => (normalize_effort(agent.command(), effort), None),
    }
}

pub fn load_conversation_history_messages(agent: AgentKind, cwd: &str, conversation_id: &str, home: &str) -> LoadedHistory {
    let id = conversation_id.trim();
    if id.is_empty() { return LoadedHistory::default(); }
    match agent {
        AgentKind::Claude => mt_core::agent_session::transcript_path_for(home, cwd, id)
            .and_then(|p| mt_core::chat::read_transcript(std::path::Path::new(&p)))
            .map(|text| LoadedHistory {
                messages: replay_messages(agent.command(), &text),
                usage: mt_gpui_chat::model::claude::claude_transcript_usage(&text),
                tasks: None,
            })
            .unwrap_or_default(),
        AgentKind::Codex => {
            let codex_home = mt_core::codex_session::codex_home(home);
            mt_core::codex_session::codex_transcript(&codex_home, id)
                .map(|text| LoadedHistory {
                    messages: replay_messages(agent.command(), &text),
                    usage: mt_gpui_chat::model::codex::codex_rollout_usage(&text),
                    tasks: None,
                })
                .unwrap_or_default()
        }
        AgentKind::Pi => {
            let messages = mt_core::pi_session::messages(cwd, id);
            if messages.is_empty() { return LoadedHistory::default(); }
            let tasks = mt_core::pi_session::branch_digest(cwd, id)
                .get("tasks").filter(|v| !v.is_null()).and_then(custom_todo_snapshot);
            LoadedHistory { messages: replay_pi_messages(&messages), usage: None, tasks }
        }
    }
}

fn pi_sessions_root() -> std::path::PathBuf {
    for (key, suffix) in [("PI_CODING_AGENT_SESSION_DIR", None), ("PI_CODING_AGENT_DIR", Some("sessions"))] {
        if let Ok(dir) = std::env::var(key) {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                let base = std::path::PathBuf::from(trimmed);
                return match suffix { Some(sub) => base.join(sub), None => base };
            }
        }
    }
    std::path::PathBuf::from(mt_core::paths::home_dir()).join(".pi").join("agent").join("sessions")
}

/// True when a file stem encodes a session id different from `conversation_id`
/// (e.g. `<uuid>.jsonl`, Pi `<epoch>_<uuid>.jsonl`, Codex `rollout-...-<uuid>.jsonl`).
fn stem_names_other_session(stem: &str, conversation_id: &str) -> bool {
    if conversation_id.is_empty() { return false; }
    if stem == conversation_id || stem.ends_with(&format!("_{conversation_id}")) { return false; }
    let uuid_tail = stem.len().checked_sub(36).and_then(|i| stem.get(i..));
    uuid_tail.is_some_and(|tail| mt_core::agent_session::is_agent_session_id(tail) && tail != conversation_id)
}

/// Locate the native JSONL transcript for a pre-spawn watermark: use
/// `watermark.path` only after verifying it is an existing `.jsonl` file that
/// does not belong to another session id; otherwise fall back to standard
/// session storage locations keyed by `conversation_id`.
fn resolve_watermark_transcript(agent: AgentKind, conversation_id: &str, raw_path: Option<&str>) -> Option<std::path::PathBuf> {
    use std::path::{Path, PathBuf};
    if let Some(raw) = raw_path.map(str::trim).filter(|s| !s.is_empty()) {
        let candidate = Path::new(raw);
        if candidate.is_file() {
            if let Ok(canonical) = candidate.canonicalize() {
                let is_jsonl = canonical.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
                let stem = canonical.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                if is_jsonl && !stem_names_other_session(stem, conversation_id) {
                    return Some(canonical);
                }
            }
        }
    }
    let conv = conversation_id.trim();
    if conv.is_empty() { return None; }
    match agent {
        AgentKind::Claude => {
            if !mt_core::agent_session::is_agent_session_id(conv) { return None; }
            let projects = PathBuf::from(mt_core::paths::home_dir()).join(".claude").join("projects");
            for dir in std::fs::read_dir(projects).ok()?.flatten() {
                let p = dir.path().join(format!("{conv}.jsonl"));
                if p.is_file() { return Some(p); }
            }
            None
        }
        AgentKind::Codex => {
            let home = mt_core::paths::home_dir();
            let codex_home = mt_core::codex_session::codex_home(&home);
            mt_core::codex_session::transcript_path_for(&codex_home, conv).filter(|p| p.is_file())
        }
        AgentKind::Pi => {
            if !mt_core::pi_session::is_session_id(conv) { return None; }
            let suffix = format!("_{conv}.jsonl");
            for dir in std::fs::read_dir(pi_sessions_root()).ok()?.flatten() {
                if !dir.path().is_dir() { continue; }
                let Ok(files) = std::fs::read_dir(dir.path()) else { continue; };
                for entry in files.flatten() {
                    if entry.file_name().to_string_lossy().ends_with(&suffix) && entry.path().is_file() {
                        return Some(entry.path());
                    }
                }
            }
            None
        }
    }
}

/// Level 3a base: read only the pre-spawn native transcript prefix recorded in
/// `PreSpawnWatermark`, so replaying host `seq = 1..N` cannot duplicate history.
pub fn load_history_before_watermark(
    agent: AgentKind,
    conversation_id: &str,
    watermark: Option<&mt_core::agent_host::PreSpawnWatermark>,
) -> LoadedHistory {
    let Some(watermark) = watermark else {
        return LoadedHistory::default();
    };
    if watermark.bytes == 0 {
        return LoadedHistory::default();
    }
    let Some(path) = resolve_watermark_transcript(agent, conversation_id, watermark.path.as_deref()) else {
        return LoadedHistory::default();
    };
    let Ok(file) = std::fs::File::open(&path) else {
        return LoadedHistory::default();
    };
    use std::io::Read;
    let mut bytes = Vec::new();
    if file.take(watermark.bytes).read_to_end(&mut bytes).is_err() {
        return LoadedHistory::default();
    }
    // Cut at the last complete line boundary so a half-written trailing record or
    // a multi-byte UTF-8 character sliced mid-sequence never reaches the parser.
    let Some(last_newline) = bytes.iter().rposition(|b| *b == b'\n') else {
        return LoadedHistory::default();
    };
    bytes.truncate(last_newline + 1);
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if agent == AgentKind::Pi {
        if let Some(max_lines) = watermark.entries {
            let mut kept = String::new();
            for (index, line) in text.split_inclusive('\n').enumerate() {
                if index as u64 >= max_lines { break; }
                kept.push_str(line);
            }
            text = kept;
        }
    }
    let messages = match agent {
        AgentKind::Claude | AgentKind::Codex => replay_messages(agent.command(), &text),
        AgentKind::Pi => replay_messages("pi", &text),
    };
    let usage = match agent {
        AgentKind::Claude => mt_gpui_chat::model::claude::claude_transcript_usage(&text),
        AgentKind::Codex => mt_gpui_chat::model::codex::codex_rollout_usage(&text),
        AgentKind::Pi => None,
    };
    LoadedHistory { messages, usage, tasks: None }
}

#[allow(clippy::too_many_arguments)]
pub fn fork_target_spec(
    target: &ForkTarget, tab_id: &str, cwd: &str, permission: Option<&str>,
    model: Option<&str>, provider: Option<&str>, extra_args: &[String],
) -> ChatProcessSpec {
    let input = LaunchSpecInput {
        tab_id: tab_id.into(), cwd: cwd.into(), agent: Some(target.agent().into()),
        surface: LaunchSurface::Interactive, permission: permission.map(str::to_string),
        restricted: false, session_file: None, session_id: Some(target.session_id().into()),
        fork_from: target.fork_from().map(str::to_string),
        fresh: Some(matches!(target, ForkTarget::Pi { fresh: Some(true), .. })),
        provider: provider.map(str::to_string), model: model.map(str::to_string),
        split_pi_model_prefix: false, effort: None, thinking_level: None,
        extra_args: extra_args.to_vec(), bot_id: None,
    };
    match normalize_launch_spec(input) {
        Ok(spec) => spec,
        Err(_) => unreachable!("ForkTarget always maps to a canonical agent name"),
    }
}

pub fn resolve_fork_point(messages: &[ForkMessage], rows: &[(Option<String>, Option<String>)], index: usize) -> Option<ForkMessage> {
    if let Some((Some(entry_id), _)) = rows.get(index) {
        if let Some(exact) = messages.iter().find(|m| m.entry_id == *entry_id) { return Some(exact.clone()); }
    }
    let texts: Vec<Option<&str>> = rows.iter().map(|(_, t)| t.as_deref()).collect();
    align_fork_points(messages, &texts).get(index).cloned().flatten()
}

pub fn strip_for_edit(text: &str) -> (String, Option<ChatReplyRef>) {
    let d = decode_reply(text);
    (d.text, d.reply)
}

impl ChatSessionState {
    pub(crate) fn next_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_command_id);
        self.next_command_id += 1;
        id
    }
    pub(crate) fn next_pi_id(&mut self) -> String { self.next_id("ui") }
    pub(crate) fn next_codex_request(&mut self, method: &str) -> u64 {
        let id = self.next_command_id;
        self.next_command_id += 1;
        self.codex_requests.push((id, method.into()));
        id
    }
    pub(super) fn send_codex_request(&mut self, method: &str, params: Value) -> Effect {
        let id = self.next_codex_request(method);
        Effect::SendLine(codex_request_line(id, method, params))
    }
    pub(super) fn send_claude_control(&mut self, build: impl FnOnce(&str) -> (String, ControlPurpose)) -> Effect {
        let cid = self.next_id("control");
        let (line, purpose) = build(&cid);
        self.controls.track_with_id(cid, purpose, Self::now_ms_u64());
        Effect::SendLine(line)
    }
    pub(crate) fn is_live(&self) -> bool { self.started && self.exited.is_none() }
    pub fn following_terminal(&self) -> bool {
        match self.agent {
            AgentKind::Pi => self.follow.following,
            AgentKind::Claude | AgentKind::Codex => self.transcript_follow.is_following(),
        }
    }

    // --------------------------------------------------- titles / drafts / recall

    pub(super) fn is_unnamed_title(&self) -> bool {
        self.title_auto.is_none() || (self.title_auto == Some(true)
            && (self.title.eq_ignore_ascii_case(self.agent.label()) || self.title.eq_ignore_ascii_case("New chat")))
    }
    pub fn seed_title_from(&mut self, text: &str) {
        if !self.is_unnamed_title() { return; }
        let title = auto_title(&visible_row("user", text).text);
        if !title.is_empty() { self.title = title; self.title_auto = Some(true); }
    }
    pub fn apply_agent_title(&mut self, title: &str) {
        let t = title.trim();
        if !t.is_empty() && self.title_auto != Some(false) { self.title = t.into(); self.title_auto = Some(true); }
    }
    pub fn rename(&mut self, title: &str) {
        let t = title.trim();
        if !t.is_empty() { self.title = t.into(); self.title_auto = Some(false); }
    }
    pub fn prepare_outgoing(&mut self, typed: &str) -> String {
        let wire = with_reply(typed, self.reply_target.take().as_ref());
        if !typed.trim().is_empty() { self.history.remember(typed); }
        self.last_sent_text = Some(wire.clone());
        wire
    }
    pub fn set_reply_target(&mut self, reference: Option<ChatReplyRef>) { self.reply_target = reference; }
    pub fn recall_prompt(&mut self, step: i64) -> Option<String> {
        let prompts: Vec<String> = self.messages.iter()
            .filter(|m| m.role == Role::User)
            .map(|m| visible_row("user", &m.text).text.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        self.history.recall(step, &prompts)
    }
    pub fn set_pending_composer(&mut self, text: impl Into<String>) { self.pending_composer = Some(text.into()); }
    pub fn take_pending_composer(&mut self) -> Option<String> { self.pending_composer.take() }
    pub fn update_composer_text(&mut self, text: &str) { self.composer_text = text.into(); self.drafts.set_current(text); }
    pub fn select_draft(&mut self, index: usize) -> Option<String> { self.drafts.select(index).then(|| self.drafts.current().into()) }
    pub fn add_draft(&mut self) -> bool { self.drafts.add() }
    pub fn close_draft(&mut self, index: usize) -> bool { self.drafts.close(index) }

    // --------------------------------------------------- commands / capabilities

    pub fn available_commands(&self, resumable: bool) -> Vec<ChatCommand> {
        let mut reported = self.reported_commands.clone();
        if self.agent == AgentKind::Pi && self.reported_commands.is_empty() {
            reported.extend(self.at_rest_commands.iter().cloned());
        }
        with_own_commands(self.agent.command(), resumable, &reported)
    }
    pub fn available_commands_with_at_rest(&self, resumable: bool) -> Vec<ChatCommand> {
        let base = with_own_commands(self.agent.command(), resumable, &self.reported_commands);
        if self.agent == AgentKind::Pi { merge_commands(&base, &self.at_rest_commands) } else { base }
    }
    pub fn capabilities_summary(&self) -> String { format_capability_summary(&self.capabilities) }
    pub fn capability_pill_has_warning(&self) -> bool {
        self.capabilities.mcp_servers.iter().any(|s| matches!(s.status, ChatMcpServerStatus::Failed | ChatMcpServerStatus::AuthRequired))
    }
    pub fn skill_command_text(&self, skill_name: &str) -> String { skill_slash_command(self.agent.command(), skill_name) }

    // --------------------------------------------------- models / effort / permission

    pub fn set_models(&mut self, models: Vec<ModelChoice>) {
        self.models = models;
        self.refresh_effort_levels();
        if self.usage.as_ref().is_some_and(|u| u.estimated == Some(true)) {
            let resolved = self.resolve_context_window(None) as f64;
            if let Some(u) = self.usage.as_mut() {
                if (resolved - u.window).abs() >= 1.0 {
                    u.window = resolved;
                    u.percent = ((u.context / resolved.max(1.0)) * 100.0).round().min(100.0);
                }
            }
        }
    }
    pub(crate) fn model_choice_for(&self, id: &str) -> Option<&ModelChoice> {
        let id = id.trim();
        if id.is_empty() { return None; }
        self.models.iter().find(|m| m.id == id && (self.provider.is_none() || Some(&m.provider) == self.provider.as_ref()))
            .or_else(|| self.models.iter().find(|m| m.id == id))
            .or_else(|| {
                let (prov, bare) = id.split_once('/')?;
                self.models.iter().find(|m| m.provider == prov && m.id == bare)
                    .or_else(|| self.models.iter().find(|m| m.id == bare))
            })
    }
    pub(crate) fn current_model_choice(&self) -> Option<&ModelChoice> { self.model_choice_for(self.model.as_deref()?) }
    pub(crate) fn model_context_window_for(&self, id: &str) -> Option<u64> {
        self.model_choice_for(id).and_then(|m| m.context_window).filter(|w| *w > 0)
    }
    pub fn current_model_context_window(&self) -> Option<u64> {
        self.current_model_choice().and_then(|m| m.context_window).filter(|w| *w > 0)
    }
    pub fn resolve_context_window(&self, explicit: Option<u64>) -> u64 {
        resolve_context_window(explicit, self.current_model_context_window(), self.model.as_deref())
    }
    pub(super) fn refresh_effort_levels(&mut self) {
        if self.agent == AgentKind::Pi { return; }
        let shown = self.current_model_choice().and_then(|m| m.effort_levels.clone()).filter(|v| !v.is_empty())
            .unwrap_or_else(|| effort_levels(self.agent.command()).iter().map(|l| (*l).into()).collect());
        if !shown.is_empty() && !shown.contains(&self.current_effort()) { self.effort = Some(shown[0].clone()); }
        self.effort_levels = shown;
    }
    pub fn current_effort(&self) -> String {
        if self.agent == AgentKind::Pi { return self.thinking_level.clone().unwrap_or_default(); }
        self.effort.as_deref().filter(|e| !e.trim().is_empty()).map(str::to_string)
            .or_else(|| effort_from_args(&self.extra_args))
            .unwrap_or_else(|| "medium".into())
    }
    pub fn permission_options(&self) -> Vec<ChatPermission> { permission_options(self.agent.command()) }
    fn wait_busy(&mut self, what: &str) -> bool {
        if self.busy || self.approval.is_some() {
            // Never clobber an actionable hint (e.g. "Switch to Auto") with the
            // transient busy notice.
            let current_is_actionable = self.hint_bar.as_ref()
                .is_some_and(|hint| hint.action_id.is_some() || hint.action_label.is_some());
            if !current_is_actionable {
                self.hint_bar = Some(mt_gpui_chat::view::ChatHintBar {
                    text: format!("{BUSY_SWITCH_HINT_PREFIX}{what}."),
                    action_label: None,
                    action_id: None,
                });
            }
            true
        } else { false }
    }

    pub fn change_model(&mut self, provider: Option<String>, model_id: &str) -> Vec<Effect> {
        let id = model_id.trim().to_string();
        match self.agent {
            AgentKind::Pi => {
                if self.wait_busy("models") || id.is_empty() { return Vec::new(); }
                self.provider = provider.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
                self.model = Some(id.clone());
                if !self.is_live() { return Vec::new(); }
                let (id1, id2) = (self.next_pi_id(), self.next_pi_id());
                vec![
                    Effect::SendLine(pi_set_model_line(&id1, self.provider.as_deref().unwrap_or(""), &id)),
                    Effect::SendLine(pi_get_available_thinking_levels_line(&id2)),
                ]
            }
            AgentKind::Claude => {
                if self.wait_busy("models") { return Vec::new(); }
                self.pending_model_revert = Some(self.model.clone());
                self.model = (!id.is_empty()).then_some(id);
                if !self.is_live() { return Vec::new(); }
                let model = self.model.clone();
                vec![self.send_claude_control(|cid| claude_set_model_request(cid, model.as_deref()))]
            }
            AgentKind::Codex => {
                if id.is_empty() || self.wait_busy("models") { return Vec::new(); }
                self.model = Some(id.clone());
                self.refresh_effort_levels();
                if !self.is_live() { return Vec::new(); }
                let Some(thread) = self.codex_thread_id.clone() else { return Vec::new(); };
                let mut patch = json!({"model": id});
                if let Some(effort) = self.effort.clone() { patch["effort"] = Value::String(effort); }
                vec![self.send_codex_request("thread/settings/update", codex_settings_update_params(&thread, patch))]
            }
        }
    }

    pub fn change_permission(&mut self, mode: ChatPermission) -> Vec<Effect> {
        if self.agent == AgentKind::Pi || self.wait_busy("permissions") { return Vec::new(); }
        self.pending_permission_revert = Some(self.permission);
        self.permission = mode;
        if !self.is_live() { return Vec::new(); }
        match self.agent {
            AgentKind::Claude => vec![self.send_claude_control(|cid| claude_set_permission_mode_request(cid, mode.as_str()))],
            AgentKind::Codex => self.codex_thread_id.clone()
                .map(|t| vec![self.send_codex_request("thread/settings/update", codex_settings_update_params(&t, codex_permission_patch(mode)))])
                .unwrap_or_default(),
            AgentKind::Pi => Vec::new(),
        }
    }

    pub fn change_effort(&mut self, level: &str) -> Vec<Effect> {
        let level = level.trim();
        if level.is_empty() { return Vec::new(); }
        if self.agent == AgentKind::Pi { return self.set_thinking_level(level); }
        if self.wait_busy("reasoning effort") { return Vec::new(); }
        self.pending_effort_revert = Some(self.effort.clone());
        self.pending_effort_extra_args_revert = Some(self.extra_args.clone());
        self.effort = Some(level.into());
        if self.agent == AgentKind::Claude { self.extra_args = with_effort_args(&self.extra_args, level); }
        if !self.is_live() { return Vec::new(); }
        match self.agent {
            AgentKind::Claude => vec![self.send_claude_control(|cid| claude_set_effort_request(cid, level))],
            AgentKind::Codex => self.codex_thread_id.clone()
                .map(|t| vec![self.send_codex_request("thread/settings/update", codex_settings_update_params(&t, json!({"effort": level})))])
                .unwrap_or_default(),
            AgentKind::Pi => Vec::new(),
        }
    }

    pub fn set_thinking_level(&mut self, level: &str) -> Vec<Effect> {
        let level = level.trim();
        if level.is_empty() || self.agent != AgentKind::Pi || self.wait_busy("thinking effort") { return Vec::new(); }
        self.thinking_level = Some(level.into());
        self.effort = Some(level.into());
        self.extra_args = with_thinking_args(&self.extra_args, level);
        if !self.is_live() { return Vec::new(); }
        let req_id = self.next_pi_id();
        vec![Effect::SendLine(pi_set_thinking_level_line(&req_id, level))]
    }

    pub fn load_claude_follower_models(&mut self) {
        self.models = mt_gpui_chat::model::claude::claude_models();
        self.refresh_effort_levels();
    }

    // ------------------------------------------------------------- /mcp

    pub fn open_mcp_panel(&mut self) -> Vec<Effect> {
        let running = self.is_live();
        if self.agent == AgentKind::Claude && running {
            self.mcp_panel.open_live();
            self.mcp_note = "Querying live MCP status…".into();
            return self.mcp_panel_live_refresh();
        }
        let kind = if running { McpSourceKind::Reported } else { McpSourceKind::Configured };
        let note = degraded_note(self.agent.command(), running, "");
        let servers = degraded_mcp_servers(&self.capabilities.mcp_servers, running);
        self.mcp_note = note.clone();
        self.mcp_rows = servers.iter().map(|s| format!("{}: {}", s.name, mcp_server_line(s))).collect();
        self.mcp_panel.open_degraded(kind, note, servers);
        Vec::new()
    }

    pub(super) fn mcp_panel_live_refresh(&mut self) -> Vec<Effect> {
        let Some((_cycle, kind)) = self.mcp_panel.begin_refresh() else { return Vec::new(); };
        if kind == McpSourceKind::Live && self.agent == AgentKind::Claude && self.is_live() {
            vec![self.send_claude_control(claude_mcp_status_request)]
        } else {
            let servers = degraded_mcp_servers(&self.capabilities.mcp_servers, self.is_live());
            self.mcp_panel.apply_fallback(self.mcp_panel.cycle, servers);
            Vec::new()
        }
    }

    pub fn mcp_refresh(&mut self) -> Vec<Effect> { if self.mcp_panel.open { self.mcp_panel_live_refresh() } else { Vec::new() } }

    pub fn mcp_action(&mut self, action: McpAction) -> Vec<Effect> {
        if self.agent != AgentKind::Claude || !self.is_live() || !self.mcp_panel.begin_action(action.clone()) {
            return Vec::new();
        }
        vec![self.send_claude_control(|cid| match &action {
            McpAction::SignIn { server } => claude_mcp_authenticate_request(cid, server),
            McpAction::Reconnect { server } => claude_mcp_reconnect_request(cid, server),
            McpAction::Toggle { server, enabled } => claude_mcp_toggle_request(cid, server, *enabled),
        })]
    }

    pub(super) fn mirror_mcp_rows(&mut self) {
        if self.mcp_panel.open {
            self.mcp_rows = self.mcp_panel.servers.iter().map(|s| format!("{}: {}", s.name, mcp_server_line(s))).collect();
        }
    }

    // ------------------------------------------------------------- fork / rewind

    pub fn restart_spec(&self, tab_id: &str, new_session_id_arg: Option<&str>) -> ChatProcessSpec {
        let (session_id, fresh) = match new_session_id_arg.map(str::to_string).or_else(|| self.conversation_id.clone()) {
            Some(id) => (id, false),
            None => (new_session_id(), true),
        };
        match normalize_launch_spec(state_launch_input(self, tab_id, Some(session_id), None, None, Some(fresh))) {
            Ok(spec) => spec,
            Err(_) => unreachable!("AgentKind always maps to a canonical agent name"),
        }
    }

    pub fn restart_spec_with_session_file(&self, tab_id: &str, session_file: &str) -> ChatProcessSpec {
        match normalize_launch_spec(state_launch_input(self, tab_id, None, Some(session_file.into()), None, Some(false))) {
            Ok(spec) => spec,
            Err(_) => unreachable!("AgentKind always maps to a canonical agent name"),
        }
    }

    pub fn fork_target_pi(&mut self, source_session: &str, entry_id: &str, text: &str, new_id: &str) -> Result<ForkTarget, String> {
        if source_session.is_empty() || entry_id.is_empty() { return Err("Could not find the fork point for this reply.".into()); }
        match mt_core::pi_session::fork_transcript(&self.cwd, source_session, entry_id, new_id) {
            Ok(Some(cut)) => Ok(ForkTarget::pi_branched(cut.session_id, text, !cut.has_conversation)),
            Ok(None) => Ok(ForkTarget::pi_two_hop(new_id, source_session, entry_id, text)),
            Err(error) => Err(format!("Fork failed: {error}")),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fork_target_claude(
        &mut self, home: &str, entry_id: &str, entry_texts: &[String], entry_index: usize, new_id: &str, text: &str,
    ) -> Result<ForkTarget, String> {
        let Some(conv) = self.conversation_id.clone() else { return Err("Forking a reply needs a saved session.".into()); };
        mt_core::chat::rewind_claude_transcript(home, &self.cwd, &conv, entry_id, new_id, entry_texts, entry_index)
            .map_err(|e| format!("Fork failed: {e}"))?;
        Ok(ForkTarget::claude(new_id, text))
    }

    pub fn start_codex_fork(&mut self, turn_id: &str, text: &str) -> Vec<Effect> {
        let Some(thread) = self.codex_thread_id.clone() else {
            self.add_system("Forking a reply needs a saved session.");
            return Vec::new();
        };
        if turn_id.is_empty() { self.add_system("Could not find the fork point for this reply."); return Vec::new(); }
        self.pending_fork_text = text.into();
        let params = codex_thread_fork_before_params(&thread, turn_id, &self.cwd, self.model.as_deref(), self.permission, self.codex_developer_instructions.as_deref());
        let req_id = self.next_codex_request("thread/fork");
        self.pending_codex_fork = Some(req_id);
        vec![Effect::SendLine(codex_request_line(req_id, "thread/fork", params))]
    }

    pub fn rewind_pi(&mut self, entry_id: &str, text: &str) -> Vec<Effect> {
        if self.busy { self.add_system("Wait for this turn to finish before rewinding."); return Vec::new(); }
        let Some(source) = self.conversation_id.clone() else { self.add_system("This session cannot be rewound yet."); return Vec::new(); };
        self.pending_fork_text = text.into();
        let req_id = self.next_pi_id();
        let line = match mt_core::pi_session::fork_transcript(&self.cwd, &source, entry_id, &new_session_id()) {
            Ok(Some(cut)) => {
                self.conversation_id = Some(cut.session_id.clone());
                if let Some(path) = cut.path.filter(|_| cut.has_conversation) { pi_switch_session_line(&req_id, &path) }
                else { self.pi_new_session_is_rewind = true; pi_new_session_line(&req_id) }
            }
            Ok(None) | Err(_) => pi_fork_line(&req_id, entry_id),
        };
        vec![Effect::SendLine(line)]
    }

    pub fn rewind_codex(&mut self, turn_id: &str, drop_count: usize, text: &str) -> Vec<Effect> {
        if self.busy { self.add_system("Wait for this turn to finish before rewinding."); return Vec::new(); }
        let Some(thread) = self.codex_thread_id.clone().filter(|_| !turn_id.is_empty()) else {
            self.add_system("Could not find the turn to rewind to.");
            return Vec::new();
        };
        self.pending_fork_text = text.into();
        let req_id = self.next_codex_request("thread/revert");
        self.pending_codex_rewind = Some((req_id, drop_count));
        vec![Effect::SendLine(codex_request_line(req_id, "thread/revert", codex_thread_revert_params(&thread, turn_id)))]
    }

    pub fn apply_claude_rewind(&mut self, new_session_id: &str, text: &str, restored_note: Option<&str>) {
        self.conversation_id = Some(new_session_id.into());
        self.messages.clear();
        self.task_dock = Default::default();
        self.pending_history_replay = true;
        self.set_pending_composer(text);
        if let Some(note) = restored_note.filter(|n| !n.is_empty()) { self.add_system(note); }
    }

    pub fn claude_rewind_files_request(&mut self, entry_uuid: &str, dry_run: bool) -> Vec<Effect> {
        if self.agent != AgentKind::Claude || !self.is_live() { return Vec::new(); }
        vec![self.send_claude_control(|cid| claude_rewind_files_request(cid, entry_uuid, dry_run))]
    }
    fn start_compact(&mut self, instructions: Option<&str>, announce: bool) -> Vec<Effect> {
        self.compacting = true;
        self.compact_reported = false;
        self.codex_compaction_usage_updated = false;
        self.busy = true;
        self.status = "Compacting…".into();
        if announce { self.add_system(compact_start_notice(self.agent, instructions)); }
        match self.agent {
            AgentKind::Pi => {
                self.pi_manual_compacting = true;
                let id = self.next_pi_id();
                vec![Effect::SendLine(pi_compact_line(&id, instructions))]
            }
            AgentKind::Codex => {
                if let Some(thread) = self.codex_thread_id.clone() {
                    vec![self.send_codex_request("thread/compact/start", json!({"threadId": thread}))]
                } else {
                    self.pending_codex_compact = true;
                    Vec::new()
                }
            }
            AgentKind::Claude => {
                let text = format_compact_prompt(instructions);
                let _ = self.record_outbound(&text);
                vec![Effect::SendPrompt { agent: AgentKind::Claude, text }]
            }
        }
    }

    pub fn begin_compact_after_open(&mut self, instructions: Option<&str>) -> Vec<Effect> {
        self.start_compact(instructions, false)
    }

    pub fn run_own_command(&mut self, text: &str, _resumable: bool) -> Option<Vec<Effect>> {
        match parse_own_command(text)? {
            OwnCommand::Side { .. } => None,
            OwnCommand::Mcp => Some(self.open_mcp_panel()),
            OwnCommand::Compact { instructions } => {
                if self.exited.is_some() {
                    self.add_system("This session has exited; start a new chat.");
                    return Some(Vec::new());
                }
                if self.compacting {
                    self.add_system("Compaction is already in progress.");
                    return Some(Vec::new());
                }
                if self.busy {
                    self.add_system("Wait for this turn to finish before compacting.");
                    return Some(Vec::new());
                }
                if self.agent == AgentKind::Codex && self.codex_thread_id.is_none() && !self.started {
                    self.add_system("Codex thread is not started yet; send a message first.");
                    return Some(Vec::new());
                }
                Some(self.start_compact(instructions.as_deref(), true))
            }
            OwnCommand::Model { argument } => parse_model_argument(&argument).map(|(p, id)| self.change_model(p, &id)),
            OwnCommand::Thinking { level } => (self.agent == AgentKind::Pi).then(|| self.set_thinking_level(&level)),
            OwnCommand::Context { .. } | OwnCommand::Resume => Some(Vec::new()),
            OwnCommand::NewSession | OwnCommand::Clear => {
                if self.busy { self.add_system("Wait for this turn to finish before starting a new thread."); return Some(Vec::new()); }
                match self.agent {
                    AgentKind::Pi => {
                        let id = self.next_pi_id();
                        self.pi_new_session_is_rewind = false;
                        self.reset_conversation_state();
                        Some(vec![Effect::SendLine(pi_new_session_line(&id))])
                    }
                    AgentKind::Codex => {
                        let Some(thread) = self.codex_thread_id.clone() else { return Some(Vec::new()); };
                        let params = codex_thread_start_params(&self.cwd, self.model.as_deref(), self.permission, self.codex_developer_instructions.as_deref());
                        self.pending_codex_fork = None;
                        self.reset_conversation_state();
                        Some(vec![
                            self.send_codex_request("thread/start", params),
                            self.send_codex_request("thread/unsubscribe", json!({"threadId": thread})),
                        ])
                    }
                    AgentKind::Claude => { self.add_system("Use New chat to start a fresh session."); Some(Vec::new()) }
                }
            }
            OwnCommand::Review { instructions } if self.agent == AgentKind::Codex => {
                let Some(thread) = self.codex_thread_id.clone() else { return Some(Vec::new()); };
                if self.busy { self.add_system("Wait for this turn to finish before a review."); return Some(Vec::new()); }
                self.add_system(codex_review_notice(instructions.as_deref()));
                Some(vec![self.send_codex_request("review/start", codex_review_start_params(&thread, instructions.as_deref()))])
            }
            OwnCommand::Fork if self.agent == AgentKind::Codex => {
                let Some(thread) = self.codex_thread_id.clone() else { return Some(Vec::new()); };
                let params = codex_thread_fork_copy_params(&thread, None, &self.cwd, self.model.as_deref(), self.permission, self.codex_developer_instructions.as_deref());
                let id = self.next_codex_request("thread/fork");
                self.pending_codex_fork = Some(id);
                Some(vec![Effect::SendLine(codex_request_line(id, "thread/fork", params))])
            }
            OwnCommand::Review { .. } | OwnCommand::Fork => None,
        }
    }

    // --------------------------------------------------- delivery / ledger

    pub(crate) fn record_outbound(&mut self, text: &str) -> String {
        self.next_send_seq += 1;
        let id = format!("{}-send-{}", self.tab_id, self.next_send_seq);
        self.delivery.record(&id, text, Self::now_ms_u64());
        self.pending_send = Some(id.clone());
        id
    }
    pub fn settle_pending_send(&mut self, kind: SendEvidenceKind, detail: &str) {
        if let Some(id) = self.pending_send.take() { self.delivery.evidence(&id, kind, detail); }
    }
    pub fn refuse_pending_send(&mut self, note: &str) {
        if let Some(id) = self.pending_send.take() { self.delivery.refuse(&id, note); }
    }
    pub fn expire_pending_send(&mut self, after_exit: bool) {
        if let Some(id) = self.pending_send.take() {
            let note = if after_exit { unproven_after_restart_note(self.agent.command()) } else { unanswered_note(self.agent.command()) };
            self.delivery.expire(&id, &note);
        }
    }
    pub fn sync_delivery_mirror(&mut self) {
        let texts: Vec<String> = self.queue.iter().map(|e| e.text.clone()).collect();
        self.delivery.mirror(&texts);
    }
    pub fn hold_queue_on_exit(&mut self, note: &str) {
        let entries: Vec<_> = self.queue.drain(..).map(|e| (e.text, e.images)).collect();
        if !entries.is_empty() {
            let now = Self::now_ms_u64();
            self.delivery.hold_entries(&entries, QueuePause { reason: QueuePauseReason::Failed, note: note.into(), at: now }, now);
        }
        self.delivery.mirror(&[]);
    }
    pub fn hold_queue_on_failure(&mut self, note: &str) { self.hold_queue_on_exit(note); self.queue_paused = true; }
    pub fn take_held_one(&mut self) -> Option<HeldRow> {
        let first = self.delivery.held().first()?.clone();
        self.delivery.drop_held(&first.id);
        if self.delivery.held().is_empty() { self.delivery.set_pause(None); self.queue_paused = false; }
        Some(first)
    }
    pub fn take_all_held(&mut self) -> Vec<HeldRow> {
        let held = self.delivery.held();
        self.delivery.clear_held();
        self.queue_paused = false;
        held
    }
    pub fn discard_held(&mut self) -> usize {
        let count = self.delivery.held().len();
        self.delivery.clear_held();
        self.queue_paused = false;
        if count > 0 { self.add_system(format!("Discarded {count} held {}.", if count == 1 { "message" } else { "messages" })); }
        count
    }
    pub fn begin_pi_clear_queue_drain(&mut self) -> Vec<Effect> {
        if self.agent != AgentKind::Pi || self.pi_queue_held || self.queue_paused { return Vec::new(); }
        let id = self.next_pi_id();
        self.pi_drain_clear_id = Some(id.clone());
        vec![Effect::SendLine(pi_clear_queue_line(&id))]
    }
    pub fn hold_queue(&mut self) -> Vec<String> {
        self.pi_queue_held = true; self.queue_paused = true; self.pi_drain_clear_id = None;
        let texts = self.queue.drain(..).map(|e| e.text).collect();
        self.delivery.mirror(&[]);
        texts
    }
    pub fn release_queue(&mut self) { self.pi_queue_held = false; self.queue_paused = false; }
    pub fn restore_delivery(&mut self, raw: Option<&Value>, unreadable: bool, proven: &HashSet<String>) -> RestartReport {
        self.delivery.load(raw, unreadable, self.agent.command(), self.conversation_id.as_deref(), proven, Self::now_ms_u64())
    }
    pub fn restore_delivery_live(&mut self, raw: Option<&Value>) {
        self.delivery
            .load_live(raw, self.agent.command(), self.conversation_id.as_deref());
    }
    pub fn delivery_status(&self) -> DeliveryStatus {
        DeliveryStatus { open: self.delivery.open(), held: self.delivery.held(), pause: self.delivery.pause() }
    }
    pub fn delivery_ledger_json(&self) -> Option<Value> { self.delivery.encoded_payload() }
    pub fn codex_turn_id_for(&self, row_id: Option<&str>, user_index: Option<usize>) -> Option<String> {
        if let Some(id) = row_id.filter(|id| !id.is_empty()) {
            if self.codex_turns.iter().any(|t| t == id) { return Some(id.into()); }
        }
        user_index.and_then(|i| self.codex_turns.get(i).cloned())
    }

    // --------------------------------------------------- at-rest / context / resources / continuation / failures

    fn set_signin_hint(&mut self, text: String) {
        self.signin_notice = Some(text.clone());
        self.hint_bar = Some(mt_gpui_chat::view::ChatHintBar { text, action_label: None, action_id: None });
    }
    pub fn apply_at_rest_answer(&mut self, answer: AtRestAnswer) {
        match answer {
            AtRestAnswer::Ok { commands } => { self.at_rest_commands = commands; self.at_rest_notice.clear(); }
            AtRestAnswer::Refused { refusal: Some(s), .. } => { self.at_rest_notice = s.clone(); self.set_signin_hint(s); }
            AtRestAnswer::Refused { refusal: None, .. } => self.at_rest_notice.clear(),
        }
    }
    pub fn context_meter(&self) -> (ContextUsage, bool) {
        if let Some(u) = &self.usage { return (usage_to_context(u), true); }
        let rows: Vec<UsageRow> = self.messages.iter().map(|m| UsageRow::text(&m.text)).collect();
        (context_usage(&rows, self.model.as_deref().unwrap_or(""), self.current_model_context_window()), false)
    }
    pub fn cache_hit_rate(&self) -> Option<f64> { self.usage.as_ref().and_then(|u| u.cache_hit_rate) }
    pub fn context_meter_label(&self) -> String {
        let (u, m) = self.context_meter();
        meter_label(u, m)
    }
    pub fn build_context_report(&mut self) -> Vec<String> {
        let rows: Vec<ContextReportRow> = self.messages.iter().map(|m| {
            let kind = match m.role { Role::User => "user", Role::Assistant => "assistant", Role::Reasoning => "reasoning", Role::Tool => "tool", Role::System => "system" };
            let (tool_name, tool_args, tool_output, tool_diff) = if kind == "tool" {
                if let Some(t) = m.tool.as_ref() {
                    (Some(t.name.clone()), t.args.clone(), Some(t.copy_text()), (!t.diff.is_empty()).then(|| t.diff.clone()))
                } else {
                    let n = m.text.strip_prefix("Tool: ").and_then(|r| r.split([' ', '→']).next()).filter(|s| !s.is_empty()).map(str::to_string);
                    (n, None, Some(m.text.clone()), None)
                }
            } else { (None, None, None, None) };
            ContextReportRow { kind: kind.into(), text: m.text.clone(), tool_name, tool_args, tool_output, tool_diff }
        }).collect();
        let usage_rows: Vec<UsageRow> = self.messages.iter().map(|m| UsageRow::text(&m.text)).collect();
        let estimate = context_usage(&usage_rows, self.model.as_deref().unwrap_or(""), self.current_model_context_window());
        let lines = context_report(&ContextReportInput {
            sections: self.context_sections.clone(), tools: self.context_tools.clone(), rows, usage: self.usage.clone(), estimate,
        });
        self.context_report = lines.clone();
        lines
    }
    pub fn context_report_lines(&self) -> &[String] { &self.context_report }
    pub fn observe_usage(&mut self, usage: &Value) { self.observe_usage_with_window(usage, None, None); }
    pub fn observe_usage_with_window(&mut self, usage: &Value, explicit_window: Option<u64>, model_override: Option<&str>) {
        let explicit = explicit_window.filter(|w| *w > 0).or_else(|| explicit_context_window(usage));
        let model = model_override.map(str::trim).filter(|s| !s.is_empty()).or(self.model.as_deref());
        let window = resolve_context_window(explicit, model.and_then(|id| self.model_context_window_for(id)), model) as f64;
        if let Some(mut parsed) = prompt_usage(usage, window) {
            if explicit.is_some() { parsed.estimated = None; }
            self.set_usage(parsed);
        }
    }
    pub fn apply_resources(&mut self, value: &Value) { self.resources = Some(LoadedResources::from_value(value)); self.resources_note.clear(); }
    pub fn apply_updates(&mut self, value: &Value) { self.updates = Some(PiUpdates::from_value(value)); self.updates_note.clear(); }
    pub fn set_resources_error(&mut self, error: impl Into<String>) { self.resources = None; self.resources_note = error.into(); }
    pub fn set_updates_error(&mut self, error: impl Into<String>) { self.updates = None; self.updates_note = error.into(); }
    pub fn resource_groups(&self) -> Vec<ResourceGroup> { self.resources.as_ref().map(resource_sections).unwrap_or_default() }
    pub fn update_cards(&self) -> Vec<UpdateBox> {
        if self.agent != AgentKind::Pi { return Vec::new(); }
        update_boxes_for_version(self.updates.as_ref(), self.agent_status.as_ref().map(|s| s.version.as_str()))
    }
    pub fn continuation_source(&self, project: Option<String>, home: &str, captured_text: String) -> ContinuationSource {
        let transcript_path = (self.agent == AgentKind::Claude)
            .then(|| self.conversation_id.as_deref().and_then(|id| mt_core::agent_session::transcript_path_for(home, &self.cwd, id)))
            .flatten();
        let last_prompt = self.messages.iter().rev().find(|m| m.role == Role::User)
            .map(|m| visible_row("user", &m.text).text.trim().to_string()).filter(|t| !t.is_empty());
        let last_assistant_message = self.messages.iter().rev().find(|m| m.role == Role::Assistant)
            .map(|m| m.text.trim().to_string()).filter(|t| !t.is_empty());
        ContinuationSource {
            source_agent: Some(self.agent.label().into()), source_title: Some(self.header_title()),
            source_project: project, source_working_directory: Some(self.cwd.clone()),
            transcript_path, last_prompt, last_assistant_message, captured_text,
        }
    }
    pub fn note_pi_prompt_failure(&mut self, error: &str) -> PromptFailureFact {
        let fact = prompt_failure_fact(error, false);
        if !fact.notice.is_empty() { self.set_signin_hint(fact.notice.clone()); }
        fact
    }
    pub fn note_open_failure(&mut self, error: &str) {
        if let Some(refusal) = sign_in_refusal(error) { self.set_signin_hint(refusal); }
    }
    pub fn enrich_signin_notice(&mut self, pi_auth: Option<&mt_core::pi_auth::PiAuth>) {
        let Some(refusal) = self.signin_notice.as_deref() else { return; };
        let facts = pi_auth.map(|a| AuthFacts { readable: a.readable, provider_count: a.providers.len(), path: a.path.clone() });
        self.set_signin_hint(sign_in_hint_text(refusal, facts.as_ref()));
    }
    pub fn set_boot_fork_target(&mut self, target: &ForkTarget) { self.boot_fork = target.boot_fork(); }
    pub fn take_boot_fork_command(&mut self) -> Option<Effect> {
        let boot = self.boot_fork.take()?;
        let id = self.next_id("fork");
        Some(Effect::SendLine(mt_gpui_chat::model::rewind::boot_fork_ready_line(&id, &boot)?))
    }

    // --------------------------------------------------- persistence / history replay

    fn remember_user_messages(&mut self) {
        for m in self.messages.iter().filter(|m| m.role == Role::User) {
            let trimmed = visible_row("user", &m.text).text;
            let trimmed = trimmed.trim();
            if !trimmed.is_empty() { self.history.remember(trimmed); }
        }
    }
    pub fn to_persisted(&self) -> PersistedChatSession {
        let model = clean_model(self.model.as_deref());
        let provider = clean_provider(self.agent, model.as_deref(), self.provider.as_deref());
        let (effort, thinking) = normalize_persisted_effort(self.agent, self.effort.as_deref(), self.thinking_level.as_deref());
        let mut record = PersistedChatSession {
            id: self.tab_id.clone(), cwd: self.cwd.clone(), agent: self.agent.command().into(),
            title: self.title.clone(), title_auto: self.title_auto, conversation_id: self.conversation_id.clone(),
            surface: Some("chat".into()), chat_model: model,
            chat_permission: (self.agent != AgentKind::Pi).then(|| self.permission.as_str().into()),
            chat_provider: provider, chat_effort: effort, chat_thinking: thinking,
            chat_delivery_ledger: self.delivery_ledger_json(),
            side: self.side.then_some(true), side_ordinal: (self.side_ordinal > 0).then_some(self.side_ordinal as u32),
            ..Default::default()
        };
        record.set_drafts(&self.drafts);
        record
    }
    pub fn apply_persisted(&mut self, record: &PersistedChatSession) {
        if !record.title.is_empty() { self.title = record.title.clone(); }
        self.title_auto = record.title_auto;
        self.conversation_id = record.conversation_id.clone();
        self.session_file = None;
        self.model = clean_model(record.chat_model.as_deref());
        self.provider = clean_provider(self.agent, self.model.as_deref(), record.chat_provider.as_deref());
        let (effort, thinking) = normalize_persisted_effort(self.agent, record.chat_effort.as_deref(), record.chat_thinking.as_deref());
        self.effort = effort;
        self.thinking_level = thinking;
        if let Some(raw) = &record.chat_delivery_ledger {
            let _ = self.restore_delivery(Some(raw), false, &HashSet::new());
        }
        if self.agent != AgentKind::Pi { self.permission = record.permission(); }
        self.drafts = record.drafts();
        self.composer_text = self.drafts.current().into();
        self.side = record.side == Some(true);
        if let Some(ordinal) = record.side_ordinal { self.side_ordinal = ordinal as usize; }
    }
    pub fn restore_transcript(&mut self, transcript: &str) -> usize {
        let mut rows = replay_messages(self.agent.command(), transcript);
        preserve_turn_metadata(&mut rows, &self.messages);
        self.fill_row_models(&mut rows);
        let usage = match self.agent {
            AgentKind::Claude => mt_gpui_chat::model::claude::claude_transcript_usage_with_window(transcript, self.current_model_context_window()),
            AgentKind::Codex => mt_gpui_chat::model::codex::codex_rollout_usage(transcript),
            AgentKind::Pi => None,
        };
        if let Some(u) = usage { self.set_usage(u); }
        let count = rows.len();
        if count > 0 {
            self.messages = rows;
            if !self.busy { self.settle_running(); self.live_turn_started_ms = None; }
            self.clear_user_echo_tracking();
            self.remember_user_messages();
        }
        count
    }
    pub fn restore_pi_messages(&mut self, messages: &[Value]) -> usize {
        let mut rows = replay_pi_messages(messages);
        preserve_turn_metadata(&mut rows, &self.messages);
        self.fill_row_models(&mut rows);
        let count = rows.len();
        if count > 0 {
            self.messages = rows;
            if !self.busy { self.settle_running(); self.live_turn_started_ms = None; }
            self.clear_user_echo_tracking();
            self.remember_user_messages();
        }
        count
    }
    pub fn apply_loaded_history(&mut self, rows: Vec<mt_gpui_chat::view::ChatMessage>) -> usize {
        self.apply_loaded_history_data(LoadedHistory { messages: rows, usage: None, tasks: None })
    }
    pub fn apply_loaded_history_data(&mut self, mut loaded: LoadedHistory) -> usize {
        let count = loaded.messages.len();
        if count == 0 || self.messages.iter().any(|m| m.role != Role::System) { return 0; }
        for row in &mut loaded.messages {
            if row.status == mt_gpui_chat::view::state::MessageStatus::Streaming {
                row.status = mt_gpui_chat::view::state::MessageStatus::Complete;
            }
            if let Some(tool) = row.tool.as_mut() { tool.running = false; }
        }
        self.fill_row_models(&mut loaded.messages);
        preserve_turn_metadata(&mut loaded.messages, &self.messages);
        let trailing_system = std::mem::take(&mut self.messages);
        self.messages = loaded.messages;
        if !self.busy { self.settle_running(); self.live_turn_started_ms = None; }
        self.clear_user_echo_tracking();
        self.remember_user_messages();
        self.messages.extend(trailing_system);
        if let Some(u) = loaded.usage { self.set_usage(u); }
        if let Some(t) = loaded.tasks { self.task_dock.observe(t); }
        count
    }
    pub fn restore_conversation_history(&mut self, conversation_id: &str, home: &str) -> usize {
        let id = conversation_id.trim();
        if id.is_empty() { return 0; }
        match self.agent {
            AgentKind::Claude => mt_core::agent_session::transcript_path_for(home, &self.cwd, id)
                .and_then(|p| mt_core::chat::read_transcript(std::path::Path::new(&p)))
                .map_or(0, |text| self.restore_transcript(&text)),
            AgentKind::Codex => {
                let codex_home = mt_core::codex_session::codex_home(home);
                mt_core::codex_session::codex_transcript(&codex_home, id).map_or(0, |t| self.restore_transcript(&t))
            }
            AgentKind::Pi => {
                let messages = mt_core::pi_session::messages(&self.cwd, id);
                if messages.is_empty() { 0 } else { self.restore_pi_messages(&messages) }
            }
        }
    }
}
