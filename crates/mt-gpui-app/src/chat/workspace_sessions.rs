//! Session lifecycle, terminal follow, bot/worker/workflow chats, and persistence for [`ChatWorkspace`].

use super::*;

pub(crate) fn bot_chat_slot_matches(active_tab_id: Option<&str>, bindings: &[BotBindingSnapshot], bot_id: &str, session_id: &str) -> bool {
    active_tab_id == Some(session_id) && bindings.iter().any(|(bid, tab, ..)| bid == bot_id && tab == session_id)
}

/// True when a side-chat slot belongs to `parent_tab_id`.
pub(crate) fn side_belongs_to_parent(
    parent_tab_id: &str,
    side_parent: Option<&str>,
    tab_id: &str,
    side_ordinal: usize,
) -> bool {
    side_parent == Some(parent_tab_id)
        || tab_id == engine::side_tab_id(parent_tab_id, side_ordinal)
}

/// Lightweight descriptor for planning a chat-tab close without a GPUI window.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SlotCloseDescriptor<'a> {
    pub(crate) tab_id: &'a str,
    pub(crate) side: bool,
    pub(crate) side_parent: Option<&'a str>,
    pub(crate) side_ordinal: usize,
    pub(crate) bot_is_main: bool,
}

/// Deterministic close plan shared by `close_session_tab`, `close_session_by_id`
/// and `close_active_session`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TabClosePlan {
    /// Target index does not exist.
    NotFound,
    /// Bot Main coordinator slots can never be closed (use Reset Main instead).
    BlockedMain,
    /// Closing this tab (plus its child side chats) leaves zero slots, so
    /// close child side chats first and reset the last remaining slot in place.
    ResetLastSlot { side_indices: Vec<usize> },
    /// Remove the target slot and all associated child side chats.
    Remove {
        target_index: usize,
        side_indices: Vec<usize>,
    },
}

/// Compute the exact slots affected when closing `target_index`.
pub(crate) fn plan_tab_close(slots: &[SlotCloseDescriptor<'_>], target_index: usize, allow_bot_main: bool) -> TabClosePlan {
    let Some(target) = slots.get(target_index) else { return TabClosePlan::NotFound; };
    if target.bot_is_main && !allow_bot_main { return TabClosePlan::BlockedMain; }
    let side_indices: Vec<usize> = if target.side { Vec::new() } else {
        slots.iter().enumerate().filter(|&(idx, slot)| idx != target_index && slot.side && side_belongs_to_parent(target.tab_id, slot.side_parent, slot.tab_id, slot.side_ordinal)).map(|(idx, _)| idx).collect()
    };
    if slots.len() <= 1 + side_indices.len() { TabClosePlan::ResetLastSlot { side_indices } } else { TabClosePlan::Remove { target_index, side_indices } }
}

/// The main chat tab the Side panel button should stay on. When the active
/// slot is itself a side chat, navigate to its parent main tab (or the first
/// main tab); otherwise keep the current active main tab untouched.
pub(super) fn side_panel_main_index(
    active: usize,
    sessions: &[(bool, Option<&str>, &str)],
) -> usize {
    if sessions.is_empty() {
        return 0;
    }
    if sessions.get(active).is_some_and(|(side, _, _)| !*side) {
        return active;
    }
    let parent_id = sessions.get(active).and_then(|(_, parent, tab_id)| {
        parent
            .map(str::to_string)
            .or_else(|| side_parent_from_tab_id(tab_id))
    });
    parent_id
        .and_then(|parent| {
            sessions
                .iter()
                .position(|(is_side, _, tab_id)| !*is_side && *tab_id == parent)
        })
        .or_else(|| sessions.iter().position(|(is_side, _, _)| !*is_side))
        .unwrap_or(active.min(sessions.len() - 1))
}

/// Whether a live slot is a chat session the shell persists and lists.
/// Ephemeral faces (terminal-follow, bot threads, workers, workflow steps) are
/// not persisted. Empty standalone chats ARE exported: `+` creates one and the
/// shell only filters the single startup placeholder explicitly.
pub(crate) fn chat_slot_is_persisted(
    state: &ChatSessionState,
    worker_id: Option<&str>,
    workflow_step: bool,
) -> bool {
    state.bot_id.is_none()
        && !state.following_terminal()
        && worker_id.is_none()
        && !workflow_step
}

/// What the chat workspace must do with a bot thread's process when the tab opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BotThreadProcessAction {
    /// Attach to (or start) the process through `chat_process::open`.
    Open,
    /// Close a stale process for this tab, then open the replacement.
    Restart,
    /// Smoke mode: no process work.
    Skip,
}

/// Resolved binding for one bot thread tab before the session slot is built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BotThreadOpenPlan {
    pub(super) session_id: String,
    /// True when the stored conversation id is bound to this tab (history replay
    /// and `state.conversation_id` must keep it).
    pub(super) bound: bool,
    pub(super) history_session_id: Option<String>,
    /// True when the launch spec describes an existing on-disk session.
    pub(super) resume_spec: bool,
    pub(super) action: BotThreadProcessAction,
}

pub(super) fn plan_bot_thread_open(
    agent: AgentKind,
    cwd: &str,
    stored_conversation: &str,
    live_worker: bool,
    replaced_running: bool,
    smoke: bool,
) -> BotThreadOpenPlan {
    let stored = stored_conversation.trim();
    let resume_spec = !stored.is_empty() && resumable_conversation(agent, cwd, stored);
    // A live worker process is already bound to the stored conversation id even
    // when its transcript has not reached disk yet (e.g. a fresh worker clicked
    // immediately after spawn). Keep that id and attach to the running process.
    let bound = resume_spec || (live_worker && !stored.is_empty());
    let session_id = if bound {
        stored.to_string()
    } else if live_worker {
        // Process is already running in the active backend (e.g. host worker)
        // but no conversation id is bound locally yet. Leave it empty rather
        // than minting a fake UUID that would make the backend replace it.
        String::new()
    } else {
        new_session_id()
    };
    let history_session_id = bound.then(|| session_id.clone());
    let action = if smoke {
        BotThreadProcessAction::Skip
    } else if live_worker {
        // `chat_process::open` reuses the running worker entry (and installs its
        // event sink) instead of restarting it.
        BotThreadProcessAction::Open
    } else if replaced_running {
        BotThreadProcessAction::Restart
    } else {
        BotThreadProcessAction::Open
    };
    BotThreadOpenPlan {
        session_id,
        bound,
        history_session_id,
        resume_spec,
        action,
    }
}

/// Build a fork target launch spec from the parent session state via the shared
/// launcher normalizer so effort/thinking survives without copying raw flags.
pub(super) fn fork_target_spec_from_state(
    target: &ForkTarget,
    tab_id: &str,
    state: &ChatSessionState,
) -> mt_core::chat_process::ChatProcessSpec {
    let fresh = matches!(target, ForkTarget::Pi { fresh: Some(true), .. });
    let mut input = super::session_rules::state_launch_input(
        state,
        tab_id,
        Some(target.session_id().to_string()),
        None,
        target.fork_from().map(str::to_string),
        Some(fresh),
    );
    input.agent = Some(target.agent().to_string());
    match mt_core::chat_process::normalize_launch_spec(input) {
        Ok(spec) => spec,
        Err(_) => unreachable!("ForkTarget always maps to a canonical agent name"),
    }
}

/// Build the pure state and launch spec for one bot-bound chat thread.
pub(crate) fn bot_thread_launch(
    launch: &BotChatLaunch,
    agent: AgentKind,
    tab_id: &str,
    cwd: &str,
    session_id: &str,
    bound: bool,
    resume_spec: bool,
) -> (ChatSessionState, mt_core::chat_process::ChatProcessSpec) {
    let mut state = ChatSessionState::new(tab_id.to_string(), agent, cwd.to_string());
    state.bot_id = Some(launch.bot_id.clone());
    state.title = if launch.title.trim().is_empty() {
        launch.bot_name.clone()
    } else {
        launch.title.clone()
    };
    state.title_auto = launch.title_auto;
    if !session_id.trim().is_empty() && (agent != AgentKind::Codex || bound) {
        state.conversation_id = Some(session_id.to_string());
    }
    let (model, provider) = mt_core::agent_policy::clean_model_and_provider(
        agent.command(),
        launch.model.as_deref(),
        launch.provider.as_deref(),
        true,
    );
    state.provider = provider;
    state.model = model;
    let effort = mt_core::chat_process::normalize_effort(agent.command(), launch.effort.as_deref());
    state.effort = effort.clone();
    if agent == AgentKind::Pi {
        state.thinking_level = effort;
    }
    state.permission = parse_permission(&launch.permission);
    super::session_rules::normalize_session_model_provider(&mut state);
    let input = super::session_rules::state_launch_input(
        &state,
        tab_id,
        if session_id.trim().is_empty() { None } else { Some(session_id.to_string()) },
        None,
        None,
        Some(!resume_spec),
    );
    let spec = match mt_core::chat_process::normalize_launch_spec(input) {
        Ok(spec) => spec,
        Err(_) => unreachable!("AgentKind always maps to a canonical agent name"),
    };
    (state, spec)
}


