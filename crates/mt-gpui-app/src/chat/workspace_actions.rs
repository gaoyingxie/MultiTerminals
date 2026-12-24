//! User actions: sending, approvals, queue/delivery controls, rewind, fork, continuation and pickers.

use super::*;

static AGENT_MODEL_CATALOG_CACHE: std::sync::OnceLock<
    std::sync::Mutex<HashMap<&'static str, Vec<mt_gpui_chat::model::types::ModelChoice>>>,
> = std::sync::OnceLock::new();

pub(crate) fn cached_agent_models(
    agent: AgentKind,
) -> Option<Vec<mt_gpui_chat::model::types::ModelChoice>> {
    use mt_core::lock::LockOrRecover;
    let cache = AGENT_MODEL_CATALOG_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    cache
        .lock_or_recover()
        .get(agent.command())
        .filter(|models| !models.is_empty())
        .cloned()
}

pub(crate) fn record_cached_agent_models(
    agent: AgentKind,
    models: &[mt_gpui_chat::model::types::ModelChoice],
) {
    if models.is_empty() {
        return;
    }
    use mt_core::lock::LockOrRecover;
    let cache = AGENT_MODEL_CATALOG_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    cache
        .lock_or_recover()
        .insert(agent.command(), models.to_vec());
}

pub(crate) fn load_agent_models(agent: AgentKind) -> Vec<ModelChoice> {
    use mt_core::chat_process::{list_codex_models, parse_pi_models, pi_models};
    match agent {
        AgentKind::Claude => mt_gpui_chat::model::claude::claude_models(),
        AgentKind::Pi => pi_models().map(|raw| parse_pi_models(&raw).into_iter().map(|m| ModelChoice { provider: m.provider, id: m.id, name: m.name, context_window: m.context_window, effort_levels: None }).collect()).unwrap_or_default(),
        AgentKind::Codex => list_codex_models().unwrap_or_default().into_iter().map(|m| ModelChoice { provider: "codex".into(), id: m.id.clone(), name: if m.name.is_empty() { m.id } else { m.name }, context_window: m.context_window, effort_levels: None }).collect(),
    }
}


pub(crate) fn load_agent_models_cached(agent: AgentKind) -> Vec<ModelChoice> {
    if let Some(models) = cached_agent_models(agent) { return models; }
    let models = load_agent_models(agent); record_cached_agent_models(agent, &models); models
}

/// Immediately pre-populate `target.models` from an already-loaded peer session
/// of the same agent or a previously cached agent catalog so newly created or
/// attached slots (such as a running Pi worker) never degrade to raw model ids
/// or the `200k` fallback before their own RPC returns.
pub(crate) fn seed_models_from_peer_or_cache(
    target: &mut ChatSessionState,
    peers: &[&ChatSessionState],
    cached: Option<&[mt_gpui_chat::model::types::ModelChoice]>,
) -> bool {
    if !target.models.is_empty() {
        return false;
    }
    if let Some(peer) = peers
        .iter()
        .find(|peer| peer.agent == target.agent && !peer.models.is_empty())
    {
        target.set_models(peer.models.clone());
        return true;
    }
    if let Some(models) = cached.filter(|models| !models.is_empty()) {
        target.set_models(models.to_vec());
        return true;
    }
    false
}
pub(super) struct RewindDialogParams {
    pub(super) tab_id: String,
    pub(super) message_index: usize,
    pub(super) prompt_text: String,
    pub(super) dropped_count: usize,
    pub(super) user_texts: Vec<String>,
    pub(super) user_pos: usize,
    pub(super) row_id: String,
    pub(super) entry_uuid: Option<String>,
    pub(super) can_revert_files: bool,
}
/// The picker `/resume` and the toolbar's history button open for `state`:
/// this folder's past sessions for the tab's agent, newest first.
pub(super) fn resume_picker_for(
    tab_id: &str,
    state: &ChatSessionState,
    home: &str,
) -> ResumePicker {
    ResumePicker {
        tab_id: tab_id.to_string(),
        agent: state.agent,
        sessions: session_rules::resume_sessions_for(state.agent, &state.cwd, home),
        current_id: state.conversation_id.clone(),
        bot_id: None,
    }
}

/// History picker for a Bot-bound chat: every visible non-cancelled thread,
/// including completed Task threads and archived chats/tasks/automations.
pub(super) fn resume_picker_for_bot(
    tab_id: &str,
    bot_id: &str,
    agent: AgentKind,
    entries: Vec<BotHistoryEntry>,
) -> ResumePicker {
    let sessions = entries
        .into_iter()
        .map(|entry| mt_core::chat::ChatSessionSummary {
            id: entry.thread_id,
            path: if entry.archived { format!("{} · Archived", entry.meta) } else { entry.meta },
            title: entry.title,
            updated_at: entry.updated_at,
        })
        .collect();
    ResumePicker {
        tab_id: tab_id.to_string(),
        agent,
        sessions,
        current_id: Some(tab_id.to_string()),
        bot_id: Some(bot_id.to_string()),
    }
}

impl ChatWorkspace {
    /// Send a prompt into an existing chat session by tab id (shell orchestration notices).
    pub fn send_prompt_to_session(
        &mut self,
        tab_id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.session_index(tab_id) else {
            return false;
        };
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        self.active = index;
        self.send_submission(tab_id, text, &[], cx);
        self.emit_active_session(cx);
        true
    }
    /// Open the "Continue in a new session…" dialog for the active session.
    pub fn begin_continuation(&mut self, cx: &mut Context<Self>) {
        let Some(slot) = self.active_slot() else {
            return;
        };
        let captured = slot
            .state
            .messages
            .iter()
            .map(|message| message.text.clone())
            .collect::<Vec<_>>()
            .join("\n\n");
        let source = slot.state.continuation_source(
            self.selected_project_name.clone(),
            &mt_core::paths::home_dir(),
            captured,
        );
        self.continuation_target_agent = slot.state.agent;
        self.continuation = Some(ContinuationDialog::open(source));
        cx.notify();
    }

