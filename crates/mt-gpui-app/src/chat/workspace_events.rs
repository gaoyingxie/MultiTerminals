//! View/backend event handling, snapshot sync, effect execution and process spawning for [`ChatWorkspace`].

use super::*;

/// Apply a snapshot diff to the GPUI `ChatView`. The pure `apply_snapshot` in
/// `engine` mirrors this for tests.
fn apply_diff_to_chat_view(
    view: &mut ChatView,
    diff: &ViewDiff,
    patch: Option<(usize, Vec<mt_gpui_chat::view::ChatMessage>)>,
    next_approval: Option<Option<mt_gpui_chat::model::approval::TuiPermissionPrompt>>,
    next_background_tasks: Option<Vec<ChatBackgroundTask>>,
    next_task_dock: Option<Option<mt_gpui_chat::model::task_dock::TaskSnapshot>>,
    cx: &mut Context<ChatView>,
) {
    match &diff.messages {
        MessageDiff::Same => {}
        MessageDiff::Append(delta) => view.push_text(delta, cx),
        MessageDiff::Replace => {
            if let Some((prefix, tail)) = patch {
                if prefix == 0 {
                    view.set_messages(tail, cx);
                } else {
                    view.patch_messages(prefix, tail, cx);
                }
            }
        }
    }
    if let Some(busy) = diff.busy_changed {
        view.set_busy(busy, cx);
    }
    if let Some(approval) = next_approval {
        view.set_approval(approval, cx);
    }
    if let Some(tasks) = next_background_tasks {
        view.set_background_tasks(tasks, cx);
    }
    if let Some(dock) = next_task_dock {
        view.set_task_dock(dock, cx);
    }
}