impl ChatWorkspace {
    /// Shell "New Chat": create and select a fresh chat session.
    pub fn new_chat_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_chat(window, cx);
    }

    /// Shell "Close Tab" on the Chat surface.
    pub fn close_current_session(&mut self, cx: &mut Context<Self>) {
        self.close_active_session(cx);
    }
    /// Send a wake/delivery prompt into an already-open bot-bound thread
    /// without opening a duplicate session. Returns false when no bot session
    /// with this thread id exists (caller should open one with `open_bot_chat`).
    pub fn deliver_prompt_to_bot_session(
        &mut self,
        thread_id: &str,
        prompt: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.session_index(thread_id) else {
            return false;
        };
        if self.sessions[index].state.bot_id.is_none() {
            return false;
        }
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return false;
        }
        self.focus_session(thread_id, cx);
        self.send_submission(thread_id, prompt, &[], cx);
        true
    }
    /// Whether a bot-bound session for this Bots thread is already mounted.
    pub fn has_bot_session(&self, thread_id: &str) -> bool {
        self.sessions
            .iter()
            .any(|slot| slot.state.tab_id == thread_id && slot.state.bot_id.is_some())
    }

    /// Deliver a wake prompt into a mounted bot thread without changing the
    /// visible/active chat tab (old hidden handle behaviour).
    pub fn deliver_prompt_to_bot_session_background(
        &mut self,
        thread_id: &str,
        prompt: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.session_index(thread_id) else {
            return false;
        };
        if self.sessions[index].state.bot_id.is_none() {
            return false;
        }
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return false;
        }
        self.send_submission(thread_id, prompt, &[], cx);
        true
    }

    /// Select a chat session by tab id; returns false if it no longer exists.
    pub fn focus_session(&mut self, tab_id: &str, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.session_index(tab_id) else {
            return false;
        };
        if index != self.active {
            self.sessions[index].view.update(cx, |view, cx| view.collapse_tool_expansions(cx));
        }
        self.active = index;
        if !self.smoke {
            let lazy = self.sessions.get(index).and_then(|slot| {
                let s = &slot.state;
                if !lazy_start_allowed(
                    slot.deferred_restore,
                    s.started,
                    slot.opening,
                    s.archived,
                    s.following_terminal(),
                ) {
                    return None;
                }
                Some((
                    s.tab_id.clone(),
                    s.agent,
                    s.cwd.clone(),
                    s.conversation_id.clone(),
                ))
            });
            if let Some((tab, agent, cwd, conv)) = lazy {
                match lazy_start_plan(agent, &cwd, conv.as_deref()) {
                    LazyStartPlan::Resume(id) => {
                        let spec = self.sessions[index].state.restart_spec(&tab, None);
                        self.spawn_open(tab, spec);
                        self.spawn_history_restore(index, id, cx);
                    }
                    LazyStartPlan::Fresh => {
                        // The persisted transcript disappeared: start fresh while
                        // keeping the saved model/provider/effort/permission.
                        let fresh = new_session_id();
                        self.sessions[index].state.session_file = None;
                        if agent == AgentKind::Codex {
                            self.sessions[index].state.conversation_id = None;
                        } else {
                            self.sessions[index].state.conversation_id = Some(fresh.clone());
                        }
                        let spec = super::session_rules::fresh_spec_from_state(
                            &self.sessions[index].state,
                            &tab,
                            &fresh,
                        );
                        self.sync_session(index, cx);
                        self.spawn_open(tab, spec);
                    }
                }
            }
        }
        self.emit_active_session(cx);
        cx.notify();
        true
    }

    /// Close one chat session by tab id (sidebar row close action).
    /// Closing a background tab must not steal focus from the active tab.
    pub fn close_session(&mut self, tab_id: &str, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.session_index(tab_id) else { return false; };
        if self.sessions[index].bot_is_main { return false; }
        self.close_session_tab(tab_id, cx)
    }

    pub fn close_archived_bot_session(&mut self, tab_id: &str, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.session_index(tab_id) else { return false; };
        if matches!(plan_tab_close(&self.close_descriptors(), index, true), TabClosePlan::NotFound) { return false; }
        self.sessions[index].bot_is_main = false;
        if index == self.active { self.close_active_session(cx); } else { self.close_session_by_id(tab_id, cx); }
        true
    }

    fn subscribe_slot_view(
        view: &Entity<ChatView>,
        tab_id: String,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe(view, move |this: &mut ChatWorkspace, _view, event: &ChatViewEvent, cx| {
            this.handle_view_event(&tab_id, event, cx);
        })
    }

    fn mount_session_slot(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        mut state: ChatSessionState,
        persona: Option<mt_gpui_chat::view::ChatPersona>,
        seed_messages_and_meter: bool,
    ) -> usize {
        let view = cx.new(|cx| ChatView::new(window, cx));
        let (theme, chat_width, zoom) = (self.theme, self.chat_width, self.zoom);
        let agent = state.agent;
        self.seed_models_for_state(&mut state);
        let composer_controls = composer_controls_for(&state);
        let (meter, measured) = state.context_meter();
        let cache_hit_rate = state.cache_hit_rate();
        let (cwd, home) = (state.cwd.clone(), mt_core::paths::home_dir());
        view.update(cx, |view, cx| {
            view.set_theme(theme, cx);
            view.set_cwd(cwd, cx);
            view.set_home(Some(home), cx);
            view.set_subagent_stop_enabled(agent == AgentKind::Pi, cx);
            view.set_attachment_picker(Some(attachment_file_picker()));
            if let Some(p) = persona {
                view.set_persona(Some(p), cx);
            }
            view.set_show_header(false, cx);
            view.set_chat_width(chat_width, cx);
            view.set_zoom(zoom, cx);
            view.set_composer_controls(composer_controls, cx);
            if seed_messages_and_meter {
                view.set_context_meter(meter.tokens, meter.window, meter.percent, measured, cache_hit_rate, cx);
                view.set_messages(state.messages.clone(), cx);
                if state.archived {
                    view.set_read_only(true, cx);
                }
            }
        });
        let subscription = Self::subscribe_slot_view(&view, state.tab_id.clone(), cx);
        let snapshot = state.snapshot();
        let last_synced_title = (state.title.clone(), state.title_auto);
        self.sessions.push(SessionSlot {
            state,
            bot_is_main: false,
            view,
            snapshot,
            pending_prompt: None,
            pending_images: Vec::new(),
            pending_compact: None,
            login_notified: false,
            last_bot_activity: None,
            worker_id: None,
            workflow_step: false,
            workflow_step_live: false,
            _subscription: subscription,
            opening: false,
            pid: None,
            history_generation: 0,
            loading_history: false,
            file_index_cwd: None,
            deferred_restore: false,
            last_applied_seq: 0,
            host_epoch: 0,
            instance_id: None,
            hot_live: false,
            last_persisted_ledger: None,
            last_synced_title,
        });
        self.sessions.len() - 1
    }

    pub(super) fn add_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        side: bool,
        side_ordinal: usize,
    ) {
        let n = self.next_session;
        self.next_session += 1;
        let base_id = format!("gpui_{n}");
        let tab_id = if side {
            let side_base = self
                .active_slot()
                .map(|slot| slot.state.tab_id.clone())
                .unwrap_or(base_id);
            engine::side_tab_id(&side_base, side_ordinal)
        } else {
            base_id
        };
        let mut state = ChatSessionState::new(tab_id, self.selected_agent, self.selected_cwd.clone());
        state.side = side;
        state.side_ordinal = side_ordinal;
        state.title = if side { format!("Side {side_ordinal}") } else { format!("Chat {n}") };
        let index = self.mount_session_slot(window, cx, state, None, false);
        self.active = index;
        self.ensure_models(index, cx);
        self.emit_active_session(cx);
        cx.notify();
    }
    /// Open a fork target in a new chat tab (shell wiring for
    /// `take_fork_requests()`); a two-hop Pi fork cuts its copy on boot.
    pub(super) fn record_fork_parent(&mut self, index: usize, session_id: &str) {
        if let Some(slot) = self.sessions.get(index) {
            self.fork_parents.insert(
                session_id.to_string(),
                ForkParentSettings::from_state(&slot.state),
            );
        }
    }

    pub fn open_fork_target(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        target: &ForkTarget,
        title: Option<String>,
    ) {
        let parent = self
            .fork_parents
            .remove(target.session_id())
            .or_else(|| {
                self.active_slot().map(|slot| ForkParentSettings::from_state(&slot.state))
            });
        let agent = AgentKind::from_command(target.agent()).unwrap_or(self.selected_agent);
        self.selected_agent = agent;
        self.add_session(window, cx, false, 0);
        let index = self.sessions.len() - 1;
        let tab_id = format!("gpui_fork_{}", self.next_session);
        self.sessions[index].state.tab_id = tab_id.clone();
        self.sessions[index].state.agent = agent;
        self.sessions[index].state.title =
            title.unwrap_or_else(|| "Fork".to_string());
        if let Some(ref p) = parent {
            if !p.cwd.is_empty() {
                self.sessions[index].state.cwd = p.cwd.clone();
            }
            if let Some(perm) = p
                .permission
                .as_deref()
                .and_then(ChatPermission::parse)
            {
                self.sessions[index].state.permission = perm;
            }
            self.sessions[index].state.model = p.model.clone();
            self.sessions[index].state.provider = p.provider.clone();
            self.sessions[index].state.extra_args = p.extra_args.clone();
            self.sessions[index].state.effort = p.effort.clone();
            self.sessions[index].state.thinking_level = p.thinking_level.clone();
        }
        self.sessions[index].state.conversation_id = Some(target.session_id().to_string());
        self.sessions[index].state.session_file = None;
        self.sessions[index].state.set_boot_fork_target(target);
        self.sessions[index].state.set_pending_composer(target.text().to_string());
        // Rebind the view event subscription to the forked tab id.
        let view = self.sessions[index].view.clone();
        self.sessions[index]._subscription = Self::subscribe_slot_view(&view, tab_id.clone(), cx);
        let spec = {
            let state = &self.sessions[index].state;
            fork_target_spec_from_state(target, &tab_id, state)
        };
        let is_empty_fork = matches!(target, ForkTarget::Pi { fresh: Some(true), .. });
        if !is_empty_fork {
            self.spawn_history_restore(index, target.session_id().to_string(), cx);
        }
        if !self.smoke {
            self.spawn_open(tab_id, spec);
        }
        self.sync_session(index, cx);
        cx.notify();
    }
    /// Open a continuation request as a new chat session and send its prompt.
    pub fn open_continuation_request(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        request: &ContinuationRequest,
    ) {
        self.selected_agent = request.target_agent;
        self.new_chat_session(window, cx);
        let index = self.active;
        if let Some(slot) = self.sessions.get_mut(index) {
            slot.state.agent = request.target_agent;
            slot.state.title = request.title.clone();
            slot.state.title_auto = Some(false);
            let cwd = request.cwd.trim();
            if !cwd.is_empty() {
                slot.state.cwd = cwd.to_string();
            }
        }
        let Some(slot) = self.sessions.get(index) else {
            return;
        };
        let tab_id = slot.state.tab_id.clone();
        let handoff_dir = mt_core::paths::user_data_dir().join("handoffs");
        let stamp = mt_core::handoff::stamp_now();
        let delivered_prompt = if let Some(written) = mt_core::handoff::write_handoff(
            &handoff_dir,
            &tab_id,
            &stamp,
            request.target_agent.command(),
            &request.prompt,
        ) {
            format!(
                "Read the session handoff document at {} and continue the work described there.",
                written.file_path
            )
        } else {
            request.prompt.clone()
        };
        self.sync_session(index, cx);
        self.send_submission(&tab_id, &delivered_prompt, &[], cx);
    }

    /// Mount (or focus) an ephemeral read-only/live viewer for one orchestration worker.
    pub fn open_worker_chat(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        worker: mt_core::orchestration::WorkerRecord,
    ) {
        if let Some(index) = self
            .sessions
            .iter()
            .position(|slot| slot.worker_id.as_deref() == Some(worker.id.as_str()))
        {
            self.active = index;
            self.emit_active_session(cx);
            cx.notify();
            return;
        }
        if self.active_slot().is_some_and(|slot| slot.worker_id.is_none()) {
            self.worker_return_active = Some(self.active);
        }
        let worker_id = worker.id.clone();
        let open = WorkflowStepChatOpen {
            run_id: format!("worker-{}", worker.id),
            step_id: worker.id.clone(),
            project_id: String::new(),
            title: worker.title.clone(),
            session_id: (!worker.session_id.trim().is_empty()).then(|| worker.session_id.clone()),
            agent: worker.agent.clone(),
            cwd: worker.cwd.clone(),
            provider: worker.provider.clone(),
            model: worker.model.clone(),
            effort: worker.effort.clone(),
            permission: worker.permission.clone(),
            resume: true,
            transcript: Vec::new(),
            active_tab_id: (!worker.tab_id.trim().is_empty()).then(|| worker.tab_id.clone()),
        };
        self.open_workflow_step_chat(window, cx, open);
        if let Some(slot) = self.sessions.get_mut(self.active) {
            slot.worker_id = Some(worker_id);
            slot.workflow_step = false;
            slot.workflow_step_live = false;
        }
        cx.notify();
    }

    /// Chat view entity for an active orchestration worker overlay, if mounted.
    pub fn worker_chat_view(&self, worker_id: &str) -> Option<Entity<ChatView>> {
        self.sessions
            .iter()
            .find(|slot| slot.worker_id.as_deref() == Some(worker_id))
            .map(|slot| slot.view.clone())
    }

    /// Dispose ephemeral worker chat viewers when the overlay closes.
    pub fn close_worker_chats(&mut self, cx: &mut Context<Self>) {
        let before = self.sessions.len();
        self.sessions
            .retain(|slot| slot.worker_id.is_none() || slot.state.bot_id.is_some());
        if before == self.sessions.len() {
            return;
        }
        self.active = self
            .worker_return_active
            .take()
            .map(|index| index.min(self.sessions.len().saturating_sub(1)))
            .unwrap_or(0);
        self.emit_active_session(cx);
        cx.notify();
    }

    /// Open (or focus) a host chat session bound to a Bots plugin thread.
    pub fn open_bot_chat(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        launch: BotChatLaunch,
        initial_prompt: Option<String>,
    ) {
        self.open_bot_chat_inner(window, cx, launch, initial_prompt, true);
    }

    /// Mount a bot thread without making it the visible/active chat tab.
    /// Used by background wake delivery (old hidden ChatView handle semantics).
    pub fn open_bot_chat_buffered(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        launch: BotChatLaunch,
        initial_prompt: Option<String>,
    ) {
        self.open_bot_chat_inner(window, cx, launch, initial_prompt, false);
    }

    fn open_bot_chat_inner(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        launch: BotChatLaunch,
        initial_prompt: Option<String>,
        activate: bool,
    ) {
        let tab_id = launch.thread_id.clone();
        if tab_id.trim().is_empty() {
            return;
        }
        if !self.smoke {
            self.refresh_host_snapshot_if_stale();
        }
        // Liveness comes from the active ChatBackend (host or local), never
        // from the UI process's local `chat_process` registry.
        let live_worker = !self.smoke && self.session_running_in_backend(&tab_id);
        let mut slot_conversation: Option<String> = None;
        let mut replaced_running = false;
        if let Some(index) = self.session_index(&tab_id) {
            let exited = self.sessions[index].state.exited.is_some();
            let pending = !self.sessions[index].state.started;
            let same_bot =
                self.sessions[index].state.bot_id.as_deref() == Some(launch.bot_id.as_str());
            let stored = launch.conversation_id.trim();
            let same_conversation = pending
                || stored.is_empty()
                || self.sessions[index].state.conversation_id.is_none()
                || self.sessions[index].state.conversation_id.as_deref() == Some(stored);
            if (same_bot && same_conversation && !exited) || (same_bot && live_worker && !exited) {
                self.sessions[index].bot_is_main = launch.is_main;
                if activate {
                    self.active = index;
                }
                if let Some(persona) = launch.persona.clone() {
                    let view = self.sessions[index].view.clone();
                    view.update(cx, |view, cx| view.set_persona(Some(persona), cx));
                }
                self.sessions[index].worker_id = self.sessions[index]
                    .worker_id
                    .clone()
                    .or_else(|| launch.worker_id.clone());
                if live_worker
                    && !self.sessions[index].state.started
                    && !self.sessions[index].opening
                {
                    // Slot exists but its process was not started locally while
                    // the backend already runs one: attach instead of spawning.
                    self.sessions[index].deferred_restore = false;
                    self.sessions[index].pending_prompt = initial_prompt
                        .as_deref()
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .map(str::to_string);
                    if self.sessions[index]
                        .state
                        .conversation_id
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("")
                        .is_empty()
                        && !stored.is_empty()
                    {
                        self.sessions[index].state.conversation_id = Some(stored.to_string());
                    }
                    if !self.try_attach_live_remote_slot(index, cx) {
                        let spec = self.sessions[index].state.restart_spec(&tab_id, None);
                        self.spawn_open(tab_id.clone(), spec);
                    }
                    self.sync_session(index, cx);
                    if let Some(event) = Self::bot_binding_event(&self.sessions[index]) {
                        cx.emit(event);
                    }
                    if activate {
                        self.emit_active_session(cx);
                    }
                    cx.notify();
                    return;
                }
                if activate {
                    self.emit_active_session(cx);
                }
                cx.notify();
                if let Some(prompt) = initial_prompt.filter(|p| !p.trim().is_empty()) {
                    self.send_submission(&launch.thread_id, prompt.trim(), &[], cx);
                }
                return;
            }
            // Defer close-then-open onto the background spawn_restart task so
            // replacing this thread id never blocks the UI thread or races with
            // the replacement process.
            if same_bot {
                slot_conversation = self.sessions[index]
                    .state
                    .conversation_id
                    .clone()
                    .filter(|s| !s.trim().is_empty());
            }
            replaced_running = !live_worker
                && (self.sessions[index].state.started || self.sessions[index].opening);
            if let Some(event) = Self::bot_binding_event(&self.sessions[index]) {
                cx.emit(event);
            }
            let removed = self.sessions.remove(index);
            self.queue_bot_inactive(&removed);
            self.follow_loops.retain(|id| *id != removed.state.tab_id);
            if index < self.active {
                self.active = self.active.saturating_sub(1);
            }
            if self.active >= self.sessions.len() {
                self.active = self.sessions.len().saturating_sub(1);
            }
        }
        let agent = AgentKind::from_command(&launch.agent).unwrap_or(self.selected_agent);
        let cwd = launch.cwd.clone();
        let resolved_stored = if live_worker {
            super::session_liveness::resolve_live_conversation(
                slot_conversation.as_deref(),
                &launch.conversation_id,
            )
        } else {
            launch.conversation_id.clone()
        };
        let BotThreadOpenPlan {
            session_id,
            bound,
            history_session_id,
            resume_spec,
            action,
        } = plan_bot_thread_open(
            agent,
            &cwd,
            &resolved_stored,
            live_worker,
            replaced_running,
            self.smoke,
        );
        let (state, spec) = bot_thread_launch(
            &launch,
            agent,
            &tab_id,
            &cwd,
            &session_id,
            bound,
            resume_spec,
        );
        let index = self.mount_session_slot(window, cx, state, launch.persona.clone(), true);
        let pending_prompt = initial_prompt.filter(|p| !p.trim().is_empty()).map(|p| p.trim().to_string());
        self.sessions[index].bot_is_main = launch.is_main;
        self.sessions[index].pending_prompt = pending_prompt;
        self.sessions[index].worker_id = launch.worker_id.clone();
        if activate {
            self.active = index;
        }
        self.ensure_models(index, cx);
        if live_worker {
            // Never kill or respawn an already-running worker. Remote sessions
            // attach via `attach_hot` (host `open` would replace mismatched
            // specs); local `chat_process::open` reuses live workers natively.
            if !self.try_attach_live_remote_slot(index, cx) {
                if let Some(conv_id) = history_session_id {
                    self.spawn_history_restore(index, conv_id, cx);
                }
                if !self.smoke {
                    self.spawn_open(tab_id.clone(), spec);
                }
            }
        } else {
            if let Some(conv_id) = history_session_id {
                self.spawn_history_restore(index, conv_id, cx);
            }
            match action {
                BotThreadProcessAction::Open => self.spawn_open(tab_id.clone(), spec),
                BotThreadProcessAction::Restart => self.spawn_restart(&tab_id, spec),
                BotThreadProcessAction::Skip => {}
            }
        }
        if let Some(event) = Self::bot_binding_event(&self.sessions[index]) {
            cx.emit(event);
        }
        if activate {
            self.emit_active_session(cx);
        }
        cx.notify();
    }

    /// Mount (or focus) the chat surface for one Workflows step. Existing slots
    /// matched by `active_tab_id`/`session_id` are focused; otherwise a new slot
    /// seeds the archived transcript and resumes its live session when one is
    /// named, or stays read-only when the step has no session.
    pub fn open_workflow_step_chat(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        request: WorkflowStepChatOpen,
    ) -> String {
        let existing = self.sessions.iter().position(|slot| {
            request
                .active_tab_id
                .as_deref()
                .is_some_and(|id| slot.state.tab_id == id)
                || request.session_id.as_deref().is_some_and(|sid| {
                    slot.state.conversation_id.as_deref() == Some(sid)
                        || slot.state.tab_id == sid
                })
        });
        if let Some(index) = existing {
            let existing_tab = self.sessions[index].state.tab_id.clone();
            if index != self.active {
                self.active = index;
                self.emit_active_session(cx);
            }
            cx.notify();
            return existing_tab;
        }
        let wf_tab_id = request
            .active_tab_id
            .clone()
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| format!("wfview_{}_{}", request.run_id, request.step_id));
        let workflow_step_live = !self.smoke && self.session_running_in_backend(&wf_tab_id);
        let (tab_id, _agent, state, spec) =
            super::workflow_step_launch_with_live(&request, workflow_step_live);
        let history_restore = state.conversation_id.clone().filter(|id| !id.trim().is_empty());
        let index = self.mount_session_slot(window, cx, state, None, true);
        self.sessions[index].workflow_step = true;
        self.sessions[index].workflow_step_live = workflow_step_live;
        self.active = index;
        self.ensure_models(index, cx);
        if let Some(spec) = spec {
            if !self.smoke {
                self.spawn_open(tab_id.clone(), spec);
            }
        }
        if let Some(conversation_id) = history_restore {
            self.spawn_history_restore(index, conversation_id, cx);
        }
        self.sync_session(index, cx);
        self.emit_active_session(cx);
        cx.notify();
        tab_id
    }

    /// Switch an existing chat session into read-only follow mode for a live
    /// terminal-owned agent session (old app.ts `enterChat`): Pi reads the live
    /// journal, Claude/Codex poll their transcript file. Any chat RPC process for
    /// this tab is closed, no new RPC is started, and the view shows the
    /// "Following terminal" bar with its OpenTerminal request carrying `tab_id`.
    pub fn follow_terminal_session(
        &mut self,
        tab_id: &str,
        agent: AgentKind,
        cwd: &str,
        conversation_id: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.session_index(tab_id) else {
            return false;
        };
        let was_started = self.sessions[index].state.started;
        if was_started {
            self.spawn_close(tab_id, "enter-follow");
        }
        if !cwd.trim().is_empty() {
            self.sessions[index].state.cwd = cwd.to_string();
        }
        if let Some(conv) = conversation_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            self.sessions[index].state.conversation_id = Some(conv.to_string());
            self.sessions[index].state.session_file = Some(conv.to_string());
        }
        let effective = self.sessions[index]
            .state
            .conversation_id
            .clone()
            .unwrap_or_default();
        {
            let state = &mut self.sessions[index].state;
            state.agent = agent;
            state.started = false;
            state.exited = None;
            state.busy = false;
            state.approval = None;
            state.status = "Following terminal".to_string();
            state.controls.clear();
            match agent {
                AgentKind::Pi => {
                    let same = state.follow.following
                        && !effective.is_empty()
                        && state.follow.session_id == effective;
                    state.transcript_follow.close();
                    state.follow.follow(effective);
                    if !same {
                        state.messages.clear();
                        state.task_dock = Default::default();
                    }
                }
                AgentKind::Claude | AgentKind::Codex => {
                    let same = state.transcript_follow.is_following()
                        && !effective.is_empty()
                        && state.transcript_follow.conversation_id() == effective;
                    state.follow.close();
                    if same {
                        state.transcript_follow.rebind(effective);
                    } else {
                        state.transcript_follow.follow(effective);
                    }
                    if !same {
                        state.messages.clear();
                        state.task_dock = Default::default();
                    }
                }
            }
        }
        self.sessions[index].view.update(cx, |view, cx| {
            view.set_subagent_stop_enabled(agent == AgentKind::Pi, cx);
            view.set_following_terminal(true, cx);
        });
        self.sync_session(index, cx);
        self.start_follow_loop(tab_id.to_string(), cx);
        cx.notify();
        true
    }

    /// Follow a Pi session's journal read-only (terminal-owned session).
    pub fn follow_pi_journal(&mut self, tab_id: &str, session_id: &str, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.session_index(tab_id) else {
            return false;
        };
        if self.sessions[index].state.agent != AgentKind::Pi {
            return false;
        }
        let cwd = self.sessions[index].state.cwd.clone();
        self.follow_terminal_session(tab_id, AgentKind::Pi, &cwd, Some(session_id), cx)
    }

    /// Update the conversation id the follower watches when the terminal sweep
    /// discovers a new session id (`/new`, `/resume` or first boot).
    pub fn update_follow_conversation(
        &mut self,
        tab_id: &str,
        conversation_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.session_index(tab_id) else {
            return false;
        };
        let conv = conversation_id.trim();
        if conv.is_empty() {
            return false;
        }
        let state = &mut self.sessions[index].state;
        let changed = state.conversation_id.as_deref() != Some(conv);
        state.conversation_id = Some(conv.to_string());
        state.session_file = Some(conv.to_string());
        match state.agent {
            AgentKind::Pi => {
                if !state.follow.following {
                    return false;
                }
                if changed {
                    state.follow.follow(conv.to_string());
                    state.messages.clear();
                    state.task_dock = Default::default();
                }
            }
            AgentKind::Claude | AgentKind::Codex => {
                if !state.transcript_follow.is_following() {
                    return false;
                }
                if changed {
                    state.transcript_follow.rebind(conv.to_string());
                    state.messages.clear();
                    state.task_dock = Default::default();
                }
            }
        }
        self.sync_session(index, cx);
        cx.notify();
        true
    }

    /// Stop following the terminal for this tab (RPC stays closed; the shell
    /// decides whether to reopen a chat process).
    pub fn unfollow_terminal_session(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        if let Some(index) = self.session_index(tab_id) {
            self.sessions[index].state.follow.close();
            self.sessions[index].state.transcript_follow.close();
            self.sessions[index].view.update(cx, |view, cx| {
                view.set_following_terminal(false, cx);
            });
            self.sync_session(index, cx);
        }
        self.follow_loops.retain(|id| id != tab_id);
        cx.notify();
    }

    pub fn unfollow_pi_journal(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        self.unfollow_terminal_session(tab_id, cx);
    }

    /// True when this tab's chat face is following a terminal-owned session.
    pub fn is_following_terminal(&self, tab_id: &str) -> bool {
        self.session_index(tab_id)
            .is_some_and(|index| self.sessions[index].state.following_terminal())
    }
    fn terminal_target(&self, tab_id: &str) -> Option<ChatTerminalTarget> {
        let index = self.session_index(tab_id)?;
        let slot = &self.sessions[index];
        if slot.state.side
            || slot.state.bot_id.is_some()
            || slot.worker_id.is_some()
            || slot.workflow_step
            || slot.state.archived
            || slot.state.following_terminal()
        {
            return None;
        }
        Some(ChatTerminalTarget {
            tab_id: slot.state.tab_id.clone(),
            title: slot.state.title.clone(),
            command: slot.state.agent.command().to_string(),
            cwd: slot.state.cwd.clone(),
            conversation_id: slot.state.conversation_id.clone(),
            pid: slot.pid,
            was_started: slot.state.started || slot.opening,
        })
    }

    /// Whether this chat tab chip can switch back to a terminal view.
    pub fn can_switch_to_terminal(&self, tab_id: &str) -> bool {
        self.is_following_terminal(tab_id) || self.terminal_target(tab_id).is_some()
    }

    /// Remove a regular chat tab from the workspace so the shell can reopen the
    /// same session in the terminal. The process close is owned by the caller.
    pub fn detach_for_terminal(
        &mut self,
        tab_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<ChatTerminalTarget> {
        let target = self.terminal_target(tab_id)?;
        let index = self.session_index(tab_id)?;
        let has_side = self.sessions.iter().any(|slot| {
            slot.state.side
                && (slot.state.side_parent.as_deref() == Some(tab_id)
                    || slot.state.tab_id
                        == engine::side_tab_id(tab_id, slot.state.side_ordinal))
        });
        if has_side {
            return None;
        }
        if self.sessions.len() <= 1 {
            self.active = 0;
            let Some((agent, cwd, view)) = self.sessions.first().map(|slot| {
                (
                    slot.state.agent,
                    slot.state.cwd.clone(),
                    slot.view.clone(),
                )
            }) else {
                return None;
            };
            let n = self.next_session;
            self.next_session += 1;
            let tab_id = format!("gpui_{n}");
            let mut state = ChatSessionState::new(tab_id.clone(), agent, cwd);
            state.title = format!("Chat {n}");
            let id_for_events = tab_id.clone();
            let subscription = cx.subscribe(
                &view,
                move |this: &mut ChatWorkspace, _view, event: &ChatViewEvent, cx| {
                    this.handle_view_event(&id_for_events, event, cx);
                },
            );
            if let Some(slot) = self.sessions.get_mut(0) {
                slot.state = state;
                slot.snapshot = slot.state.snapshot();
                slot.last_synced_title = (slot.state.title.clone(), slot.state.title_auto);
                slot.pending_prompt = None;
                slot.pending_images.clear();
                slot.login_notified = false;
                slot.last_bot_activity = None;
                slot.worker_id = None;
                slot.workflow_step = false;
                slot.workflow_step_live = false;
                slot.opening = false;
                slot.pid = None;
                slot.last_applied_seq = 0;
                slot.host_epoch = 0;
                slot.instance_id = None;
                slot.hot_live = false;
                slot.loading_history = false;
                slot.history_generation = slot.history_generation.wrapping_add(1);
                slot._subscription = subscription;
            }
            view.update(cx, |view, cx| {
                view.reset_session_view(cx);
                view.set_messages(Vec::new(), cx);
                view.set_busy(false, cx);
                view.set_approval(None, cx);
                view.set_persona(None, cx);
            });
            self.emit_active_session(cx);
            cx.notify();
            self.cleanup_hot_checkpoint(&target.tab_id);
            return Some(target);
        }
        let removed = self.sessions.remove(index);
        self.follow_loops.retain(|id| *id != removed.state.tab_id);
        let was_active = index == self.active;
        if index < self.active {
            self.active -= 1;
        } else if was_active {
            self.active = index.min(self.sessions.len() - 1);
            self.emit_active_session(cx);
        }
        if self.sessions.iter().all(|slot| !slot.state.side) && self.panel == Some(SidePanel::Side) {
            self.panel = None;
        }
        cx.notify();
        self.cleanup_hot_checkpoint(&target.tab_id);
        Some(target)
    }

    /// Open (or focus) the read-only chat face that follows a live terminal
    /// session. Follow faces are ephemeral: they are never exported into
    /// workspace.json and are removed when the shell leaves the terminal.
    // GPUI requires (&mut self, window, cx) alongside the 5 follow-session fields.
    #[allow(clippy::too_many_arguments)]
    pub fn open_terminal_follow(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        tab_id: &str,
        agent: AgentKind,
        cwd: &str,
        conversation_id: Option<&str>,
        title: Option<&str>,
    ) -> bool {
        let exists = self.session_index(tab_id).is_some();
        if !exists {
            self.add_session(window, cx, false, 0);
            let index = self.sessions.len() - 1;
            self.sessions[index].state.tab_id = tab_id.to_string();
            let view = self.sessions[index].view.clone();
            let id_for_events = tab_id.to_string();
            let subscription = cx.subscribe(
                &view,
                move |this: &mut ChatWorkspace, _view, event: &ChatViewEvent, cx| {
                    this.handle_view_event(&id_for_events, event, cx);
                },
            );
            self.sessions[index]._subscription = subscription;
        }
        let Some(index) = self.session_index(tab_id) else {
            return false;
        };
        if let Some(title) = title.map(str::trim).filter(|title| !title.is_empty()) {
            self.sessions[index].state.title = title.to_string();
        }
        self.active = index;
        let ok = self.follow_terminal_session(tab_id, agent, cwd, conversation_id, cx);
        self.emit_active_session(cx);
        ok
    }

    /// Remove the ephemeral follow face for a terminal session (or reset the
    /// last chat slot when it was the only one left).
    pub fn close_terminal_follow(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let Some(index) = self.session_index(tab_id) else {
            return;
        };
        if !self.sessions[index].state.following_terminal() {
            return;
        }
        self.follow_loops.retain(|id| id != tab_id);
        if self.sessions.len() <= 1 {
            let next_id = format!("gpui_{}", self.next_session);
            self.next_session += 1;
            let agent = self.selected_agent;
            let cwd = self.selected_cwd.clone();
            if let Some(slot) = self.sessions.get_mut(0) {
                let mut state = ChatSessionState::new(next_id, agent, cwd);
                state.title = "Chat 1".to_string();
                slot.state = state;
                slot.snapshot = slot.state.snapshot();
                slot.pending_prompt = None;
                slot.pending_images.clear();
                slot.view.update(cx, |view, cx| {
                    view.set_messages(Vec::new(), cx);
                    view.set_busy(false, cx);
                    view.set_approval(None, cx);
                    view.set_following_terminal(false, cx);
                });
            }
            self.active = 0;
            self.emit_active_session(cx);
            cx.notify();
            return;
        }
        self.sessions.remove(index);
        if self.active >= self.sessions.len() {
            self.active = self.sessions.len().saturating_sub(1);
        }
        self.emit_active_session(cx);
        cx.notify();
    }

    fn start_follow_loop(&mut self, tab_id: String, cx: &mut Context<Self>) {
        if self.smoke || self.follow_loops.contains(&tab_id) {
            return;
        }
        self.follow_loops.push(tab_id.clone());
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(300))
                    .await;
                let keep_going = this
                    .update(cx, |workspace, cx| workspace.poll_follow(&tab_id, cx))
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    fn poll_follow(&mut self, tab_id: &str, _cx: &mut Context<Self>) -> bool {
        let Some(index) = self.session_index(tab_id) else {
            return false;
        };
        if !self.sessions[index].state.following_terminal() {
            return false;
        }
        match self.sessions[index].state.agent {
            AgentKind::Pi => self.poll_journal(tab_id),
            AgentKind::Claude | AgentKind::Codex => self.poll_transcript(tab_id),
        }
    }

    fn poll_journal(&mut self, tab_id: &str) -> bool {
        let Some(index) = self.session_index(tab_id) else {
            return false;
        };
        let follow = self.sessions[index].state.follow.clone();
        if !follow.following {
            return false;
        }
        // A fresh terminal tab has no session id yet; keep the loop alive so a
        // sweep can fill it in via `follow_terminal_session`/`update_follow_conversation`.
        if follow.session_id.is_empty() {
            return true;
        }
        let Some(handle) = self.runtime.clone() else {
            return false;
        };
        let tx = self.tx.clone();
        let tab = tab_id.to_string();
        let session_id = follow.session_id.clone();
        let offset = follow.position();
        handle.spawn_blocking(move || {
            let read = mt_core::chat::read(&session_id, offset);
            let _ = tx.send(BackendMessage::Journal {
                tab_id: tab,
                read: Ok(read),
            });
        });
        true
    }

    fn poll_transcript(&mut self, tab_id: &str) -> bool {
        let Some(index) = self.session_index(tab_id) else {
            return false;
        };
        if !self.sessions[index].state.transcript_follow.is_following() {
            return false;
        }
        let conv = self.sessions[index]
            .state
            .conversation_id
            .clone()
            .unwrap_or_default();
        if conv.is_empty() {
            return true;
        }
        if self.sessions[index].state.transcript_follow.conversation_id() != conv {
            self.sessions[index]
                .state
                .transcript_follow
                .rebind(conv.clone());
        }
        let Some(handle) = self.runtime.clone() else {
            return false;
        };
        let previous = self.sessions[index].state.transcript_follow.signature();
        let agent = self.sessions[index].state.agent;
        let cwd = self.sessions[index].state.cwd.clone();
        let tx = self.tx.clone();
        let tab = tab_id.to_string();
        handle.spawn_blocking(move || {
            let home = mt_core::paths::home_dir();
            let path = match agent {
                AgentKind::Claude => mt_core::agent_session::transcript_path_for(&home, &cwd, &conv)
                    .map(std::path::PathBuf::from),
                AgentKind::Codex => {
                    let codex_home = mt_core::codex_session::codex_home(&home);
                    mt_core::codex_session::transcript_path_for(&codex_home, &conv)
                }
                AgentKind::Pi => None,
            };
            let signature = path
                .as_ref()
                .and_then(|path| std::fs::metadata(path).ok())
                .map(|meta| {
                    mt_gpui_chat::model::transcript_follow::FileSignature::from_metadata(
                        meta.len(),
                        meta.modified().ok(),
                    )
                })
                .unwrap_or_else(mt_gpui_chat::model::transcript_follow::FileSignature::missing);
            if previous == Some(signature) {
                return;
            }
            let content = if signature.exists {
                path.as_ref()
                    .and_then(|path| mt_core::chat::read_transcript(path))
            } else {
                None
            };
            let _ = tx.send(BackendMessage::Transcript {
                tab_id: tab,
                conversation_id: conv,
                signature,
                content,
            });
        });
        true
    }

    fn spawn_pi_probe(&mut self, index: usize, is_updates: bool, once_per_cwd: bool) -> Result<(), &'static str> {
        if self.smoke {
            return Err(if is_updates {
                "Updates are not probed in smoke mode."
            } else {
                "Resources are not probed in smoke mode."
            });
        }
        let Some(slot) = self.sessions.get(index) else {
            return Ok(());
        };
        let cwd = slot.state.cwd.clone();
        if once_per_cwd {
            if slot.state.agent != AgentKind::Pi || cwd.trim().is_empty() {
                return Ok(());
            }
            let prev = if is_updates { &slot.state.updates_probed_cwd } else { &slot.state.resources_probed_cwd };
            if prev == &cwd {
                return Ok(());
            }
        }
        let Some(handle) = self.runtime.clone() else {
            return Err(if is_updates {
                "Updates are not available: no background runtime."
            } else {
                "Resources are not available: no background runtime."
            });
        };
        let state = &mut self.sessions[index].state;
        if is_updates {
            if once_per_cwd { state.updates_probed_cwd = cwd.clone(); }
            state.updates_note = "Checking for updates…".to_string();
        } else {
            if once_per_cwd { state.resources_probed_cwd = cwd.clone(); }
            state.resources_note = "Loading resources…".to_string();
        }
        let tx = self.tx.clone();
        handle.spawn_blocking(move || {
            let msg = if is_updates {
                let result = mt_core::pi_updates::updates(&cwd);
                BackendMessage::Updates { cwd, result }
            } else {
                let result = mt_core::pi_resources::resources(&cwd);
                BackendMessage::Resources { cwd, result }
            };
            let _ = tx.send(msg);
        });
        Ok(())
    }

    pub(super) fn probe_startup_resources(&mut self, index: usize) {
        let _ = self.spawn_pi_probe(index, false, true);
    }

    pub(super) fn probe_startup_updates(&mut self, index: usize) {
        let _ = self.spawn_pi_probe(index, true, true);
    }

    pub fn refresh_resources(&mut self, cx: &mut Context<Self>) {
        if self.active_slot().is_none() {
            return;
        }
        let index = self.active;
        if let Err(err) = self.spawn_pi_probe(index, false, false) {
            self.sessions[index].state.set_resources_error(err);
        }
        cx.notify();
    }

    pub fn refresh_updates(&mut self, cx: &mut Context<Self>) {
        if self.active_slot().is_none() {
            return;
        }
        let index = self.active;
        if let Err(err) = self.spawn_pi_probe(index, true, false) {
            self.sessions[index].state.set_updates_error(err);
        }
        cx.notify();
    }

    pub(super) fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_session(window, cx, false, 0);
    }

    /// Close every side chat opened for `parent_tab_id`, keeping `keep` when
    /// given. The old renderer keeps only one side chat per parent tab.
    fn close_side_chats_for_parent(
        &mut self,
        parent_tab_id: &str,
        keep: Option<usize>,
        reason: &str,
    ) {
        let mut indices: Vec<usize> = self
            .sessions
            .iter()
            .enumerate()
            .filter(|(index, slot)| {
                Some(*index) != keep
                    && slot.state.side
                    && side_belongs_to_parent(
                        parent_tab_id,
                        slot.state.side_parent.as_deref(),
                        &slot.state.tab_id,
                        slot.state.side_ordinal,
                    )
            })
            .map(|(index, _)| index)
            .collect();
        indices.sort_unstable_by(|a, b| b.cmp(a));
        for index in indices {
            let removed = self.sessions.remove(index);
            if (removed.state.started || removed.opening)
                && !(removed.workflow_step && removed.workflow_step_live)
            {
                self.spawn_close_slot(&removed.state.tab_id, removed.pid, true, reason);
            }
            self.follow_loops.retain(|id| *id != removed.state.tab_id);
            if index < self.active {
                self.active = self.active.saturating_sub(1);
            }
        }
        if self.active >= self.sessions.len() {
            self.active = self.sessions.len().saturating_sub(1);
        }
    }

    pub(super) fn open_side_chat(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        let parent_index = self.active;
        let parent = self.active_slot()?;
        let parent_tab_id = parent.state.tab_id.clone();
        let parent_agent = parent.state.agent;
        let parent_cwd = parent.state.cwd.clone();
        let parent_model = parent.state.model.clone();
        let parent_provider = parent.state.provider.clone();
        let parent_effort = parent.state.effort.clone();
        let parent_permission = parent.state.permission;
        let parent_extra_args = parent.state.extra_args.clone();
        // One side chat per parent: opening another replaces the previous one.
        self.close_side_chats_for_parent(&parent_tab_id, None, "replaced");
        let ordinal = self
            .sessions
            .iter()
            .filter(|s| s.state.side)
            .map(|s| s.state.side_ordinal)
            .max()
            .unwrap_or(0)
            + 1;
        self.add_session(window, cx, true, ordinal);
        let index = self.active;
        {
            let state = &mut self.sessions[index].state;
            if state.agent != parent_agent {
                state.models.clear();
            }
            state.agent = parent_agent;
            state.cwd = parent_cwd;
            state.model = parent_model;
            state.provider = parent_provider;
            state.effort = parent_effort;
            state.permission = parent_permission;
            state.extra_args = parent_extra_args;
            state.side_parent = Some(parent_tab_id);
        }
        let view = self.sessions[index].view.clone();
        let (cwd, home) = (
            self.sessions[index].state.cwd.clone(),
            mt_core::paths::home_dir(),
        );
        view.update(cx, |view, cx| {
            view.set_subagent_stop_enabled(parent_agent == AgentKind::Pi, cx);
            view.set_cwd(cwd, cx);
            view.set_home(Some(home), cx);
        });
        self.ensure_models(index, cx);
        // Keep the main conversation selected in the tab bar; the side chat
        // renders in the right panel instead of taking over the active tab.
        self.active = parent_index.min(self.sessions.len().saturating_sub(1));
        self.emit_active_session(cx);
        Some(index)
    }

    fn queue_bot_inactive(&mut self, slot: &SessionSlot) {
        let Some(bot_id) = slot.state.bot_id.clone() else {
            return;
        };
        if slot.last_bot_activity == Some((false, false)) {
            return;
        }
        self.bot_thread_activities.push(BotThreadActivityEvent {
            bot_id,
            session_id: slot.state.tab_id.clone(),
            working: false,
            attention: false,
            announce: false,
        });
    }

    pub(super) fn bot_binding_event(slot: &SessionSlot) -> Option<ChatWorkspaceEvent> {
        let bot_id = slot.state.bot_id.clone()?;
        Some(ChatWorkspaceEvent::PersistBotBinding {
            bot_id,
            thread_id: slot.state.tab_id.clone(),
            conversation_id: slot
                .state
                .conversation_id
                .clone()
                .filter(|id| !id.trim().is_empty()),
            title: slot.state.title.clone(),
            title_auto: slot.state.title_auto,
        })
    }
    fn close_descriptors(&self) -> Vec<SlotCloseDescriptor<'_>> {
        self.sessions
            .iter()
            .map(|slot| SlotCloseDescriptor {
                tab_id: slot.state.tab_id.as_str(),
                side: slot.state.side,
                side_parent: slot.state.side_parent.as_deref(),
                side_ordinal: slot.state.side_ordinal,
                bot_is_main: slot.bot_is_main,
            })
            .collect()
    }

    pub(super) fn close_active_session(&mut self, cx: &mut Context<Self>) {
        match plan_tab_close(&self.close_descriptors(), self.active, false) {
            TabClosePlan::NotFound | TabClosePlan::BlockedMain => return,
            TabClosePlan::ResetLastSlot { side_indices } if !side_indices.is_empty() => {
                let target_id = self.sessions[self.active].state.tab_id.clone();
                self.close_side_chats_for_parent(&target_id, None, "parent closed");
                self.active = self
                    .session_index(&target_id)
                    .unwrap_or(0)
                    .min(self.sessions.len().saturating_sub(1));
            }
            TabClosePlan::ResetLastSlot { .. } | TabClosePlan::Remove { .. } => {}
        }
        if self.sessions.len() <= 1 {
            let Some((agent, cwd, view)) = self
                .sessions
                .first()
                .map(|slot| (slot.state.agent, slot.state.cwd.clone(), slot.view.clone()))
            else {
                return;
            };
            if let Some(first) = self.sessions.first() {
                if first.state.started && !(first.workflow_step && first.workflow_step_live) {
                    self.spawn_close(&first.state.tab_id.clone(), "closed");
                }
                self.cleanup_hot_checkpoint(&first.state.tab_id);
                if first.last_bot_activity != Some((false, false)) {
                    if let Some(bot_id) = first.state.bot_id.clone() {
                        self.bot_thread_activities.push(BotThreadActivityEvent {
                            bot_id,
                            session_id: first.state.tab_id.clone(),
                            working: false,
                            attention: false,
                            announce: false,
                        });
                    }
                }
                if let Some(event) = Self::bot_binding_event(first) {
                    cx.emit(event);
                }
            }
            self.active = 0;
            let n = self.next_session;
            self.next_session += 1;
            let tab_id = format!("gpui_{n}");
            let mut state = ChatSessionState::new(tab_id.clone(), agent, cwd);
            state.title = format!("Chat {n}");
            self.seed_models_for_state(&mut state);
            let subscription = Self::subscribe_slot_view(&view, tab_id, cx);
            if let Some(slot) = self.sessions.get_mut(0) {
                slot.state = state;
                slot.snapshot = slot.state.snapshot();
                slot.pending_prompt = None;
                slot.pending_images.clear();
                slot.login_notified = false;
                slot.last_bot_activity = None;
                slot.bot_is_main = false;
                slot.worker_id = None;
                slot.workflow_step = false;
                slot.workflow_step_live = false;
                slot.opening = false;
                slot.pid = None;
                slot.last_applied_seq = 0;
                slot.host_epoch = 0;
                slot.instance_id = None;
                slot.hot_live = false;
                slot.loading_history = false;
                slot.history_generation = slot.history_generation.wrapping_add(1);
                slot._subscription = subscription;
            }
            view.update(cx, |view, cx| {
                view.reset_session_view(cx);
                view.set_messages(Vec::new(), cx);
                view.set_busy(false, cx);
                view.set_approval(None, cx);
                view.set_persona(None, cx);
            });
            self.emit_active_session(cx);
            cx.notify();
            return;
        }
        if let Some(tab_id) = self.sessions.get(self.active).map(|s| s.state.tab_id.clone()) {
            self.close_session_by_id(&tab_id, cx);
        }
    }

    pub(super) fn toggle_panel(&mut self, panel: SidePanel, cx: &mut Context<Self>) {
        if self.panel == Some(panel) {
            self.panel = None;
            cx.notify();
            return;
        }
        self.panel = Some(panel);
        match panel {
            SidePanel::Queue => {}
            SidePanel::Resources => {
                // Opening the panel asks both source cards, each with its own
                // probe (and each check-again button re-asks only its own).
                self.refresh_resources(cx);
                self.refresh_updates(cx);
            }
            SidePanel::Side => {}
        }
        cx.notify();
    }

    pub(super) fn refresh_mcp(&mut self, cx: &mut Context<Self>) {
        let Some(tab_id) = self.active_slot().map(|s| s.state.tab_id.clone()) else {
            return;
        };
        let index = self.active;
        if self.smoke {
            self.sessions[index].state.mcp_note =
                "MCP status not available in smoke mode.".to_string();
            self.sessions[index].state.mcp_rows.clear();
            cx.notify();
            return;
        }
        let effects = if self.sessions[index].state.mcp_panel.open {
            self.sessions[index].state.mcp_refresh()
        } else {
            self.sessions[index].state.open_mcp_panel()
        };
        self.sync_session(index, cx);
        self.execute_effects(&tab_id, effects, cx);
        cx.notify();
    }

    /// Export every chat session's persisted record (chat fields only; the shell
    /// merges these into the full workspace Session records on save). Untouched
    /// empty chats still export: `+` creates one and the title-bar/sidebar only
    /// see sessions that reached `workspace.state.sessions`. The shell filters
    /// the single startup placeholder via `chat_placeholder_id` instead.
    pub fn export_sessions(&self, cx: &gpui::App) -> Vec<PersistedChatSession> {
        self.sessions
            .iter()
            .filter(|slot| {
                chat_slot_is_persisted(&slot.state, slot.worker_id.as_deref(), slot.workflow_step)
            })
            .map(|slot| {
                let mut record = slot.state.to_persisted();
                let composer = slot.view.read(cx).draft_storage_text(cx);
                let mut drafts = slot.state.drafts.clone();
                drafts.set_current(&composer);
                record.set_drafts(&drafts);
                record
            })
            .collect()
    }

    /// Restore one persisted chat session as a new in-memory session.
    pub fn restore_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        record: &PersistedChatSession,
    ) {
        let agent = AgentKind::from_command(&record.agent).unwrap_or(self.selected_agent);
        self.selected_agent = agent;
        if !record.cwd.is_empty() {
            self.selected_cwd = record.cwd.clone();
        }
        let hot_plan = self.hot_plan_for(&record.id);
        self.add_session(
            window,
            cx,
            record.side == Some(true),
            record.side_ordinal.unwrap_or(0) as usize,
        );
        let index = self.sessions.len() - 1;
        if let Some(plan) = hot_plan.as_ref() {
            let mut effective = record.clone();
            effective.chat_delivery_ledger = None;
            self.sessions[index].state.apply_persisted(&effective);
            super::session_rules::clear_persisted_pi_model(&mut self.sessions[index].state);
            self.sessions[index].state.tab_id = record.id.clone();
            if record.side == Some(true) && self.sessions[index].state.side_parent.is_none() {
                self.sessions[index].state.side_parent = side_parent_from_tab_id(&record.id);
            }
            let raw = mt_core::chat_delivery::read(&record.id)
                .or_else(|| record.chat_delivery_ledger.clone());
            self.sessions[index].state.restore_delivery_live(raw.as_ref());
            super::hot_checkpoint::apply_base_state(
                &mut self.sessions[index].state,
                agent,
                plan,
                record.conversation_id.as_deref(),
            );
            let slot = &mut self.sessions[index];
            slot.last_applied_seq = plan.attach_after_seq;
            slot.host_epoch = plan.host_epoch;
            slot.instance_id = Some(plan.summary.instance_id.clone());
            slot.hot_live = true;
            slot.pid = Some(plan.summary.pid);
            slot.opening = true;
            slot.deferred_restore = false;
        } else {
            self.sessions[index].state.apply_persisted(record);
            super::session_rules::clear_persisted_pi_model(&mut self.sessions[index].state);
            self.sessions[index].state.tab_id = record.id.clone();
            if record.side == Some(true) && self.sessions[index].state.side_parent.is_none() {
                self.sessions[index].state.side_parent = side_parent_from_tab_id(&record.id);
            }
            {
                let tab_id = record.id.clone();
                let mut unreadable = false;
                let raw = match mt_core::chat_delivery::read(&tab_id) {
                    Some(value) => Some(value),
                    None => {
                        let exists = mt_core::chat_delivery::ledger_path(&tab_id)
                            .is_some_and(|path| path.exists());
                        if exists && record.chat_delivery_ledger.is_none() {
                            unreadable = true;
                        }
                        record.chat_delivery_ledger.clone()
                    }
                };
                let proven = if raw.as_ref().is_some_and(ledger_has_open_sends) {
                    let home = mt_core::paths::home_dir();
                    Self::proven_ids_for(&self.sessions[index].state, &home)
                } else {
                    HashSet::new()
                };
                let report = self.sessions[index]
                    .state
                    .restore_delivery(raw.as_ref(), unreadable, &proven);
                if report.unreadable {
                    self.sessions[index].state.add_system(
                        "Could not read the saved delivery ledger for this tab; unconfirmed messages may be missing.",
                    );
                }
                for attempt in &report.unconfirmed {
                    self.sessions[index].state.add_system(format!(
                        "Not confirmed after the restart: {}",
                        attempt.text
                    ));
                }
            }
            super::hot_checkpoint::remove(&self.hot_data_dir, &record.id);
            self.sessions[index].deferred_restore = true;
        }
        let view = self.sessions[index].view.clone();
        self.sessions[index]._subscription = Self::subscribe_slot_view(&view, record.id.clone(), cx);
        let draft = self.sessions[index].state.composer_text.clone();
        if !draft.is_empty() {
            self.sessions[index]
                .view
                .update(cx, |view, cx| view.set_composer_draft(&draft, window, cx));
        }
        self.sessions[index].last_synced_title = (self.sessions[index].state.title.clone(), self.sessions[index].state.title_auto);
        self.sync_session(index, cx);
        if let Some(plan) = hot_plan {
            self.spawn_hot_attach(index, plan.attach_after_seq, cx);
        }
        cx.notify();
    }

    pub(super) fn refresh_host_snapshot(&mut self) {
        self.host_snapshot = self.backend.host_snapshot().unwrap_or_default();
        self.host_snapshot_checked_at = Some(std::time::Instant::now());
    }

    pub(super) fn hot_plan_for(
        &self,
        tab_id: &str,
    ) -> Option<super::hot_checkpoint::HotRecoveryPlan> {
        if !self.backend.is_remote() {
            return None;
        }
        let summary = self.host_snapshot.sessions.get(tab_id)?;
        let plan = super::hot_checkpoint::plan_recovery(
            &self.hot_data_dir,
            self.host_snapshot.host_epoch,
            summary,
        );
        (plan.level != super::hot_checkpoint::HotRecoveryLevel::Level4Cold).then_some(plan)
    }

    pub(super) fn cold_open_spec(&mut self, index: usize) -> ChatProcessSpec {
        let tab_id = self.sessions[index].state.tab_id.clone();
        let agent = self.sessions[index].state.agent;
        let cwd = self.sessions[index].state.cwd.clone();
        let stored_ok = self.sessions[index]
            .state
            .conversation_id
            .as_deref()
            .is_some_and(|id| resumable_conversation(agent, &cwd, id));
        if stored_ok {
            return self.sessions[index].state.restart_spec(&tab_id, None);
        }
        let fresh = new_session_id();
        self.sessions[index].state.session_file = None;
        if agent == AgentKind::Codex {
            self.sessions[index].state.conversation_id = None;
        } else {
            self.sessions[index].state.conversation_id = Some(fresh.clone());
        }
        super::session_rules::fresh_spec_from_state(
            &self.sessions[index].state,
            &tab_id,
            &fresh,
        )
    }

    pub(super) fn write_hot_checkpoint(&self, index: usize) {
        if !self.backend.is_remote() {
            return;
        }
        let Some(slot) = self.sessions.get(index) else {
            return;
        };
        if !slot.hot_live || !slot.state.is_running() {
            return;
        }
        let checkpoint = super::hot_checkpoint::HotCheckpointV1::capture(
            slot.host_epoch,
            slot.instance_id.clone().unwrap_or_default(),
            slot.last_applied_seq,
            &slot.state,
        );
        if let Err(error) = super::hot_checkpoint::save(&self.hot_data_dir, &checkpoint) {
            mt_core::log::log("chat", "hot checkpoint write failed", Some(&error));
        }
    }

    pub fn flush_hot_checkpoints(&mut self) {
        for index in 0..self.sessions.len() {
            self.write_hot_checkpoint(index);
        }
    }

    pub fn clear_hot_checkpoints(&self) {
        for slot in &self.sessions {
            super::hot_checkpoint::remove(&self.hot_data_dir, &slot.state.tab_id);
        }
    }

    pub(super) fn cleanup_hot_checkpoint(&self, tab_id: &str) {
        super::hot_checkpoint::remove(&self.hot_data_dir, tab_id);
    }

    pub fn disconnect_backend(&mut self) {
        self.backend.disconnect();
    }

    pub fn shutdown_all_backend(&mut self) {
        self.backend.shutdown_all();
    }

    pub fn backend_arc(&self) -> Arc<dyn ChatBackend> {
        Arc::clone(&self.backend)
    }

    /// Replace the chat workspace's sessions with persisted records.
    pub fn has_live_non_project_session(&self) -> bool {
        self.sessions.iter().any(|slot| {
            slot.state.bot_id.is_some() || slot.worker_id.is_some() || slot.workflow_step
        })
    }

    fn preserved_ids_on_restore(&self, reused_ids: &HashSet<&str>) -> HashSet<String> {
        let mut preserved: HashSet<String> = self
            .sessions
            .iter()
            .filter(|slot| {
                (slot.state.bot_id.is_some() || slot.worker_id.is_some() || slot.workflow_step)
                    && !reused_ids.contains(slot.state.tab_id.as_str())
            })
            .map(|slot| slot.state.tab_id.clone())
            .collect();
        let side_ids: Vec<String> = self
            .sessions
            .iter()
            .filter(|slot| {
                !reused_ids.contains(slot.state.tab_id.as_str())
                    && slot
                        .state
                        .side_parent
                        .as_deref()
                        .is_some_and(|parent| preserved.contains(parent))
            })
            .map(|slot| slot.state.tab_id.clone())
            .collect();
        preserved.extend(side_ids);
        preserved
    }

    fn prepare_restored_record_start(
        &mut self,
        record: &PersistedChatSession,
        cx: &mut Context<Self>,
    ) -> Option<(String, ChatProcessSpec)> {
        let index = self.session_index(&record.id)?;
        if self.sessions[index].hot_live {
            return None;
        }
        let history_conv = record
            .conversation_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let tab_id = self.sessions[index].state.tab_id.clone();
        let spec = self.cold_open_spec(index);
        if let Some(conversation) = history_conv {
            if self.sessions[index].state.conversation_id.as_deref()
                == Some(conversation.as_str())
            {
                self.spawn_history_restore(index, conversation, cx);
            }
        }
        self.sync_session(index, cx);
        Some((tab_id, spec))
    }

    pub fn restore_sessions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        records: &[PersistedChatSession],
    ) {
        let reused_ids: HashSet<&str> = records.iter().map(|r| r.id.as_str()).collect();
        let preserved_ids = self.preserved_ids_on_restore(&reused_ids);
        let closing: Vec<(String, Option<u32>)> = self
            .sessions
            .iter()
            .filter(|slot| {
                (slot.state.started || slot.opening)
                    && !reused_ids.contains(slot.state.tab_id.as_str())
                    && !preserved_ids.contains(slot.state.tab_id.as_str())
            })
            .map(|slot| (slot.state.tab_id.clone(), slot.pid))
            .collect();
        if !closing.is_empty() && !self.smoke {
            let backend = Arc::clone(&self.backend);
            let for_cleanup = closing.clone();
            if let Some(handle) = self.runtime.clone() {
                handle.spawn_blocking(move || {
                    for (tab_id, pid) in closing {
                        let _ = backend.close_if_pid(&tab_id, pid, "restored");
                    }
                });
            } else {
                for (tab_id, pid) in closing {
                    let _ = self.backend.close_if_pid(&tab_id, pid, "restored");
                }
            }
            for (tab_id, _) in for_cleanup {
                self.cleanup_hot_checkpoint(&tab_id);
            }
        }
        self.sessions
            .retain(|slot| preserved_ids.contains(slot.state.tab_id.as_str()));
        self.follow_loops
            .retain(|id| preserved_ids.contains(id.as_str()));
        self.follow_sends
            .retain(|send| preserved_ids.contains(send.tab_id.as_str()));
        if records.is_empty() {
            if self.sessions.is_empty() {
                self.add_session(window, cx, false, 0);
            }
        } else {
            for record in records {
                self.restore_session(window, cx, record);
            }
        }
        self.active = self
            .sessions
            .iter()
            .position(|slot| reused_ids.contains(slot.state.tab_id.as_str()))
            .unwrap_or(0);
        cx.notify();
    }

    /// Restore persisted chat sessions, replay their on-disk transcripts, and
    /// bring each one back under a live agent process (fresh when a stored
    /// conversation id is missing or invalid for Claude/Codex).
    pub fn restore_and_start_sessions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        records: &[PersistedChatSession],
        active_id: Option<&str>,
    ) {
        self.refresh_host_snapshot();
        self.restore_sessions(window, cx, records);
        if records.is_empty() {
            return;
        }
        let mut starts = Vec::new();
        for record in records {
            if let Some(start) = self.prepare_restored_record_start(record, cx) {
                starts.push(start);
            }
        }
        if let Some(active_id) = active_id {
            if let Some(index) = self.session_index(active_id) {
                self.active = index;
            }
        }
        if !self.smoke {
            // Lazy restore (Shell P0-8): only start the active Chat session immediately;
            // background tabs stay unloaded until selected or prompted.
            let active_tab_id = self
                .sessions
                .get(self.active)
                .map(|slot| slot.state.tab_id.clone());
            for (tab_id, spec) in starts {
                if active_tab_id.as_deref() == Some(tab_id.as_str()) {
                    self.spawn_open(tab_id, spec);
                }
            }
        }
        self.emit_active_session(cx);
        cx.notify();
    }

    /// Restore and start a single project chat record without replacing or
    /// closing sessions already living in the workspace (such as Bot, worker,
    /// or workflow step chats).
    pub fn restore_and_start_one_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        record: &PersistedChatSession,
    ) {
        self.refresh_host_snapshot();
        if self.session_index(&record.id).is_some() {
            self.focus_session(&record.id, cx);
            return;
        }
        self.restore_session(window, cx, record);
        let Some(index) = self.session_index(&record.id) else {
            return;
        };
        self.active = index;
        if let Some((tab_id, spec)) = self.prepare_restored_record_start(record, cx) {
            if !self.smoke {
                self.spawn_open(tab_id, spec);
            }
        }
        self.emit_active_session(cx);
        cx.notify();
    }

    /// Replay a transcript (Claude/Codex JSONL or Pi messages JSON) into a session.
    pub fn restore_transcript(
        &mut self,
        tab_id: &str,
        transcript: &str,
        cx: &mut Context<Self>,
    ) -> usize {
        let Some(index) = self.session_index(tab_id) else {
            return 0;
        };
        let count = self.sessions[index].state.restore_transcript(transcript);
        self.sync_session(index, cx);
        cx.notify();
        count
    }
    pub(super) fn open_side_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let main_index = {
            let descriptors: Vec<(bool, Option<&str>, &str)> = self
                .sessions
                .iter()
                .map(|slot| {
                    (
                        slot.state.side,
                        slot.state.side_parent.as_deref(),
                        slot.state.tab_id.as_str(),
                    )
                })
                .collect();
            side_panel_main_index(self.active, &descriptors)
        };
        let Some(main_tab_id) = self
            .sessions
            .get(main_index)
            .filter(|slot| !slot.state.side)
            .map(|slot| slot.state.tab_id.clone())
        else {
            return;
        };
        let has_side = self.sessions.iter().any(|slot| {
            slot.state.side
                && side_belongs_to_parent(
                    &main_tab_id,
                    slot.state.side_parent.as_deref(),
                    &slot.state.tab_id,
                    slot.state.side_ordinal,
                )
        });
        self.active = main_index;
        if !has_side {
            let _ = self.open_side_chat(window, cx);
        }
        self.active = main_index;
        self.panel = Some(SidePanel::Side);
        self.emit_active_session(cx);
        cx.notify();
    }
    /// Close one chat session from a tab close button. Keeps the workspace
    /// alive when the last tab is closed (the normal reset path).
    pub fn close_session_tab(&mut self, tab_id: &str, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.session_index(tab_id) else {
            return false;
        };
        match plan_tab_close(&self.close_descriptors(), index, false) {
            TabClosePlan::NotFound | TabClosePlan::BlockedMain => false,
            TabClosePlan::ResetLastSlot { .. } => {
                let target_id = self.sessions[index].state.tab_id.clone();
                if !self.sessions[index].state.side {
                    self.close_side_chats_for_parent(&target_id, None, "parent closed");
                }
                self.active = self
                    .session_index(&target_id)
                    .unwrap_or(0)
                    .min(self.sessions.len().saturating_sub(1));
                self.close_active_session(cx);
                true
            }
            TabClosePlan::Remove { .. } => {
                self.close_session_by_id(tab_id, cx);
                true
            }
        }
    }

    pub(super) fn close_session_by_id(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let Some(index) = self.session_index(tab_id) else {
            return;
        };
        if self.sessions[index].bot_is_main {
            return;
        }
        if let Some(event) = Self::bot_binding_event(&self.sessions[index]) {
            cx.emit(event);
        }
        let was_active = index == self.active;
        let removed = self.sessions.remove(index);
        self.queue_bot_inactive(&removed);
        let detach = removed.workflow_step && removed.workflow_step_live;
        if (removed.state.started || removed.opening) && !detach {
            self.spawn_close_slot(&removed.state.tab_id, removed.pid, true, "closed");
        }
        self.cleanup_hot_checkpoint(&removed.state.tab_id);
        self.follow_loops.retain(|id| *id != removed.state.tab_id);
        if index < self.active {
            self.active = self.active.saturating_sub(1);
        }
        if !removed.state.side {
            self.close_side_chats_for_parent(&removed.state.tab_id, None, "parent closed");
        }
        if self.sessions.is_empty() {
            self.active = 0;
        } else if self.active >= self.sessions.len() {
            self.active = self.sessions.len() - 1;
        }
        if was_active && !self.sessions.is_empty() {
            self.emit_active_session(cx);
        }
        if self.sessions.iter().all(|slot| !slot.state.side) && self.panel == Some(SidePanel::Side) {
            self.panel = None;
        }
        cx.notify();
    }
}