    pub(super) fn confirm_continuation(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.continuation.as_mut() else {
            return;
        };
        let source_agent = dialog.source.source_agent.clone();
        let title = dialog
            .source
            .source_title
            .clone()
            .unwrap_or_else(|| "Continued session".to_string());
        let target_agent = self.continuation_target_agent;
        if let Some(prompt) = dialog.confirm() {
            self.pending_continuations.push(ContinuationRequest {
                title,
                source_agent,
                prompt,
                target_agent,
            });
            self.continuation = None;
        }
        cx.notify();
    }

    /// Ask the user to confirm a rewind (old `chat-view.ts` `chooseAction` /
    /// `confirmAction` flow), offering file revert only for Claude checkpoints.
    pub(super) fn request_rewind(&mut self, tab_id: &str, message_index: usize, cx: &mut Context<Self>) {
        let Some(index) = self.session_index(tab_id) else {
            return;
        };
        if self.smoke {
            return;
        }
        if self.pending_rewind.is_some()
            || self.pending_claude_probe.is_some()
            || self.pending_claude_rewind.is_some()
        {
            return;
        }
        let messages = self.sessions[index].state.messages.clone();
        let Some(message) = messages.get(message_index) else {
            return;
        };
        if message.role != Role::User {
            self.sessions[index]
                .state
                .add_system("Rewind works on a user message.");
            self.sync_session(index, cx);
            cx.notify();
            return;
        }
        if self.sessions[index].state.busy {
            self.sessions[index]
                .state
                .add_system("Wait for this turn to finish before rewinding.");
            self.sync_session(index, cx);
            cx.notify();
            return;
        }
        if message.status == MessageStatus::Pending {
            self.sessions[index]
                .state
                .add_system(mt_gpui_chat::model::rewind::pending_row_rewind_note());
            self.sync_session(index, cx);
            cx.notify();
            return;
        }
        let prompt_text = mt_gpui_chat::model::reply::strip_reply(&messages[message_index].text).trim().to_string();
        let user_pos = messages[..message_index]
            .iter()
            .filter(|m| m.role == Role::User)
            .count();
        let user_texts: Vec<String> = messages
            .iter()
            .filter(|m| m.role == Role::User)
            .map(|m| mt_gpui_chat::model::reply::strip_reply(&m.text).trim().to_string())
            .collect();
        let dropped_count = messages[message_index..]
            .iter()
            .filter(|m| m.role == Role::User)
            .count()
            .max(1);
        let agent = self.sessions[index].state.agent;
        let cwd = self.sessions[index].state.cwd.clone();
        let conv = self.sessions[index].state.conversation_id.clone();
        let row_id = messages[message_index].id.clone().unwrap_or_default();
        let entry_uuid = if agent == AgentKind::Claude {
            conv.as_deref().and_then(|conv| {
                let home = mt_core::paths::home_dir();
                mt_core::chat::claude_entry_uuid(&home, &cwd, conv, &row_id, &user_texts, user_pos).ok()
            })
        } else {
            None
        };
        // Claude asks the CLI first whether a checkpoint exists; the dialog is
        // shown only after the dry-run answers (old `rewindTo` awaited
        // `rpc.rewindFiles(entry, true)` before `chooseAction`).
        if agent == AgentKind::Claude {
            if let Some(entry) = entry_uuid.clone() {
                let effects = self.sessions[index]
                    .state
                    .claude_rewind_files_request(&entry, true);
                if !effects.is_empty() {
                    self.pending_claude_probe = Some(PendingClaudeProbe {
                        tab_id: tab_id.to_string(),
                        message_index,
                        prompt_text,
                        dropped_count,
                        user_texts,
                        user_pos,
                        row_id,
                        entry_uuid: entry,
                    });
                    self.sync_session(index, cx);
                    self.execute_effects(tab_id, effects, cx);
                    cx.notify();
                    return;
                }
            }
        }
        self.present_rewind_dialog(
            RewindDialogParams {
                tab_id: tab_id.to_string(),
                message_index,
                prompt_text,
                dropped_count,
                user_texts,
                user_pos,
                row_id,
                entry_uuid,
                can_revert_files: false,
            },
            cx,
        );
    }

    pub(super) fn present_rewind_dialog(
        &mut self,
        params: RewindDialogParams,
        cx: &mut Context<Self>,
    ) {
        let dialog = RewindDialog::new(
            params.message_index,
            &params.prompt_text,
            params.dropped_count,
            params.can_revert_files,
        );
        self.pending_rewind = Some(PendingRewind {
            tab_id: params.tab_id,
            message_index: params.message_index,
            dialog,
            prompt_text: params.prompt_text,
            user_texts: params.user_texts,
            user_pos: params.user_pos,
            row_id: params.row_id,
            entry_uuid: params.entry_uuid,
        });
        cx.notify();
    }