impl ChatWorkspace {
    /// Recompute the diff for one session, apply it to its `ChatView` and store
    /// the new snapshot. Mirrors the pure `apply_snapshot` used in tests.
    pub(super) fn sync_session(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(slot) = self.sessions.get_mut(index) else {
            return;
        };
        let diff = plan_view_diff_for_state(&slot.snapshot, &slot.state);
        let was_busy = slot.snapshot.busy;
        let had_approval = slot.snapshot.approval.is_some();
        let next_busy = slot.state.busy;
        let next_has_approval = slot.state.approval.is_some();
        let done = was_busy
            && !next_busy
            && !next_has_approval
            && slot.state.started
            && slot.state.exited.is_none()
            && slot.state.error.is_none();
        let approval_arrived = !had_approval && next_has_approval;
        let tab_id = slot.state.tab_id.clone();
        let title = slot.state.header_title();
        let agent_label = slot.state.agent.label();
        let is_bot = slot.state.bot_id.is_some();
        let is_persisted = super::workspace_sessions::chat_slot_is_persisted(&slot.state, slot.worker_id.as_deref(), slot.workflow_step);
        let title_changed = (slot.state.title.as_str(), slot.state.title_auto) != (slot.last_synced_title.0.as_str(), slot.last_synced_title.1);
        if title_changed { slot.last_synced_title = (slot.state.title.clone(), slot.state.title_auto); }
        let (bot_activity, next_activity) = bot_activity_transition(
            slot.state.bot_id.as_deref(),
            &slot.state.tab_id,
            slot.last_bot_activity,
            next_busy,
            next_has_approval,
        );
        slot.last_bot_activity = next_activity;
        if !diff.is_noop() {
            let patch = match &diff.messages {
                MessageDiff::Same => None,
                MessageDiff::Append(delta) => {
                    if let Some(last) = slot.snapshot.messages.last_mut() {
                        last.text.push_str(delta);
                        last.status = mt_gpui_chat::view::state::MessageStatus::Streaming;
                    }
                    None
                }
                MessageDiff::Replace => {
                    let prefix = common_message_prefix(&slot.snapshot.messages, &slot.state.messages);
                    let tail = slot.state.messages[prefix..].to_vec();
                    slot.snapshot.messages.truncate(prefix);
                    slot.snapshot.messages.extend_from_slice(&tail);
                    Some((prefix, tail))
                }
            };
            if let Some(busy) = diff.busy_changed {
                slot.snapshot.busy = busy;
            }
            let next_approval = diff.approval_changed.then(|| {
                let prompt = slot.state.approval.as_ref().map(|a| a.prompt.clone());
                slot.snapshot.approval = prompt.clone();
                prompt
            });
            let next_bg = diff.background_tasks_changed.then(|| {
                let tasks = slot.state.background_tasks.clone();
                slot.snapshot.background_tasks = tasks.clone();
                tasks
            });
            let next_dock = diff.task_dock_changed.then(|| {
                let dock = slot.state.task_dock.current();
                slot.snapshot.task_dock = dock.clone();
                dock
            });
            slot.view.update(cx, |view, cx| {
                apply_diff_to_chat_view(
                    view,
                    &diff,
                    patch,
                    next_approval,
                    next_bg,
                    next_dock,
                    cx,
                );
            });
        }
        if title_changed && is_bot {
            if let Some(event) = Self::bot_binding_event(&self.sessions[index]) { cx.emit(event); }
        } else if title_changed && is_persisted {
            cx.emit(ChatWorkspaceEvent::SessionsChanged);
        }
        if let Some(event) = bot_activity {
            self.bot_thread_activities.push(event);
        }
        if done && !is_bot {
            // Bot-bound threads notify through the Bots view's thread activity
            // (bot:<id> attention key), so the generic chat Done notice is
            // suppressed there to avoid a duplicate OS notification.
            cx.emit(ChatWorkspaceEvent::Attention {
                tab_id: tab_id.clone(),
                kind: NotifyKind::Done,
                title: title.clone(),
                body: format!("{agent_label} finished a turn."),
            });
        }
        if approval_arrived && !is_bot {
            cx.emit(ChatWorkspaceEvent::Attention {
                tab_id,
                kind: NotifyKind::NeedsInput,
                title,
                body: "Waiting for your approval.".to_string(),
            });
        }
        let commands = self.sessions[index].state.available_commands(true);
        let live_commands = self.sessions[index].state.started
            || self.sessions[index].state.agent == AgentKind::Claude
            || (self.sessions[index].state.agent == AgentKind::Pi
                && !commands.is_empty());
        let file_cwd = self.sessions[index].state.cwd.clone();
        let cached_files = if self.sessions[index].file_index_cwd.as_deref()
            != Some(file_cwd.as_str())
        {
            if let Some(files) = self.file_index_cache.get(&file_cwd).cloned() {
                self.sessions[index].file_index_cwd = Some(file_cwd.clone());
                Some(files)
            } else {
                if !file_cwd.trim().is_empty()
                    && !self.smoke
                    && self.file_index_inflight.insert(file_cwd.clone())
                {
                    if let Some(handle) = self.runtime.clone() {
                        let tx = self.tx.clone();
                        let cwd = file_cwd.clone();
                        handle.spawn_blocking(move || {
                            let files = mt_core::chat::list_files(std::path::Path::new(&cwd), 2000);
                            let _ = tx.send(BackendMessage::FileIndex { cwd, files });
                        });
                    } else {
                        self.file_index_inflight.remove(&file_cwd);
                    }
                }
                None
            }
        } else {
            None
        };
        if self.sessions[index].state.pending_composer.is_none() {
            let composer = self.sessions[index].view.read(cx).draft_storage_text(cx);
            self.sessions[index].state.composer_text = composer.clone();
            self.sessions[index].state.drafts.set_current(&composer);
        }
        let draft_tabs = self.sessions[index].state.drafts.tabs().to_vec();
        let draft_index = self.sessions[index].state.drafts.index();
        let archived = self.sessions[index].state.archived;
        let composer_controls = composer_controls_for(&self.sessions[index].state);
        let startup_card = startup_card_for_session(&self.sessions[index].state);
        let home = mt_core::paths::home_dir();
        self.sessions[index].view.update(cx, |view, cx| {
            view.set_commands(commands, live_commands);
            view.set_cwd(file_cwd.as_str(), cx);
            view.set_home(Some(home), cx);
            view.set_drafts(draft_tabs, draft_index, cx);
            view.set_read_only(archived, cx);
            if let Some(files) = cached_files {
                view.set_file_index(files);
            }
            view.set_composer_controls(composer_controls, cx);
            view.set_startup_card(startup_card, cx);
        });
        if let Some(url) = self.sessions[index].state.pending_open_url.take() {
            cx.emit(ChatWorkspaceEvent::OpenLink(url));
        }
        if let Some(target) = self.sessions[index].state.pending_fork.take() {
            let title = format!("{} fork", self.sessions[index].state.header_title());
            self.record_fork_parent(index, target.session_id());
            self.pending_forks.push(ChatForkRequest { target, title });
        }
        if self.sessions[index].state.pending_history_replay {
            self.sessions[index].state.pending_history_replay = false;
            if let Some(conv) = self.sessions[index].state.conversation_id.clone() {
                if self.sessions[index].state.agent != AgentKind::Codex {
                    self.spawn_history_restore(index, conv, cx);
                }
            }
        }
        if self.sessions[index].state.needs_pi_stats_refresh {
            self.sessions[index].state.needs_pi_stats_refresh = false;
            if self.sessions[index].state.agent == AgentKind::Pi
                && self.sessions[index].state.is_live()
            {
                let req_id = self.sessions[index].state.next_id("stats");
                let tab = self.sessions[index].state.tab_id.clone();
                let line = mt_gpui_chat::model::protocol::pi_get_session_stats_line(&req_id);
                self.spawn_send_line(&tab, line);
            }
        }
        let (meter, measured) = self.sessions[index].state.context_meter();
        let cache_hit_rate = self.sessions[index].state.cache_hit_rate();
        let closed = self.sessions[index].state.exited.is_some();
        let following = self.sessions[index].state.following_terminal();
        let hint_bar = self.sessions[index].state.hint_bar.clone();
        self.sessions[index].view.update(cx, |view, cx| {
            view.set_context_meter(meter.tokens, meter.window, meter.percent, measured, cache_hit_rate, cx);
            view.set_tps(self.sessions[index].state.tps(), cx);
            view.set_connection_closed(closed, cx);
            view.set_following_terminal(following, cx);
            view.set_hint_bar(hint_bar, cx);
        });
        // At-rest `/` catalog: ask once per directory, only before a pi process is live.
        let ask_at_rest = self.sessions[index].state.agent == AgentKind::Pi
            && !self.sessions[index].state.started
            && !self.smoke
            && self.sessions[index].state.reported_commands.is_empty()
            && self.sessions[index].state.at_rest.should_ask(&file_cwd);
        if ask_at_rest {
            if let Some(handle) = self.runtime.clone() {
                let tx = self.tx.clone();
                let cwd = file_cwd.clone();
                handle.spawn_blocking(move || {
                    let result = mt_core::pi_at_rest::commands(&cwd).map(|rows| {
                        rows.into_iter()
                            .filter_map(|row| serde_json::to_value(row).ok())
                            .collect::<Vec<_>>()
                    });
                    let _ = tx.send(BackendMessage::AtRest { cwd, result });
                });
            }
        }
        self.sync_queue_panel(index, cx);
    }

    pub(super) fn persist_ledger(&mut self, index: usize) {
        let Some(slot) = self.sessions.get_mut(index) else { return; };
        let value = slot.state.delivery_ledger_json().unwrap_or(serde_json::Value::Null);
        if slot.last_persisted_ledger.as_ref() == Some(&value) { return; }
        let tab_id = slot.state.tab_id.clone();
        match mt_core::chat_delivery::write(&tab_id, &value) {
            Ok(()) => slot.last_persisted_ledger = Some(value),
            Err(error) => mt_core::log::log("chat", "delivery ledger write failed", Some(&error)),
        }
    }

    pub(super) fn proven_ids_for(state: &ChatSessionState, home: &str) -> std::collections::HashSet<String> {
        let mut ids = std::collections::HashSet::new();
        let Some(conv) = state.conversation_id.as_deref() else {
            return ids;
        };
        match state.agent {
            AgentKind::Claude => {
                if let Some(path) =
                    mt_core::agent_session::transcript_path_for(home, &state.cwd, conv)
                {
                    if let Some(text) =
                        mt_core::chat::read_transcript(std::path::Path::new(&path))
                    {
                        ids.extend(mt_gpui_chat::model::delivery::claude_transcript_ids(&text));
                    }
                }
            }
            AgentKind::Codex => {
                let codex_home = mt_core::codex_session::codex_home(home);
                if let Some(text) =
                    mt_core::codex_session::codex_transcript(&codex_home, conv)
                {
                    ids.extend(mt_gpui_chat::model::delivery::codex_rollout_ids(&text));
                }
            }
            AgentKind::Pi => {}
        }
        ids
    }
    pub(super) fn handle_view_event(
        &mut self,
        tab_id: &str,
        event: &ChatViewEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            ChatViewEvent::Send(text) => {
                self.send_submission(tab_id, text, &[], cx);
            }
            ChatViewEvent::SendWithImages { text, images } => {
                self.send_submission(tab_id, text, images, cx);
            }
            ChatViewEvent::Approval(action) => {
                self.answer_approval(tab_id, action, cx);
            }
            ChatViewEvent::OpenVisual { file, title } => {
                self.open_visual_preview(file, title, cx);
            }
            ChatViewEvent::OpenLink { url } => {
                cx.emit(ChatWorkspaceEvent::OpenLink(url.clone()));
            }
            ChatViewEvent::OpenFile { path, line, column } => {
                cx.emit(ChatWorkspaceEvent::OpenFile {
                    path: path.clone(),
                    line: *line,
                    column: *column,
                });
            }
            ChatViewEvent::OpenFileMenu {
                path,
                line,
                column,
                x,
                y,
                ctrl,
                shift,
            } => {
                cx.emit(ChatWorkspaceEvent::OpenFileMenu {
                    path: path.clone(),
                    line: *line,
                    column: *column,
                    x: *x,
                    y: *y,
                    ctrl: *ctrl,
                    shift: *shift,
                });
            }
            ChatViewEvent::StopSubagent { id } => {
                self.stop_subagent(tab_id, id, cx);
            }
            ChatViewEvent::Fork { message_index } => {
                self.fork_from_row(tab_id, *message_index, cx);
            }
            ChatViewEvent::Rewind { message_index } => {
                self.request_rewind(tab_id, *message_index, cx);
            }
            ChatViewEvent::CopyText(text) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
            }
            ChatViewEvent::OpenTerminal => {
                self.open_terminal_requests.push(tab_id.to_string());
                cx.notify();
            }
            ChatViewEvent::SelectDraft(index) => {
                if let Some(session_index) = self.prepare_draft_change(tab_id, cx) {
                    self.sessions[session_index].state.select_draft(*index);
                    self.after_draft_change(session_index, cx);
                }
            }
            ChatViewEvent::AddDraft => {
                if let Some(session_index) = self.prepare_draft_change(tab_id, cx) {
                    if self.sessions[session_index].state.add_draft() {
                        self.after_draft_change(session_index, cx);
                    } else {
                        let view = self.sessions[session_index].view.clone();
                        view.update(cx, |view, cx| {
                            view.set_notice("At most 20 drafts are kept.", cx);
                        });
                    }
                }
            }
            ChatViewEvent::CloseDraft(index) => {
                if let Some(session_index) = self.prepare_draft_change(tab_id, cx) {
                    if self.sessions[session_index].state.close_draft(*index) {
                        self.after_draft_change(session_index, cx);
                    }
                }
            }
            ChatViewEvent::OpenPicker { kind, x, y } => {
                let target = match kind {
                    ComposerPickerKind::Model => PickerMenu::Model,
                    ComposerPickerKind::Thinking => PickerMenu::Thinking,
                    ComposerPickerKind::Effort => PickerMenu::Effort,
                    ComposerPickerKind::Permission => PickerMenu::Permission,
                };
                apply_picker_toggle(&mut PickerToggle {
                    picker: &mut self.picker,
                    picker_anchor: &mut self.picker_anchor,
                    picker_tab_id: &mut self.picker_tab_id,
                    cap_open: &mut self.cap_open,
                    cap_anchor: &mut self.cap_anchor,
                    cap_tab_id: &mut self.cap_tab_id,
                    dismissed_picker: &mut self.dismissed_picker,
                    target,
                    tab_id,
                    x: *x,
                    y: *y,
                });
                if target == PickerMenu::Model {
                    if let Some(index) = self.session_index(tab_id) {
                        if self.sessions[index].state.models.is_empty() {
                            self.ensure_models(index, cx);
                        }
                    }
                }
                cx.notify();
            }
            ChatViewEvent::Reopen => {
                if let Some(index) = self.session_index(tab_id) {
                    let spec = self.sessions[index].state.restart_spec(tab_id, None);
                    self.sessions[index].state.exited = None;
                    self.sessions[index].state.error = None;
                    self.sessions[index].state.status = "Starting…".to_string();
                    self.sessions[index].opening = true;
                    let view = self.sessions[index].view.clone();
                    view.update(cx, |v, cx| {
                        v.set_connection_closed(false, cx);
                    });
                    self.spawn_open(tab_id.to_string(), spec);
                    cx.notify();
                }
            }
            ChatViewEvent::HintAction { id } => {
                if let Some(index) = self.session_index(tab_id) {
                    if let Some(perm_str) = id.strip_prefix("permission:") {
                        if let Some(perm) = ChatPermission::parse(perm_str) {
                            let effects = self.sessions[index].state.change_permission(perm);
                            self.sessions[index].state.hint_bar = None;
                            self.sync_session(index, cx);
                            self.execute_effects(tab_id, effects, cx);
                            cx.notify();
                        }
                    }
                }
            }
            ChatViewEvent::HintDismiss => {
                if let Some(index) = self.session_index(tab_id) {
                    self.sessions[index].state.hint_bar = None;
                    self.sessions[index].state.signin_notice = None;
                    cx.notify();
                }
            }
        }
    }

    fn prepare_draft_change(&mut self, tab_id: &str, cx: &mut Context<Self>) -> Option<usize> {
        let index = self.session_index(tab_id)?;
        let composer = self.sessions[index].view.read(cx).draft_storage_text(cx);
        self.sessions[index].state.update_composer_text(&composer);
        Some(index)
    }

    fn after_draft_change(&mut self, index: usize, cx: &mut Context<Self>) {
        let next = self.sessions[index].state.drafts.current().to_string();
        self.sessions[index].state.set_pending_composer(next);
        self.sync_session(index, cx);
        cx.notify();
    }

    pub(super) fn arm_settle_timer(&self, tab_id: &str, send_id: String) {
        if self.smoke { return; }
        let Some(handle) = self.runtime.clone() else { return; };
        let (tx, tab_id) = (self.tx.clone(), tab_id.to_string());
        handle.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(mt_gpui_chat::model::delivery::SETTLE_TIMEOUT_MS)).await;
            let _ = tx.send(BackendMessage::SettleTimeout { tab_id, send_id });
        });
    }

    fn ensure_agent_status_probe(&mut self, index: usize) {
        if self.smoke { return; }
        let Some(slot) = self.sessions.get(index) else { return; };
        if slot.state.agent_status_probed { return; }
        let Some(handle) = self.runtime.clone() else { return; };
        let command = slot.state.agent.command().to_string();
        self.sessions[index].state.agent_status_probed = true;
        let tx = self.tx.clone();
        handle.spawn_blocking(move || {
            let _ = tx.send(BackendMessage::AgentStatus { result: mt_core::agents::status(&command), command });
        });
    }

    fn spawn_open_inner(&mut self, tab_id: String, spec: ChatProcessSpec, close_first: bool) {
        let is_pi = spec.agent.as_deref() == Some("pi");
        if let Some(index) = self.session_index(&tab_id) {
            let slot = &mut self.sessions[index];
            slot.opening = true;
            if !close_first {
                slot.deferred_restore = false;
                slot.state.pi_ready = false;
            }
            slot.state.resources_probed_cwd.clear();
            slot.state.updates_probed_cwd.clear();
            self.ensure_agent_status_probe(index);
        }
        let Some(handle) = self.runtime.clone() else {
            if let Some(index) = self.session_index(&tab_id) { self.sessions[index].opening = false; }
            return;
        };
        let backend = Arc::clone(&self.backend);
        let (tx, tab_ready, tx_ready) = (self.tx.clone(), tab_id.clone(), self.tx.clone());
        handle.spawn_blocking(move || {
            if close_first { let _ = backend.close(&tab_id, "restart"); }
            let (tx_sink, tab_sink) = (tx.clone(), tab_id.clone());
            let sink: ChatEventSink = Arc::new(move |event| {
                let _ = tx_sink.send(BackendMessage::Rpc { tab_id: tab_sink.clone(), event });
            });
            let result = backend.open(spec, sink);
            let _ = tx.send(BackendMessage::Opened { tab_id, result });
        });
        if !close_first && is_pi && !self.smoke {
            handle.spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                let _ = tx_ready.send(BackendMessage::PiReadyTimeout { tab_id: tab_ready });
            });
        }
    }

    pub(super) fn spawn_open(&mut self, tab_id: String, spec: ChatProcessSpec) { self.spawn_open_inner(tab_id, spec, false); }
    pub(super) fn spawn_restart(&mut self, tab_id: &str, spec: ChatProcessSpec) { self.spawn_open_inner(tab_id.to_string(), spec, true); }

    pub(super) fn spawn_send_line(&self, tab_id: &str, line: String) { self.spawn_send_lines(tab_id, vec![line]); }

    fn spawn_send_lines(&self, tab_id: &str, lines: Vec<String>) {
        if lines.is_empty() { return; }
        let Some(handle) = self.runtime.clone() else { return; };
        let backend = Arc::clone(&self.backend);
        let (tx, tab_id) = (self.tx.clone(), tab_id.to_string());
        handle.spawn_blocking(move || {
            for line in lines {
                if let Err(error) = backend.send(&tab_id, &line) {
                    let _ = tx.send(BackendMessage::SendFailed { tab_id, error });
                    break;
                }
            }
        });
    }

    fn spawn_send_prompt_images(&self, tab_id: &str, agent: AgentKind, text: String, images: Vec<ChatImage>) {
        let Some(handle) = self.runtime.clone() else { return; };
        let backend = Arc::clone(&self.backend);
        let (tx, tab_id) = (self.tx.clone(), tab_id.to_string());
        handle.spawn_blocking(move || {
            let result = if agent == AgentKind::Codex {
                if images.is_empty() {
                    backend.send_prompt(&tab_id, agent.command(), &text)
                } else {
                    let imgs: Vec<_> = images.iter().map(|i| mt_core::chat_process::PromptImage { data: i.data.clone(), mime_type: i.mime_type.clone() }).collect();
                    backend.send_prompt_with_images(&tab_id, agent.command(), &text, &imgs)
                }
            } else {
                let line = build_send_payload_with_images(agent, &text, &images);
                backend.send(&tab_id, &line)
            };
            if let Err(error) = result { let _ = tx.send(BackendMessage::SendFailed { tab_id, error }); }
        });
    }

    pub(super) fn spawn_close(&self, tab_id: &str, reason: &str) {
        let idx = self.session_index(tab_id);
        let pid = idx.and_then(|i| self.sessions[i].pid);
        let active = idx.is_some_and(|i| self.sessions[i].state.started || self.sessions[i].opening);
        self.spawn_close_slot(tab_id, pid, active, reason);
    }

    pub(super) fn spawn_close_slot(&self, tab_id: &str, expected_pid: Option<u32>, was_active: bool, reason: &str) {
        if self.smoke { return; }
        let Some(handle) = self.runtime.clone() else { return; };
        let backend = Arc::clone(&self.backend);
        let (tx, tab_id, reason) = (self.tx.clone(), tab_id.to_string(), reason.to_string());
        handle.spawn_blocking(move || {
            let result = if expected_pid.is_none() && !was_active {
                Ok(())
            } else {
                backend.close_if_pid(&tab_id, expected_pid, &reason)
            };
            let _ = tx.send(BackendMessage::Closed { tab_id, result });
        });
    }

    pub(super) fn spawn_hot_attach(&mut self, index: usize, after_seq: u64, cx: &mut Context<Self>) {
        let Some(slot) = self.sessions.get_mut(index) else { return; };
        let tab_id = slot.state.tab_id.clone();
        slot.opening = true;
        let backend = Arc::clone(&self.backend);
        let tx = self.tx.clone();
        let sink_tx = tx.clone();
        let sink_tab = tab_id.clone();
        let sink: ChatEventSink = Arc::new(move |event| {
            let _ = sink_tx.send(BackendMessage::Rpc { tab_id: sink_tab.clone(), event });
        });
        if let Some(handle) = self.runtime.clone() {
            let call_tab = tab_id.clone();
            handle.spawn_blocking(move || {
                let result = backend.attach_hot(&call_tab, after_seq, sink);
                let _ = tx.send(BackendMessage::HotAttached { tab_id: call_tab, result });
            });
        } else {
            let result = backend.attach_hot(&tab_id, after_seq, sink);
            self.handle_hot_attached(&tab_id, result, cx);
        }
    }

    pub(super) fn handle_hot_attached(
        &mut self,
        tab_id: &str,
        result: Result<HotAttachInfo, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.session_index(tab_id) else { return; };
        match result {
            Ok(info) => {
                let mut effects = Vec::new();
                {
                    let slot = &mut self.sessions[index];
                    slot.opening = false;
                    slot.hot_live = true;
                    if info.pid > 0 {
                        slot.pid = Some(info.pid);
                    }
                    if !info.instance_id.is_empty() {
                        slot.instance_id = Some(info.instance_id.clone());
                    }
                    if info.overflow {
                        slot.last_applied_seq = slot.last_applied_seq.max(info.latest_seq);
                    }
                    if info.running {
                        slot.state.started = true;
                    }
                    if slot.state.model.is_none() {
                        if let Some(model) = info.model.clone() {
                            slot.state.model = Some(model);
                        }
                    }
                    if slot.state.agent != AgentKind::Pi {
                        if let Some(perm) = info.permission.as_deref().and_then(ChatPermission::parse) {
                            slot.state.permission = perm;
                        }
                    }
                    if info.overflow {
                        if let Some(record) = info.pending_approval_record.as_ref() {
                            effects.extend(slot.state.apply_pending_approval_record(record));
                        }
                    }
                    let process = ChatProcessInfo {
                        tab_id: tab_id.to_string(),
                        reused: true,
                        pid: info.pid,
                        developer_instructions: slot.state.codex_developer_instructions.clone(),
                        thread_id: slot.state.codex_thread_id.clone(),
                    };
                    effects.extend(slot.state.startup_handshake_requests(&process));
                    if info.running {
                        if let Some(instructions) = slot.pending_compact.take() {
                            effects.extend(slot.state.begin_compact_after_open(instructions.as_deref()));
                        }
                        let pending = slot.pending_prompt.take();
                        let pending_images = std::mem::take(&mut slot.pending_images);
                        if let Some(text) = pending {
                            effects.extend(slot.state.begin_prompt_with_images(&text, &pending_images));
                        }
                    }
                }
                self.sync_session(index, cx);
                if let Some(event) = Self::bot_binding_event(&self.sessions[index]) {
                    cx.emit(event);
                }
                self.execute_effects(tab_id, effects, cx);
            }
            Err(error) => {
                let protect_live_remote = self.backend.is_remote()
                    && (self.sessions[index].state.bot_id.is_some()
                        || self.sessions[index].worker_id.is_some());
                mt_core::log::log(
                    "agent-host",
                    "hot attach failed; leaving any live host worker running",
                    Some(&error),
                );
                {
                    let slot = &mut self.sessions[index];
                    slot.opening = false;
                    slot.hot_live = false;
                    slot.host_epoch = 0;
                    slot.instance_id = None;
                    slot.last_applied_seq = 0;
                }
                self.cleanup_hot_checkpoint(tab_id);
                if protect_live_remote {
                    // A bot/worker session may still be alive in the host under
                    // a different launch spec; cold `open` would kill and replace
                    // it. Surface the error and let the user retry attach instead.
                    let message =
                        "Could not attach to the background chat (the running session was left untouched). Reopen the thread to retry.";
                    self.sessions[index].state.add_system(message);
                    self.sessions[index].pending_prompt = None;
                    self.sync_session(index, cx);
                    cx.notify();
                    return;
                }
                let spec = self.cold_open_spec(index);
                self.sessions[index]
                    .state
                    .add_system("Could not reattach to the background chat; continuing locally.");
                self.spawn_open(tab_id.to_string(), spec);
                self.sync_session(index, cx);
            }
        }
    }

    pub(super) fn spawn_history_restore(&mut self, index: usize, conversation_id: String, cx: &mut Context<Self>) {
        let Some(slot) = self.sessions.get_mut(index) else { return; };
        let conv = conversation_id.trim().to_string();
        if conv.is_empty() { return; }
        slot.history_generation = slot.history_generation.wrapping_add(1);
        let (generation, tab_id, agent, cwd, home) = (
            slot.history_generation, slot.state.tab_id.clone(), slot.state.agent, slot.state.cwd.clone(), mt_core::paths::home_dir(),
        );
        if let Some(handle) = self.runtime.clone() {
            slot.loading_history = true;
            slot.view.update(cx, |v, cx| v.set_loading_history(true, cx));
            let tx = self.tx.clone();
            handle.spawn_blocking(move || {
                let loaded = engine::load_conversation_history_messages(agent, &cwd, &conv, &home);
                let _ = tx.send(BackendMessage::HistoryLoaded { tab_id, conversation_id: conv, generation, loaded });
            });
        } else {
            let loaded = engine::load_conversation_history_messages(agent, &cwd, &conv, &home);
            slot.state.apply_loaded_history_data(loaded);
            self.sync_session(index, cx);
        }
    }

    fn collect_ordered_send_lines(
        iter: &mut std::iter::Peekable<std::vec::IntoIter<Effect>>,
        lines: &mut Vec<String>,
    ) {
        while let Some(next) = iter.peek() {
            let line = match next {
                Effect::SendLine(_) => match iter.next() {
                    Some(Effect::SendLine(line)) => line,
                    _ => break,
                },
                Effect::SendPrompt { agent, .. } if *agent != AgentKind::Codex => match iter.next() {
                    Some(Effect::SendPrompt { agent, text }) => build_send_payload_with_images(agent, &text, &[]),
                    _ => break,
                },
                Effect::SendPromptImages { agent, .. } if *agent != AgentKind::Codex => match iter.next() {
                    Some(Effect::SendPromptImages { agent, text, images }) => {
                        build_send_payload_with_images(agent, &text, &images)
                    }
                    _ => break,
                },
                _ => break,
            };
            lines.push(line);
        }
    }

    pub(super) fn execute_effects(&mut self, tab_id: &str, effects: Vec<Effect>, _cx: &mut Context<Self>) {
        let mut iter = effects.into_iter().peekable();
        while let Some(effect) = iter.next() {
            match effect {
                Effect::SendPrompt { agent: AgentKind::Codex, text } => {
                    self.spawn_send_prompt_images(tab_id, AgentKind::Codex, text, Vec::new());
                }
                Effect::SendPromptImages { agent: AgentKind::Codex, text, images } => {
                    self.spawn_send_prompt_images(tab_id, AgentKind::Codex, text, images);
                }
                Effect::SendPrompt { agent, text } => {
                    let mut lines = vec![build_send_payload_with_images(agent, &text, &[])];
                    Self::collect_ordered_send_lines(&mut iter, &mut lines);
                    self.spawn_send_lines(tab_id, lines);
                }
                Effect::SendPromptImages { agent, text, images } => {
                    let mut lines = vec![build_send_payload_with_images(agent, &text, &images)];
                    Self::collect_ordered_send_lines(&mut iter, &mut lines);
                    self.spawn_send_lines(tab_id, lines);
                }
                Effect::SendLine(line) => {
                    let mut lines = vec![line];
                    Self::collect_ordered_send_lines(&mut iter, &mut lines);
                    self.spawn_send_lines(tab_id, lines);
                }
                Effect::Abort { line: Some(line) } => self.spawn_send_line(tab_id, line),
                Effect::Abort { line: None } => self.spawn_close(tab_id, "abort"),
                Effect::Close { reason } => self.spawn_close(tab_id, &reason),
            }
        }
    }

    fn enrich_pi_signin_if_needed(&mut self, index: usize) {
        let slot = &mut self.sessions[index];
        if slot.state.agent == AgentKind::Pi && slot.state.signin_notice.is_some() && !slot.login_notified {
            slot.login_notified = true;
            let auth = mt_core::pi_auth::auth();
            slot.state.enrich_signin_notice(Some(&auth));
        }
    }

    fn pi_session_indices(&self, cwd: &str) -> Vec<usize> {
        self.sessions.iter().enumerate()
            .filter(|(_, s)| s.state.agent == AgentKind::Pi && s.state.cwd == cwd)
            .map(|(i, _)| i)
            .collect()
    }

    pub(super) fn handle_backend(&mut self, message: BackendMessage, cx: &mut Context<Self>) {
        match message {
            BackendMessage::Rpc { tab_id, event } => {
                let Some(index) = self.session_index(&tab_id) else { return; };
                let was_busy = self.sessions[index].state.busy;
                let (seq, event) = match event {
                    ChatRpcEvent::Sequenced { seq, event } => (Some(seq), *event),
                    other => (None, other),
                };
                let models_empty_before = self.sessions[index].state.models.is_empty();
                let mut effects = match event {
                    ChatRpcEvent::Batch { records } => self.sessions[index].state.apply_batch(&records),
                    ChatRpcEvent::Stderr { line } => { self.sessions[index].state.on_stderr(&line); Vec::new() }
                    ChatRpcEvent::Bad { line, error } => { self.sessions[index].state.on_bad(&line, &error); Vec::new() }
                    ChatRpcEvent::Exit { code } => { self.sessions[index].state.on_exit(code); Vec::new() }
                    ChatRpcEvent::Sequenced { .. } => Vec::new(),
                };
                if let Some(seq) = seq {
                    self.sessions[index].last_applied_seq = self.sessions[index].last_applied_seq.max(seq);
                }
                if !self.sessions[index].state.busy && !self.sessions[index].state.compacting {
                    effects.extend(self.sessions[index].state.take_deferred_handshake_requests());
                }
                let was_probe = std::mem::take(&mut self.sessions[index].state.last_rewind_files_probe);
                let failed = std::mem::take(&mut self.sessions[index].state.last_rewind_files_failed);
                if let Some(result) = self.sessions[index].state.last_rewind_files.take() {
                    if was_probe {
                        if let Some(probe) = self.pending_claude_probe.take() {
                            if probe.tab_id == tab_id {
                                self.present_rewind_dialog(super::workspace_actions::RewindDialogParams {
                                    tab_id: tab_id.clone(), message_index: probe.message_index, prompt_text: probe.prompt_text,
                                    dropped_count: probe.dropped_count, user_texts: probe.user_texts, user_pos: probe.user_pos,
                                    row_id: probe.row_id, entry_uuid: Some(probe.entry_uuid), can_revert_files: result.can_rewind && !failed,
                                }, cx);
                            } else { self.pending_claude_probe = Some(probe); }
                        }
                    } else if let Some(pending) = self.pending_claude_rewind.take() {
                        if pending.tab_id == tab_id { self.finish_claude_file_rewind(&tab_id, pending, result, failed, cx); }
                        else { self.pending_claude_rewind = Some(pending); }
                    }
                }
                if !self.smoke
                    && models_empty_before
                    && self.sessions[index].state.agent == AgentKind::Pi
                    && !self.sessions[index].state.models.is_empty()
                {
                    super::workspace_actions::record_cached_agent_models(
                        AgentKind::Pi,
                        &self.sessions[index].state.models,
                    );
                }
                self.enrich_pi_signin_if_needed(index);
                self.sync_session(index, cx);
                self.persist_ledger(index);
                self.execute_effects(&tab_id, effects, cx);
                if was_busy && !self.sessions[index].state.busy && self.sessions[index].hot_live {
                    self.write_hot_checkpoint(index);
                }
            }
            BackendMessage::SendFailed { tab_id, error } => if let Some(index) = self.session_index(&tab_id) {
                self.sessions[index].state.on_send_failed(&error);
                self.sync_session(index, cx);
                self.persist_ledger(index);
            },
            BackendMessage::SettleTimeout { tab_id, send_id } => if let Some(index) = self.session_index(&tab_id) {
                if self.sessions[index].state.pending_send.as_deref() == Some(send_id.as_str()) {
                    self.sessions[index].state.expire_pending_send(false);
                    self.sync_session(index, cx);
                    self.persist_ledger(index);
                }
            },
            BackendMessage::PiReadyTimeout { tab_id } => if let Some(index) = self.session_index(&tab_id) {
                let s = &mut self.sessions[index].state;
                if s.agent == AgentKind::Pi && s.started && !s.pi_ready && s.exited.is_none() {
                    s.status = "Pi did not answer get_state within 15s".into();
                    self.sync_session(index, cx);
                }
            },
            BackendMessage::AtRest { cwd, result } => {
                let indices = self.pi_session_indices(&cwd);
                if indices.is_empty() { return; }
                let answer = self.sessions[indices[0]].state.at_rest.accept(result);
                let pi_auth = answer.refusal().map(|_| mt_core::pi_auth::auth());
                for index in indices {
                    self.sessions[index].state.apply_at_rest_answer(answer.clone());
                    if let Some(auth) = pi_auth.as_ref() { self.sessions[index].state.enrich_signin_notice(Some(auth)); }
                    self.sync_session(index, cx);
                }
            }
            BackendMessage::Resources { cwd, result } => for index in self.pi_session_indices(&cwd) {
                match &result { Ok(v) => self.sessions[index].state.apply_resources(v), Err(_) => self.sessions[index].state.resources_note.clear() }
                self.sync_session(index, cx);
            },
            BackendMessage::Updates { cwd, result } => for index in self.pi_session_indices(&cwd) {
                match &result { Ok(v) => self.sessions[index].state.apply_updates(v), Err(_) => self.sessions[index].state.updates_note.clear() }
                self.sync_session(index, cx);
            },
            BackendMessage::Journal { tab_id, read } => {
                let Some(index) = self.session_index(&tab_id) else { return; };
                let mut changed = false;
                if let Ok(read) = read {
                    let follow_session = self.sessions[index].state.follow.session_id.clone();
                    let records = self.sessions[index].state.follow.apply(JournalRead {
                        lines: read.lines, next_offset: read.next_offset, reset: read.reset,
                    });
                    changed = !records.is_empty();
                    for record in records {
                        if !mt_gpui_chat::model::journal::record_matches_session(&record, &follow_session) { continue; }
                        if record.get("type").and_then(|v| v.as_str()) == Some("snapshot") {
                            let entries = record.get("entries").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                            let mut last_usage = None;
                            let journal: Vec<_> = entries.iter().filter_map(|e| {
                                let obj = e.as_object()?;
                                if e.pointer("/message/role").and_then(|v| v.as_str()) == Some("assistant") {
                                    if let Some(u) = e.pointer("/message/usage") { last_usage = Some(u.clone()); }
                                }
                                let mut row = mt_gpui_chat::model::types::JournalRecord::new(obj.get("type").and_then(|v| v.as_str()).unwrap_or("unknown"));
                                for (k, v) in obj.iter().filter(|(k, _)| k.as_str() != "type") { row.fields.insert(k.clone(), v.clone()); }
                                Some(row)
                            }).collect();
                            let mut rows = mt_gpui_chat::model::persist::records_to_messages(&journal);
                            self.sessions[index].state.fill_row_models(&mut rows);
                            super::engine::preserve_turn_metadata(&mut rows, &self.sessions[index].state.messages);
                            self.sessions[index].state.messages = rows;
                            self.sessions[index].state.task_dock = Default::default();
                            if let Some(usage) = last_usage { self.sessions[index].state.observe_usage(&usage); }
                        } else {
                            self.sessions[index].state.apply_record(&record);
                        }
                    }
                }
                if changed { self.sync_session(index, cx); }
            }
            BackendMessage::Transcript { tab_id, conversation_id, signature, content } => {
                let Some(index) = self.session_index(&tab_id) else { return; };
                let tf = &mut self.sessions[index].state.transcript_follow;
                if !tf.is_following() || tf.conversation_id() != conversation_id { return; }
                if let mt_gpui_chat::model::transcript_follow::TranscriptPoll::Read { .. } = tf.observe(signature) {
                    if let Some(text) = content.filter(|t| self.sessions[index].state.transcript_follow.accept_content(t)) {
                        if self.sessions[index].state.restore_transcript(&text) == 0 { self.sessions[index].state.messages.clear(); }
                        self.sessions[index].state.task_dock = Default::default();
                        self.sync_session(index, cx);
                    }
                }
            }
            BackendMessage::Opened { tab_id, result } => {
                let Some(index) = self.session_index(&tab_id) else { return; };
                self.sessions[index].opening = false;
                match result {
                    Ok(info) => {
                        let remote = self.backend.is_remote();
                        let host_epoch = self.backend.host_epoch();
                        let instance_id = self.backend.session_instance_id(&tab_id);
                        let slot = &mut self.sessions[index];
                        slot.state.set_started();
                        slot.pid = Some(info.pid);
                        if remote {
                            slot.hot_live = true;
                            slot.host_epoch = host_epoch;
                            if instance_id.is_some() {
                                slot.instance_id = instance_id;
                            }
                        } else {
                            slot.hot_live = false;
                            slot.instance_id = None;
                            slot.host_epoch = 0;
                        }
                        if let Some(thread) = info.thread_id.clone() {
                            slot.state.codex_thread_id = Some(thread.clone());
                            slot.state.conversation_id = Some(thread);
                        }
                        let (pending, pending_images, pending_compact) = (
                            slot.pending_prompt.take(),
                            std::mem::take(&mut slot.pending_images),
                            slot.pending_compact.take(),
                        );
                        let mut effects = slot.state.startup_handshake_requests(&info);
                        if let Some(e) = slot.state.take_boot_fork_command() { effects.push(e); }
                        if let Some(instructions) = pending_compact {
                            effects.extend(slot.state.begin_compact_after_open(instructions.as_deref()));
                        } else if let Some(text) = pending {
                            effects.extend(slot.state.begin_prompt_with_images(&text, &pending_images));
                        }
                        if slot.state.agent == AgentKind::Pi {
                            self.probe_startup_resources(index);
                            self.probe_startup_updates(index);
                        }
                        self.sync_session(index, cx);
                        if info.reused {
                            // Attach to a running process returns its real
                            // session/thread binding; persist it so the bot
                            // thread record never keeps a stale/fake UUID.
                            if let Some(event) = Self::bot_binding_event(&self.sessions[index]) {
                                cx.emit(event);
                            }
                        }
                        self.execute_effects(&tab_id, effects, cx);
                    }
                    Err(error) => {
                        self.sessions[index].pending_prompt = None;
                        self.sessions[index].pending_images.clear();
                        self.sessions[index].pending_compact = None;
                        self.sessions[index].state.compacting = false;
                        self.sessions[index].state.on_open_error(&error);
                        self.enrich_pi_signin_if_needed(index);
                        self.sync_session(index, cx);
                    }
                }
            }
            BackendMessage::HotAttached { tab_id, result } => self.handle_hot_attached(&tab_id, result, cx),
            BackendMessage::Closed { tab_id, result } => if let Some(index) = self.session_index(&tab_id) {
                self.sessions[index].opening = false;
                if let Err(error) = result {
                    self.sessions[index].state.add_system(format!("Close failed: {error}"));
                    self.sync_session(index, cx);
                }
            },
            BackendMessage::Models { agent, models } => if !models.is_empty() { for index in 0..self.sessions.len() {
                if self.sessions[index].state.agent.command() == agent {
                    self.sessions[index].state.set_models(models.clone());
                    self.sync_session(index, cx);
                }
            } },
            BackendMessage::AgentStatus { command, result } => for index in 0..self.sessions.len() {
                if self.sessions[index].state.agent.command() == command {
                    self.sessions[index].state.agent_status = Some(result.clone());
                    self.sync_session(index, cx);
                }
            },
            BackendMessage::HistoryLoaded { tab_id, conversation_id, generation, loaded } => {
                let Some(index) = self.session_index(&tab_id) else { return; };
                if self.sessions[index].history_generation != generation { return; }
                self.sessions[index].loading_history = false;
                self.sessions[index].view.update(cx, |v, cx| v.set_loading_history(false, cx));
                if self.sessions[index].state.conversation_id.as_deref() == Some(conversation_id.as_str())
                    && self.sessions[index].state.apply_loaded_history_data(loaded) > 0
                {
                    self.sync_session(index, cx);
                }
            }
            BackendMessage::FileIndex { cwd, files } => {
                self.file_index_inflight.remove(&cwd);
                self.file_index_cache.insert(cwd.clone(), files.clone());
                for slot in &mut self.sessions {
                    if slot.state.cwd == cwd {
                        let list = files.clone();
                        slot.view.update(cx, |v, _| v.set_file_index(list));
                        slot.file_index_cwd = Some(cwd.clone());
                    }
                }
            }
        }
        cx.notify();
    }
}