    pub(super) fn resolve_rewind(&mut self, tab_id: &str, outcome: RewindOutcome, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_rewind.take() else {
            return;
        };
        if pending.tab_id != tab_id {
            self.pending_rewind = Some(pending);
            return;
        }
        let Some(decision) = pending.dialog.decide(outcome) else {
            if let Some(note) = rewind_invalid_choice_note(pending.dialog.can_revert_files, outcome) {
                if let Some(index) = self.session_index(tab_id) {
                    self.sessions[index].state.add_system(note);
                    self.sync_session(index, cx);
                }
            }
            cx.notify();
            return;
        };
        match decision {
            RewindFileChoice::Keep => {
                self.rewind_to_row(tab_id, pending.message_index, cx);
                if let Some(index) = self.session_index(tab_id) {
                    self.persist_ledger(index);
                }
            }
            RewindFileChoice::Revert => {
                let Some(entry) = pending.entry_uuid.clone() else {
                    self.rewind_to_row(tab_id, pending.message_index, cx);
                    return;
                };
                let Some(index) = self.session_index(tab_id) else {
                    return;
                };
                let form = PendingClaudeRewind {
                    tab_id: tab_id.to_string(),
                    message_index: pending.message_index,
                    prompt_text: pending.prompt_text.clone(),
                    user_texts: pending.user_texts.clone(),
                    user_pos: pending.user_pos,
                    row_id: pending.row_id.clone(),
                    new_id: new_session_id(),
                    cwd: self.sessions[index].state.cwd.clone(),
                    conv: self.sessions[index]
                        .state
                        .conversation_id
                        .clone()
                        .unwrap_or_default(),
                };
                let effects = self.sessions[index]
                    .state
                    .claude_rewind_files_request(&entry, false);
                self.pending_claude_rewind = Some(form);
                self.sync_session(index, cx);
                self.execute_effects(tab_id, effects, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn finish_claude_file_rewind(
        &mut self,
        tab_id: &str,
        pending: PendingClaudeRewind,
        result: mt_gpui_chat::model::protocol::RewindFilesResult,
        failed: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.session_index(tab_id) else {
            return;
        };
        // Old `rewindTo`: a rejected control request threw and was reported as
        // `Restoring files failed:…`; a successful answer with `canRewind: false`
        // uses the `No file changes to restore…` receipt. Neither may cut the
        // transcript, because the file restore runs before the cut and aborts on
        // failure.
        if failed {
            let error = result.error.as_deref().unwrap_or("request failed");
            self.sessions[index]
                .state
                .add_system(mt_gpui_chat::model::rewind::restoring_files_failed_note(error));
            self.sync_session(index, cx);
            cx.notify();
            return;
        }
        match restore_files_note(result.can_rewind, result.files_changed, result.error.as_deref()) {
            Ok(note) => {
                match mt_core::chat::rewind_claude_transcript(
                    &mt_core::paths::home_dir(),
                    &pending.cwd,
                    &pending.conv,
                    &pending.row_id,
                    &pending.new_id,
                    &pending.user_texts,
                    pending.user_pos,
                ) {
                    Ok(_) => {
                        self.sessions[index]
                            .state
                            .apply_claude_rewind(&pending.new_id, &pending.prompt_text, None);
                        self.sessions[index].state.add_system(note);
                        let spec = self.sessions[index].state.restart_spec(tab_id, None);
                        self.sync_session(index, cx);
                        self.spawn_restart(tab_id, spec);
                    }
                    Err(error) => {
                        self.sessions[index]
                            .state
                            .add_system(format!("Rewind failed: {error}"));
                        self.sync_session(index, cx);
                    }
                }
            }
            Err(note) => {
                self.sessions[index].state.add_system(note);
                self.sync_session(index, cx);
            }
        }
        let _ = pending.message_index;
        cx.notify();
    }
    pub(super) fn stop_subagent(&mut self, tab_id: &str, id: &str, cx: &mut Context<Self>) {
        let Some(index) = self.session_index(tab_id) else {
            return;
        };
        if self.smoke {
            return;
        }
        if self.sessions[index].state.agent != AgentKind::Pi {
            self.sessions[index]
                .state
                .add_system("Only Pi can stop one background subagent.");
            self.sync_session(index, cx);
            cx.notify();
            return;
        }
        let Some(command) = mt_gpui_chat::view::subagent::stop_subagent_command(id) else {
            return;
        };
        let line = json!({
            "id": mt_core::state::mint_id("ui"),
            "type": "prompt",
            "message": command,
        })
        .to_string();
        self.spawn_send_line(tab_id, line);
    }

    pub(super) fn send_submission(
        &mut self,
        tab_id: &str,
        text: &str,
        images: &[ChatImage],
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.session_index(tab_id) else {
            return;
        };
        let text = text.trim().to_string();
        if text.is_empty() && images.is_empty() {
            return;
        }
        // A following chat face types into the terminal's pty: no RPC process
        // is started or addressed here. The shell drains `take_follow_sends()`
        // and writes these bytes to the terminal session `tab_id`.
        if self.sessions[index].state.following_terminal() {
            let typed = mt_gpui_chat::model::reply::strip_reply(&text);
            if typed != text {
                self.sessions[index].state.add_system(
                    "This tab follows a terminal, so the reply quote was not sent; only your words went to the agent.",
                );
            }
            if !typed.trim_end().is_empty() {
                self.follow_sends.push(FollowSend {
                    tab_id: tab_id.to_string(),
                    text: format!("{}\r", typed.trim_end()),
                });
            }
            self.sync_session(index, cx);
            cx.notify();
            return;
        }
        if self.sessions[index].state.archived {
            self.sessions[index].state.add_system(
                "This workflow step has no live session; the archived transcript is read-only.",
            );
            self.sync_session(index, cx);
            cx.notify();
            return;
        }
        if let Some(edit_index) = self.queue_edit_index.take() {
            let reply = self.sessions[index].state.reply_target.take();
            let wire = mt_gpui_chat::model::reply::with_reply(&text, reply.as_ref());
            self.sessions[index]
                .view
                .update(cx, |view, cx| view.set_reply_target(None, cx));
            self.sessions[index].state.edit_queued(edit_index, &wire);
            self.sync_session(index, cx);
            self.persist_ledger(index);
            cx.notify();
            return;
        }
        if let Some(command) = parse_own_command(&text) {
            if self.smoke {
                if let Some(slot) = self.sessions.get_mut(index) {
                    slot.state.add_system(format!("Smoke mode: /{} handled.", text.trim_start_matches('/').split_whitespace().next().unwrap_or("")));
                }
                self.sync_session(index, cx);
                cx.notify();
                return;
            }
            match command {
                OwnCommand::Side { name, question } => {
                    if question.trim().is_empty() {
                        self.sessions[index].state.add_system(format!(
                            "/{name} needs a question, for example: /{name} why does the build fail?"
                        ));
                        self.sync_session(index, cx);
                        cx.notify();
                        return;
                    }
                    let reply = self.sessions[index].state.reply_target.take();
                    self.sessions[index]
                        .view
                        .update(cx, |view, cx| view.set_reply_target(None, cx));
                    self.pending_side = Some((question, reply));
                    cx.notify();
                    return;
                }
                OwnCommand::Context { .. } => {
                    let lines = self.sessions[index].state.build_context_report();
                    self.sessions[index].state.add_system(lines.join("\n"));
                    self.sync_session(index, cx);
                    cx.notify();
                    return;
                }
                OwnCommand::Resume => {
                    self.open_resume_picker(tab_id, cx);
                    return;
                }
                OwnCommand::Mcp => {
                    // MCP and skills share one panel now; `/mcp` opens it.
                    self.open_capabilities(tab_id, cx);
                }
                OwnCommand::Compact { instructions } if !self.sessions[index].state.started => {
                    if self.sessions[index].state.exited.is_some() {
                        // Fall through to run_own_command for the standard exited notice.
                    } else if self.sessions[index].state.compacting {
                        self.sessions[index].state.add_system("Compaction is already in progress.");
                        self.sync_session(index, cx);
                        cx.notify();
                        return;
                    } else if self.sessions[index].state.busy {
                        self.sessions[index].state.add_system("Wait for this turn to finish before compacting.");
                        self.sync_session(index, cx);
                        cx.notify();
                        return;
                    } else if self.sessions[index].opening {
                        let slot = &mut self.sessions[index];
                        slot.pending_compact = Some(instructions.clone());
                        slot.state.busy = true;
                        slot.state.compacting = true;
                        slot.state.compact_reported = false;
                        slot.state.status = "Compacting…".to_string();
                        slot.state.add_system(engine::compact_start_notice(slot.state.agent, instructions.as_deref()));
                        self.sync_session(index, cx);
                        cx.notify();
                        return;
                    } else {
                        let resumable_existing = !self.sessions[index].state.side
                            && self.sessions[index].state.conversation_id.as_deref().is_some_and(|id| {
                                resumable_conversation(self.sessions[index].state.agent, &self.sessions[index].state.cwd, id)
                            });
                        if !resumable_existing {
                            self.sessions[index].state.add_system("Nothing to compact yet — send a message first.");
                            self.sync_session(index, cx);
                            cx.notify();
                            return;
                        }
                        let spec = self.sessions[index].state.restart_spec(&self.sessions[index].state.tab_id, None);
                        let slot = &mut self.sessions[index];
                        slot.pending_compact = Some(instructions.clone());
                        slot.state.busy = true;
                        slot.state.compacting = true;
                        slot.state.compact_reported = false;
                        slot.state.status = "Compacting…".to_string();
                        slot.state.add_system(engine::compact_start_notice(slot.state.agent, instructions.as_deref()));
                        self.sync_session(index, cx);
                        self.spawn_open(tab_id.to_string(), spec);
                        cx.notify();
                        return;
                    }
                }
                _ => {}
            }
            if let Some(effects) = self.sessions[index].state.run_own_command(&text, true) {
                if let Some(send_id) = self.sessions[index].state.pending_send.clone() {
                    self.arm_settle_timer(tab_id, send_id);
                }
                self.sync_session(index, cx);
                self.persist_ledger(index);
                self.execute_effects(tab_id, effects, cx);
                cx.notify();
                return;
            }
        }
        if e2e_chat_echo_enabled() {
            append_e2e_trace(&format!("sent:{text}"));
            if let Some(slot) = self.sessions.get_mut(index) {
                slot.state.set_started();
                slot.state.echo_user_with_images(&text, images);
                slot.state.push_assistant_delta(&format!(
                    "E2E echo received `{text}` through the real composer path."
                ));
                slot.state.finish_streaming(MessageStatus::Complete);
                slot.state.busy = false;
                slot.state.status = "Idle".to_string();
            }
            self.sync_session(index, cx);
            append_e2e_trace("rendered:assistant-echo");
            cx.notify();
            return;
        }
        if self.smoke {
            if let Some(slot) = self.sessions.get_mut(index) {
                slot.state.echo_user_with_images(&text, images);
                slot.state
                    .add_system("Smoke mode: no agent process was started.");
            }
            self.sync_session(index, cx);
            cx.notify();
            return;
        }
        let started = self.sessions[index].state.started;
        if !started {
            if self.sessions[index].opening {
                let slot = &mut self.sessions[index];
                let prepared = slot.state.prepare_outgoing(&text);
                let id = format!("q-open-{}", slot.state.queue.len() + 1);
                slot.state.queue.push(engine::QueueEntry {
                    id,
                    text: prepared,
                    images: images.to_vec(),
                });
                slot.state.sync_delivery_mirror();
                slot.view
                    .update(cx, |view, cx| view.set_reply_target(None, cx));
                self.sync_session(index, cx);
                self.persist_ledger(index);
                cx.notify();
                return;
            }
            let prepared = {
                let slot = &mut self.sessions[index];
                let prepared = slot.state.prepare_outgoing(&text);
                slot.state.echo_user_with_images(&prepared, images);
                slot.state.busy = true;
                slot.state.status = "Starting…".to_string();
                slot.pending_prompt = Some(prepared.clone());
                slot.pending_images = images.to_vec();
                prepared
            };
            let _ = prepared;
            self.sessions[index]
                .view
                .update(cx, |view, cx| view.set_reply_target(None, cx));
            self.sync_session(index, cx);
            let resumable_existing = !self.sessions[index].state.side
                && self.sessions[index]
                    .state
                    .conversation_id
                    .as_deref()
                    .is_some_and(|id| {
                        resumable_conversation(
                            self.sessions[index].state.agent,
                            &self.sessions[index].state.cwd,
                            id,
                        )
                    });
            let spec = if resumable_existing {
                let state = &self.sessions[index].state;
                state.restart_spec(&state.tab_id, None)
            } else {
                let new_session_id = new_session_id();
                if self.sessions[index].state.agent != AgentKind::Codex {
                    self.sessions[index].state.conversation_id = Some(new_session_id.clone());
                    self.sessions[index].state.session_file = None;
                }
                let state = &self.sessions[index].state;
                let base = super::session_rules::fresh_spec_from_state(
                    state,
                    &state.tab_id,
                    &new_session_id,
                );
                if state.side {
                    // `state.tab_id` already carries `-side-N`; build the side spec without
                    // double-appending `-side-N` (P0-1).
                    let mut side = side_spec(&base, state.side_ordinal, &new_session_id);
                    side.tab_id = state.tab_id.clone();
                    side
                } else {
                    base
                }
            };
            self.spawn_open(tab_id.to_string(), spec);
            cx.notify();
            return;
        }
        let effects = if images.is_empty() {
            self.sessions[index].state.send(&text)
        } else {
            self.sessions[index].state.send_with_images(&text, images)
        };
        self.sessions[index]
            .view
            .update(cx, |view, cx| view.set_reply_target(None, cx));
        if let Some(send_id) = self.sessions[index].state.pending_send.clone() {
            self.arm_settle_timer(tab_id, send_id);
        }
        self.sync_session(index, cx);
        self.persist_ledger(index);
        self.execute_effects(tab_id, effects, cx);
        cx.notify();
    }

    pub(super) fn answer_approval(&mut self, tab_id: &str, action: &ApprovalAction, cx: &mut Context<Self>) {
        let Some(index) = self.session_index(tab_id) else {
            return;
        };
        match self.sessions[index].state.resolve_approval(action) {
            Ok(effects) => {
                self.sync_session(index, cx);
                self.execute_effects(tab_id, effects, cx);
            }
            Err(error) => {
                self.sessions[index].state.add_system(error);
                self.sync_session(index, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn abort_session(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(slot_mut) = self.sessions.get_mut(index) else {
            return;
        };
        let tab_id = slot_mut.state.tab_id.clone();
        let effects = slot_mut.state.abort();
        self.sync_session(index, cx);
        self.execute_effects(&tab_id, effects, cx);
        cx.notify();
    }
    pub(super) fn queue_action(&mut self, action: QueueAction, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.active;
        let Some(tab_id) = self.active_slot().map(|s| s.state.tab_id.clone()) else {
            return;
        };
        let effects = match action {
            QueueAction::Pause => {
                self.sessions[index].state.pause_queue();
                Vec::new()
            }
            QueueAction::Resume => self.sessions[index].state.resume_queue(),
            QueueAction::Cancel(i) => {
                self.sessions[index].state.cancel_queued(i);
                Vec::new()
            }
            QueueAction::SendNow(i) => self.sessions[index].state.send_queued_now(i),
            QueueAction::MoveUp(i) => {
                if i > 0 {
                    self.sessions[index].state.move_queued(i, i - 1);
                }
                Vec::new()
            }
            QueueAction::MoveDown(i) => {
                let len = self.sessions[index].state.queue.len();
                if i + 1 < len {
                    self.sessions[index].state.move_queued(i, i + 1);
                }
                Vec::new()
            }
            QueueAction::StartEdit(i) => {
                if let Some(entry) = self.sessions[index].state.queue.get(i).cloned() {
                    self.queue_edit_index = Some(i);
                    let (text, reply) = parity::strip_for_edit(&entry.text);
                    self.sessions[index].state.reply_target = None;
                    let view = self.sessions[index].view.clone();
                    view.update(cx, |view, cx| {
                        view.set_reply_target(reply, cx);
                        view.set_composer_draft(text.as_ref(), window, cx);
                        let input = view.composer_input().clone();
                        input.update(cx, |input, cx| input.focus(window, cx));
                    });
                }
                Vec::new()
            }
        };
        self.sync_session(index, cx);
        self.persist_ledger(index);
        self.execute_effects(&tab_id, effects, cx);
        cx.notify();
    }
    pub(super) fn seed_models_for_state(&self, state: &mut ChatSessionState) -> bool {
        let peers: Vec<&ChatSessionState> = self.sessions.iter().map(|slot| &slot.state).collect();
        let cached = (!self.smoke)
            .then(|| cached_agent_models(state.agent))
            .flatten();
        seed_models_from_peer_or_cache(state, &peers, cached.as_deref())
    }

    pub(super) fn ensure_models(&mut self, index: usize, cx: &mut Context<Self>) {
        let handle = self.runtime.clone();
        let smoke = self.smoke;
        let tx = self.tx.clone();
        let Some(agent) = self.sessions.get(index).map(|slot| slot.state.agent) else {
            return;
        };
        if !self.sessions[index].state.models.is_empty() {
            if !smoke {
                record_cached_agent_models(agent, &self.sessions[index].state.models);
            }
            return;
        }
        let shared = self
            .sessions
            .iter()
            .enumerate()
            .find(|(idx, slot)| {
                *idx != index && slot.state.agent == agent && !slot.state.models.is_empty()
            })
            .map(|(_, slot)| slot.state.models.clone())
            .or_else(|| (!smoke).then(|| cached_agent_models(agent)).flatten());
        if let Some(models) = shared {
            self.sessions[index].state.set_models(models.clone());
            if !smoke {
                record_cached_agent_models(agent, &models);
            }
            self.sync_session(index, cx);
            return;
        }
        let Some(slot) = self.sessions.get_mut(index) else {
            return;
        };
        match slot.state.agent {
            AgentKind::Claude => slot.state.load_claude_follower_models(),
            AgentKind::Pi => {
                if smoke { return; }
                let Some(handle) = handle else { return; };
                handle.spawn_blocking(move || { let models = load_agent_models(AgentKind::Pi); record_cached_agent_models(AgentKind::Pi, &models); let _ = tx.send(BackendMessage::Models { agent: "pi".into(), models }); });
            }
            AgentKind::Codex => {
                if smoke { return; }
                let Some(handle) = handle else { return; };
                handle.spawn_blocking(move || { let models = load_agent_models(AgentKind::Codex); record_cached_agent_models(AgentKind::Codex, &models); let _ = tx.send(BackendMessage::Models { agent: "codex".into(), models }); });
            }
        }
    }

    pub(super) fn apply_model_choice(&mut self, provider: Option<String>, id: String, cx: &mut Context<Self>) {
        let index = self
            .picker_tab_id
            .as_deref()
            .and_then(|id| self.sessions.iter().position(|s| s.state.tab_id == id))
            .unwrap_or(self.active);
        let Some(tab_id) = self.sessions.get(index).map(|s| s.state.tab_id.clone()) else {
            return;
        };
        self.picker = None;
        self.picker_anchor = None;
        self.picker_tab_id = None;
        if self.smoke {
            self.sessions[index].state.model = Some(id);
            self.sync_session(index, cx);
            cx.notify();
            return;
        }
        let effects = self.sessions[index].state.change_model(provider, &id);
        self.sync_session(index, cx);
        self.execute_effects(&tab_id, effects, cx);
        cx.notify();
    }

    pub(super) fn apply_permission_choice(&mut self, mode: ChatPermission, cx: &mut Context<Self>) {
        let index = self
            .picker_tab_id
            .as_deref()
            .and_then(|id| self.sessions.iter().position(|s| s.state.tab_id == id))
            .unwrap_or(self.active);
        let Some(tab_id) = self.sessions.get(index).map(|s| s.state.tab_id.clone()) else {
            return;
        };
        self.picker = None;
        self.picker_anchor = None;
        self.picker_tab_id = None;
        if self.smoke {
            self.sessions[index].state.permission = mode;
            self.sync_session(index, cx);
            cx.notify();
            return;
        }
        let effects = self.sessions[index].state.change_permission(mode);
        self.sync_session(index, cx);
        self.execute_effects(&tab_id, effects, cx);
        cx.notify();
    }

    pub(super) fn apply_effort_choice(&mut self, level: String, cx: &mut Context<Self>) {
        let index = self
            .picker_tab_id
            .as_deref()
            .and_then(|id| self.sessions.iter().position(|s| s.state.tab_id == id))
            .unwrap_or(self.active);
        let Some(tab_id) = self.sessions.get(index).map(|s| s.state.tab_id.clone()) else {
            return;
        };
        self.picker = None;
        self.picker_anchor = None;
        self.picker_tab_id = None;
        if self.smoke {
            self.sessions[index].state.effort = Some(level);
            self.sync_session(index, cx);
            cx.notify();
            return;
        }
        let effects = if self.sessions[index].state.agent == AgentKind::Pi {
            self.sessions[index].state.set_thinking_level(&level)
        } else {
            self.sessions[index].state.change_effort(&level)
        };
        self.sync_session(index, cx);
        self.execute_effects(&tab_id, effects, cx);
        cx.notify();
    }

    pub(super) fn mcp_do_action(&mut self, action: McpAction, cx: &mut Context<Self>) {
        let index = self.active;
        let Some(tab_id) = self.sessions.get(index).map(|s| s.state.tab_id.clone()) else {
            return;
        };
        if self.smoke {
            return;
        }
        let effects = self.sessions[index].state.mcp_action(action);
        self.sync_session(index, cx);
        self.execute_effects(&tab_id, effects, cx);
        cx.notify();
    }

    pub(super) fn insert_skill_command(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.active;
        if let Some(slot) = self.sessions.get_mut(index) {
            slot.view.update(cx, |view, cx| {
                view.insert_composer_text(command, window, cx);
            });
        }
        self.cap_open = false;
        cx.notify();
    }

    /// `/resume`: list this folder's past sessions for the active agent and
    /// open a picker. Mirrors 0.9.9 `openResume` (own command, never sent to
    /// the agent as prose).
    pub(super) fn open_resume_picker(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let Some(index) = self.session_index(tab_id) else {
            return;
        };
        let bot_picker = self.sessions[index]
            .state
            .bot_id
            .clone()
            .and_then(|bot_id| {
                self.bot_history_entries(&bot_id, cx).map(|entries| {
                    resume_picker_for_bot(tab_id, &bot_id, self.sessions[index].state.agent, entries)
                })
            });
        if bot_picker.is_none() && self.sessions[index].state.busy {
            self.sessions[index].state.add_system(
                "Wait for this turn to finish, or press Stop, before resuming another session.",
            );
            self.sync_session(index, cx);
            cx.notify();
            return;
        }
        let picker = bot_picker.unwrap_or_else(|| {
            resume_picker_for(
                tab_id,
                &self.sessions[index].state,
                &mt_core::paths::home_dir(),
            )
        });
        self.picker = None;
        self.picker_anchor = None;
        self.picker_tab_id = None;
        self.cap_open = false;
        self.resume_picker = Some(picker);
        cx.notify();
    }

    /// The toolbar's history button: `/resume` for the active tab, so the
    /// picker lists this folder's past sessions for the agent it is running.
    pub(super) fn open_resume_picker_for_active(&mut self, cx: &mut Context<Self>) {
        let Some(tab_id) = self.active_slot().map(|slot| slot.state.tab_id.clone()) else {
            return;
        };
        self.open_resume_picker(&tab_id, cx);
    }

    /// `/mcp`: open the merged MCP + skills panel for `tab_id`. A typed
    /// command has no click to hang the popover off, so the next render
    /// anchors it at the pointer.
    pub(super) fn open_capabilities(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        self.cap_open = true;
        self.cap_anchor = None;
        self.cap_tab_id = Some(tab_id.to_string());
        self.picker = None;
        self.picker_anchor = None;
        self.picker_tab_id = None;
        self.refresh_mcp(cx);
        cx.notify();
    }

    /// Toggle the MCP/skills popover that hangs off the toolbar's capability pill.
    pub(super) fn toggle_capabilities(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab_id = self
            .active_slot()
            .map(|slot| slot.state.tab_id.clone())
            .unwrap_or_default();
        if self.dismissed_cap.take() == Some(tab_id) {
            cx.notify();
            return;
        }
        self.cap_open = !self.cap_open;
        self.cap_anchor = if self.cap_open {
            let pos = window.mouse_position();
            Some((pos.x.as_f32().round() as i32, pos.y.as_f32().round() as i32))
        } else {
            None
        };
        self.cap_tab_id = if self.cap_open {
            self.active_slot().map(|slot| slot.state.tab_id.clone())
        } else {
            None
        };
        if self.cap_open {
            self.picker = None;
            self.picker_anchor = None;
            self.picker_tab_id = None;
            // Opening the merged panel reads MCP status, the way opening the
            // old MCP side panel did.
            self.refresh_mcp(cx);
        }
        cx.notify();
    }

    pub(super) fn close_resume_picker(&mut self, cx: &mut Context<Self>) {
        self.resume_picker = None;
        cx.notify();
    }

    /// Activate the chosen History row: Bot threads open as their own thread
    /// tab, while regular chats resume inside the current tab.
    pub(super) fn activate_resume_picker_item(
        &mut self,
        tab_id: &str,
        session_id: &str,
        session_path: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(bot_id) = self.resume_picker.as_ref().and_then(|p| p.bot_id.clone()) {
            self.resume_picker = None;
            if session_id != tab_id {
                cx.emit(ChatWorkspaceEvent::OpenBotThread {
                    bot_id,
                    thread_id: session_id.to_string(),
                });
            }
            cx.notify();
            return;
        }
        self.resume_into_session(tab_id, session_id, session_path, cx);
    }

    /// Switch the current tab to a picked past session (0.9.9 `resumeInto`):
    /// Pi switches the live process, Claude/Codex restart or resume their
    /// thread, and all three replay the on-disk transcript.
    pub(super) fn resume_into_session(
        &mut self,
        tab_id: &str,
        session_id: &str,
        session_path: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.session_index(tab_id) else {
            return;
        };
        if self.sessions[index].state.busy {
            self.sessions[index].state.add_system(
                "Wait for this turn to finish, or press Stop, before resuming another session.",
            );
            self.sync_session(index, cx);
            self.resume_picker = None;
            cx.notify();
            return;
        }
        if self.sessions[index].state.conversation_id.as_deref() == Some(session_id) {
            self.resume_picker = None;
            cx.notify();
            return;
        }
        let picked_title = self
            .resume_picker
            .as_ref()
            .and_then(|picker| picker.sessions.iter().find(|s| s.id == session_id))
            .map(|session| session.title.clone());
        let fixed_main = self.sessions[index].bot_is_main;
        let title_changed = !fixed_main
            && self.sessions[index]
                .state
                .apply_resume_title(picked_title.as_deref());
        let agent = self.sessions[index].state.agent;
        if agent == AgentKind::Pi && self.sessions[index].state.is_live() {
            let effects = self.sessions[index]
                .state
                .resume_pi_session(session_id, session_path);
            self.sync_session(index, cx);
            self.execute_effects(tab_id, effects, cx);
        } else if agent == AgentKind::Codex && self.sessions[index].state.is_live() {
            let effects = self.sessions[index].state.resume_codex_thread(session_id);
            self.sync_session(index, cx);
            self.execute_effects(tab_id, effects, cx);
        } else {
            self.sessions[index]
                .state
                .apply_resume_target(session_id, (agent == AgentKind::Pi).then_some(session_path));
            let spec = if agent == AgentKind::Pi {
                self.sessions[index]
                    .state
                    .restart_spec_with_session_file(tab_id, session_path)
            } else {
                self.sessions[index]
                    .state
                    .restart_spec(tab_id, Some(session_id))
            };
            self.sync_session(index, cx);
            self.spawn_restart(tab_id, spec);
        }
        if title_changed {
            if self.sessions[index].state.bot_id.is_some() {
                if let Some(event) = Self::bot_binding_event(&self.sessions[index]) {
                    cx.emit(event);
                }
            } else {
                cx.emit(ChatWorkspaceEvent::SessionsChanged);
            }
        }
        self.resume_picker = None;
        cx.notify();
    }
    fn notify_session_system(&mut self, index: usize, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.sessions[index].state.add_system(msg);
        self.sync_session(index, cx);
        cx.notify();
    }

    fn user_row_context(
        messages: &[ChatMessage],
        prompt_index: usize,
    ) -> (String, usize, Vec<(Option<String>, Option<String>)>) {
        let visible = |m: &ChatMessage| mt_gpui_chat::model::reply::strip_reply(&m.text).trim().to_string();
        let prompt_text = visible(&messages[prompt_index]);
        let user_pos = messages[..prompt_index].iter().filter(|m| m.role == Role::User).count();
        let rows = messages
            .iter()
            .filter(|m| m.role == Role::User)
            .map(|m| (m.id.clone(), Some(visible(m))))
            .collect();
        (prompt_text, user_pos, rows)
    }

    fn pi_branch_fork_entries(cwd: &str, conv: &str) -> Vec<ForkMessage> {
        mt_core::pi_session::branch_digest(cwd, conv)
            .get("entries")
            .and_then(|v| v.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|e| {
                        let entry_id = e.get("id")?.as_str()?.to_string();
                        let text = e.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string();
                        Some(ForkMessage { entry_id, text })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn fork_from_row(&mut self, tab_id: &str, message_index: usize, cx: &mut Context<Self>) {
        let Some(index) = self.session_index(tab_id).filter(|_| !self.smoke) else {
            return;
        };
        let messages = self.sessions[index].state.messages.clone();
        if message_index >= messages.len() {
            return;
        }
        let Some(prompt_index) = (0..=message_index).rev().find(|i| messages[*i].role == Role::User) else {
            self.notify_session_system(index, "No question found before this reply; cannot fork.", cx);
            return;
        };
        let (prompt_text, user_pos, rows) = Self::user_row_context(&messages, prompt_index);
        let (agent, cwd, conv) = (
            self.sessions[index].state.agent,
            self.sessions[index].state.cwd.clone(),
            self.sessions[index].state.conversation_id.clone(),
        );
        let title = format!("{} fork", self.sessions[index].state.header_title());
        match agent {
            AgentKind::Pi => {
                let Some(conv) = conv else {
                    self.notify_session_system(index, "Could not find the fork point for this reply.", cx);
                    return;
                };
                let entries = Self::pi_branch_fork_entries(&cwd, &conv);
                let Some(point) = resolve_fork_point(&entries, &rows, user_pos) else {
                    self.notify_session_system(index, "Could not find the fork point for this reply.", cx);
                    return;
                };
                let new_id = new_session_id();
                match self.sessions[index].state.fork_target_pi(&conv, &point.entry_id, &prompt_text, &new_id) {
                    Ok(target) => {
                        self.record_fork_parent(index, target.session_id());
                        self.pending_forks.push(ChatForkRequest { target, title });
                    }
                    Err(error) => {
                        self.sessions[index].state.add_system(error);
                        self.sync_session(index, cx);
                    }
                }
            }
            AgentKind::Claude => {
                if conv.is_none() {
                    self.notify_session_system(index, "Forking a reply needs a saved session.", cx);
                    return;
                }
                let home = mt_core::paths::home_dir();
                let row_id = messages[prompt_index].id.clone().unwrap_or_default();
                let texts: Vec<String> = rows.iter().map(|(_, t)| t.clone().unwrap_or_default()).collect();
                let new_id = new_session_id();
                match self.sessions[index].state.fork_target_claude(&home, &row_id, &texts, user_pos, &new_id, &prompt_text) {
                    Ok(target) => {
                        self.record_fork_parent(index, target.session_id());
                        self.pending_forks.push(ChatForkRequest { target, title });
                    }
                    Err(error) => {
                        self.sessions[index].state.add_system(error);
                        self.sync_session(index, cx);
                    }
                }
            }
            AgentKind::Codex => {
                let raw_id = messages[prompt_index].id.clone().unwrap_or_default();
                let Some(turn_id) = self.sessions[index].state.codex_turn_id_for(Some(&raw_id), Some(user_pos)) else {
                    self.notify_session_system(index, mt_gpui_chat::model::rewind::codex_missing_turn_notice(false), cx);
                    return;
                };
                let effects = self.sessions[index].state.start_codex_fork(&turn_id, &prompt_text);
                self.sync_session(index, cx);
                self.execute_effects(tab_id, effects, cx);
            }
        }
        cx.notify();
    }

    fn rewind_to_row(&mut self, tab_id: &str, message_index: usize, cx: &mut Context<Self>) {
        let Some(index) = self.session_index(tab_id).filter(|_| !self.smoke) else {
            return;
        };
        let messages = self.sessions[index].state.messages.clone();
        let Some(message) = messages.get(message_index) else {
            return;
        };
        if message.role != Role::User {
            self.notify_session_system(index, "Rewind works on a user message.", cx);
            return;
        }
        if self.sessions[index].state.busy {
            self.notify_session_system(index, "Wait for this turn to finish before rewinding.", cx);
            return;
        }
        let (prompt_text, user_pos, rows) = Self::user_row_context(&messages, message_index);
        let (agent, cwd, conv) = (
            self.sessions[index].state.agent,
            self.sessions[index].state.cwd.clone(),
            self.sessions[index].state.conversation_id.clone(),
        );
        match agent {
            AgentKind::Pi => {
                let Some(conv) = conv else {
                    self.notify_session_system(index, "This session cannot be rewound yet.", cx);
                    return;
                };
                let entries = Self::pi_branch_fork_entries(&cwd, &conv);
                let Some(point) = resolve_fork_point(&entries, &rows, user_pos) else {
                    self.notify_session_system(index, "Could not find the fork point for this message.", cx);
                    return;
                };
                let effects = self.sessions[index].state.rewind_pi(&point.entry_id, &prompt_text);
                self.sync_session(index, cx);
                self.execute_effects(tab_id, effects, cx);
            }
            AgentKind::Claude => {
                let Some(conv) = conv else {
                    self.notify_session_system(index, "This session cannot be rewound yet.", cx);
                    return;
                };
                let home = mt_core::paths::home_dir();
                let row_id = messages[message_index].id.clone().unwrap_or_default();
                let texts: Vec<String> = rows.iter().map(|(_, t)| t.clone().unwrap_or_default()).collect();
                let new_id = new_session_id();
                match mt_core::chat::rewind_claude_transcript(&home, &cwd, &conv, &row_id, &new_id, &texts, user_pos) {
                    Ok(_) => {
                        self.sessions[index].state.apply_claude_rewind(&new_id, &prompt_text, None);
                        let spec = self.sessions[index].state.restart_spec(tab_id, None);
                        self.sync_session(index, cx);
                        self.spawn_restart(tab_id, spec);
                    }
                    Err(error) => {
                        self.sessions[index].state.add_system(format!("Rewind failed: {error}"));
                        self.sync_session(index, cx);
                    }
                }
            }
            AgentKind::Codex => {
                let raw_id = messages[message_index].id.clone().unwrap_or_default();
                let Some(turn_id) = self.sessions[index].state.codex_turn_id_for(Some(&raw_id), Some(user_pos)) else {
                    self.notify_session_system(index, mt_gpui_chat::model::rewind::codex_missing_turn_notice(true), cx);
                    return;
                };
                let drop_count = messages[message_index..].iter().filter(|m| m.role == Role::User).count().max(1);
                let effects = self.sessions[index].state.rewind_codex(&turn_id, drop_count, &prompt_text);
                self.sync_session(index, cx);
                self.execute_effects(tab_id, effects, cx);
            }
        }
        cx.notify();
    }
    pub(super) fn retry_delivery_attempt(
        &mut self,
        tab_id: &str,
        id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.session_index(tab_id) {
            self.sessions[index].state.delivery.dismiss(id);
            self.persist_ledger(index);
        }
        self.send_submission(tab_id, text, &[], cx);
    }

    pub(super) fn resume_held_rows(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let Some(index) = self.session_index(tab_id) else {
            return;
        };
        let held = self.sessions[index].state.take_all_held();
        self.persist_ledger(index);
        for row in held {
            self.send_submission(tab_id, &row.text, &row.images, cx);
        }
        cx.notify();
    }

    pub(super) fn send_one_held_row(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let Some(index) = self.session_index(tab_id) else {
            return;
        };
        if let Some(row) = self.sessions[index].state.take_held_one() {
            self.persist_ledger(index);
            self.send_submission(tab_id, &row.text, &row.images, cx);
        }
        cx.notify();
    }

    pub(super) fn discard_held_rows(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        if let Some(index) = self.session_index(tab_id) {
            self.sessions[index].state.discard_held();
            self.sync_session(index, cx);
            self.persist_ledger(index);
        }
        cx.notify();
    }

    pub(super) fn dismiss_delivery_attempt(&mut self, tab_id: &str, id: &str, cx: &mut Context<Self>) {
        if let Some(index) = self.session_index(tab_id) {
            self.sessions[index].state.delivery.dismiss(id);
            self.sync_session(index, cx);
            self.persist_ledger(index);
        }
        cx.notify();
    }

    pub(super) fn drop_held_row(&mut self, tab_id: &str, id: &str, cx: &mut Context<Self>) {
        if let Some(index) = self.session_index(tab_id) {
            self.sessions[index].state.delivery.drop_held(id);
            if self.sessions[index].state.delivery.held().is_empty() {
                self.sessions[index].state.delivery.set_pause(None);
                self.sessions[index].state.queue_paused = false;
            }
            self.sync_session(index, cx);
            self.persist_ledger(index);
        }
        cx.notify();
    }

    pub(super) fn steer_queued_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(slot) = self.sessions.get_mut(self.active) else {
            return;
        };
        if index >= slot.state.queue.len() {
            return;
        }
        let tab_id = slot.state.tab_id.clone();
        let effects = slot.state.steer_queued(index);
        if let Some(send_id) = slot.state.pending_send.clone() {
            self.arm_settle_timer(&tab_id, send_id);
        }
        self.sync_session(self.active, cx);
        self.persist_ledger(self.active);
        self.execute_effects(&tab_id, effects, cx);
        cx.notify();
    }
}