pub(super) struct PickerToggle<'a> {
    pub picker: &'a mut Option<PickerMenu>,
    pub picker_anchor: &'a mut Option<(i32, i32)>,
    pub picker_tab_id: &'a mut Option<String>,
    pub cap_open: &'a mut bool,
    pub cap_anchor: &'a mut Option<(i32, i32)>,
    pub cap_tab_id: &'a mut Option<String>,
    pub dismissed_picker: &'a mut Option<(PickerMenu, String)>,
    pub target: PickerMenu,
    pub tab_id: &'a str,
    pub x: i32,
    pub y: i32,
}

pub(super) fn apply_picker_toggle(toggle: &mut PickerToggle<'_>) {
    let dismissed_same = toggle.dismissed_picker.take().is_some_and(|(m, t)| m == toggle.target && t == toggle.tab_id);
    if dismissed_same || (*toggle.picker == Some(toggle.target) && toggle.picker_tab_id.as_deref() == Some(toggle.tab_id)) {
        *toggle.picker = None;
        *toggle.picker_anchor = None;
        *toggle.picker_tab_id = None;
    } else {
        *toggle.picker = Some(toggle.target);
        *toggle.picker_anchor = Some((toggle.x, toggle.y));
        *toggle.picker_tab_id = Some(toggle.tab_id.into());
        *toggle.cap_open = false;
        *toggle.cap_anchor = None;
        *toggle.cap_tab_id = None;
    }
}
