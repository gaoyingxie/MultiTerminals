//! Session lifecycle, PTY spawning, persistence, git/bot sync, and window close flow.

use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, Window, WindowBounds};
use mt_core::types::{CloseAnswer, Session};
use mt_gpui_bots::BotWorker;
use mt_gpui_chat::model::persist::PersistedChatSession;
use mt_workspace_model::layout::{self as pane_layout, SplitSide};
use mt_workspace_model::workspaces::ProjectRecord as ModelProject;

use crate::chat::AgentKind;
use crate::close_flow::{self, CloseAction, CloseAsk};
use crate::git_meta;
use crate::notify;
use crate::plugins::headless_requested;
use crate::project_layouts::{self, NewTerminalOptions};
use crate::terminal::{
    options_for_session, resolve_terminal_cwd, TerminalStatus, DEFAULT_COLS, DEFAULT_ROWS,
};
use crate::window_state;
use crate::workspace::{project_terminal_cwd, selected_project_name, sidebar_groups};

use super::*;

static LATEST_SAVE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn working_chat_keys(
    chat_ids: Vec<String>,
    bot_thread_working: &std::collections::HashSet<String>,
) -> std::collections::HashSet<String> {
    let mut ids: std::collections::HashSet<String> = chat_ids.into_iter().collect();
    for key in bot_thread_working {
        let session = key.rsplit_once(':').map_or(key.as_str(), |(_, s)| s);
        ids.insert(session.to_string());
    }
    ids
}

pub(super) use super::session_registry::{
    chat_record_from_session, is_chat_surface, merge_chat_sessions, resolve_chat_restore_target,
};
#[cfg(test)]
pub(super) use super::session_registry::same_workspace_path;

impl AppView {
    pub(super) fn chat_record_from_session(session: &Session) -> Option<PersistedChatSession> {
        chat_record_from_session(session)
    }

    #[cfg(test)]
    pub(super) fn session_from_chat_record(record: PersistedChatSession, project_id: String) -> Session {
        super::session_registry::session_from_chat_record(record, project_id)
    }

    #[cfg(test)]
    pub(super) fn is_pristine_chat_placeholder(record: &PersistedChatSession) -> bool {
        super::session_registry::is_pristine_chat_placeholder(record)
    }

    pub(super) fn sync_chat_sessions_to_state(&mut self, cx: &mut Context<Self>) {
        let records = self.chat.read(cx).export_sessions(cx);
        let projects = self.workspace.state.projects.clone();
        let existing = std::mem::take(&mut self.workspace.state.sessions);
        let fallback = self
            .selected_project
            .clone()
            .or_else(|| projects.first().map(|p| p.id.clone()))
            .unwrap_or_default();
        let attention = &self.attention;
        let merged = merge_chat_sessions(
            &projects,
            &existing,
            records,
            &fallback,
            &mut self.chat_placeholder_id,
            &mut self.hydrated_chat_ids,
            |id| attention.has_unread(&notify::session_attention_key(id)),
        );
        let mut latest: Vec<Option<Session>> = merged.into_iter().map(Some).collect();
        let mut slot: HashMap<String, usize> = latest
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.as_ref().map(|s| (s.id.clone(), i)))
            .collect();
        let mut sessions = Vec::with_capacity(existing.len() + latest.len());
        for session in existing {
            if !is_chat_surface(&session) {
                sessions.push(session);
            } else if let Some(i) = slot.remove(&session.id) {
                if let Some(updated) = latest[i].take() {
                    sessions.push(updated);
                }
            }
        }
        sessions.extend(latest.into_iter().flatten());
        self.workspace.state.sessions = sessions;
        if !self.chat.read(cx).active_is_bot() {
            if let Some(active_id) = self.chat.read(cx).active_tab_id() {
                if self.chat_placeholder_id.as_deref() != Some(active_id.as_str()) {
                    self.active_chat_session = Some(active_id);
                }
            }
        }
    }

    pub(super) fn restore_chat_workspace(&mut self, window: &mut Window, active_id: Option<&str>, cx: &mut Context<Self>) {
        if self.active_tab != MainTab::Chat {
            return;
        }
        if let Some(id) = resolve_chat_restore_target(&self.workspace.state.sessions, self.selected_project.as_deref(), active_id) {
            self.hydrate_chat_session(&id, window, cx);
        }
    }

    pub(super) fn hydrate_chat_session(&mut self, session_id: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.chat.update(cx, |c, cx| c.focus_session(session_id, cx)) {
            self.hydrated_chat_ids.insert(session_id.to_string());
            self.active_chat_session = Some(session_id.to_string());
            return true;
        }
        let Some(record) = self
            .workspace
            .state
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .and_then(Self::chat_record_from_session)
        else {
            return false;
        };
        if self.hydrated_chat_ids.is_empty() && !self.chat.read(cx).has_live_non_project_session() {
            self.chat.update(cx, |c, cx| c.restore_and_start_sessions(window, cx, &[record], Some(session_id)));
        } else if self.hydrated_chat_ids.is_empty() {
            self.chat.update(cx, |c, cx| c.restore_and_start_one_session(window, cx, &record));
        } else {
            self.chat.update(cx, |c, cx| {
                c.restore_session(window, cx, &record);
                c.focus_session(session_id, cx);
            });
        }
        let placeholder_removed = self.chat_placeholder_id.as_deref().is_some_and(|placeholder| {
            !self
                .chat
                .read(cx)
                .project_chat_slots()
                .iter()
                .any(|(id, _)| id == placeholder)
        });
        if placeholder_removed {
            self.chat_placeholder_id = None;
        }
        self.hydrated_chat_ids.insert(session_id.to_string());
        self.active_chat_session = Some(session_id.to_string());
        true
    }

    pub(super) fn drop_leaked_chat_placeholder(&mut self) {
        let Some(placeholder) = self.chat_placeholder_id.clone() else {
            return;
        };
        super::session_registry::drop_pristine_placeholder_sessions(
            &mut self.workspace.state.sessions,
            Some(&placeholder),
        );
        if self.active_chat_session.as_deref() == Some(placeholder.as_str()) {
            self.active_chat_session = None;
        }
        if self.workspace.state.active_session_id.as_deref() == Some(placeholder.as_str()) {
            self.workspace.state.active_session_id = None;
        }
    }

    pub(super) fn open_new_chat_for_command(
        &mut self,
        command: Option<&str>,
        title_base: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = self.open_new_chat_for_command_in_cwd(command, title_base, None, window, cx);
    }

    pub(super) fn open_new_chat_for_command_in_cwd(
        &mut self,
        command: Option<&str>,
        title_base: Option<&str>,
        cwd_override: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.pending_chat_open = None;
        self.pending_terminal_follow = None;
        let cwd = cwd_override
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                resolve_terminal_cwd(&self.groups, self.selected_project.as_deref(), &mt_core::paths::home_dir())
            });
        let placeholder = self.chat_placeholder_id.take();
        let created_id = if let Some(agent_cmd) = command.filter(|c| AgentKind::from_command(c).is_some()) {
            let id = mt_core::state::mint_id("s");
            let default_label = AgentKind::from_command(agent_cmd).map_or("Chat", AgentKind::label);
            let explicit_title = title_base.map(str::trim).filter(|t| {
                !t.is_empty() && !t.eq_ignore_ascii_case(default_label) && !t.eq_ignore_ascii_case("Chat")
            });
            let record = PersistedChatSession {
                id: id.clone(),
                agent: agent_cmd.to_string(),
                title: explicit_title.unwrap_or(default_label).to_string(),
                title_auto: explicit_title.is_some().then_some(true),
                cwd,
                conversation_id: None,
                surface: Some("chat".to_string()),
                chat_permission: None,
                chat_model: None,
                chat_draft: None,
                chat_drafts: None,
                chat_draft_index: None,
                chat_provider: None,
                chat_effort: None,
                chat_thinking: None,
                chat_delivery_ledger: None,
                side: None,
                side_ordinal: None,
            };
            self.chat.update(cx, |c, cx| {
                c.restore_session(window, cx, &record);
                if let Some(old_id) = placeholder.as_deref() { let _ = c.close_session(old_id, cx); }
                c.focus_session(&id, cx);
            });
            self.hydrated_chat_ids.insert(id.clone());
            self.active_chat_session = Some(id.clone());
            Some(id)
        } else {
            self.chat.update(cx, |c, cx| {
                c.new_chat_session(window, cx);
                if let Some(old_id) = placeholder.as_deref() { let _ = c.close_session(old_id, cx); }
            });
            let id = self.chat.read(cx).active_tab_id();
            if let Some(ref tab_id) = id {
                self.hydrated_chat_ids.insert(tab_id.clone());
                self.active_chat_session = Some(tab_id.clone());
            }
            id
        };
        self.select_tab(MainTab::Chat, cx);
        self.sync_chat_sessions_to_state(cx);
        self.persist_state();
        created_id
    }

    pub(super) fn open_restored_sessions(&mut self, session_ids: &[String], cx: &mut Context<Self>) {
        for sid in session_ids {
            if !self.workspace.state.sessions.iter().any(|s| s.id == *sid && is_chat_surface(s)) {
                self.ensure_session_started(sid, cx);
            }
        }
    }

    pub(super) fn ensure_session_started(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if !self.workspace.state.sessions.iter().any(|s| s.id == session_id) {
            return;
        }
        self.ensure_terminal_view(session_id, cx);
        if self.terminals.get(session_id).is_none_or(|tab| tab.started) {
            return;
        }
        self.start_session_pty(session_id, cx);
    }

    fn start_session_pty(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let Some(session) = self.workspace.state.sessions.iter().find(|s| s.id == session_id).cloned() else { return };
        let view = self.ensure_terminal_view(session_id, cx);
        let link_cwd = if session.cwd.trim().is_empty() {
            resolve_terminal_cwd(&self.groups, self.selected_project.as_deref(), &mt_core::paths::home_dir())
        } else {
            session.cwd.clone()
        };
        view.update(cx, |v, cx| {
            v.set_link_cwd(link_cwd);
            v.set_home_dir(Some(mt_core::paths::home_dir()));
            cx.notify();
        });
        if let Some(tab) = self.terminals.get_mut(session_id) {
            tab.started = true;
            tab.status = TerminalStatus::Starting;
        }
        self.pending_terminal_focus = true;

        if self.smoke {
            let dry = match mt_core::runtime::resolve(&mt_core::paths::user_data_dir()) {
                Some(_) => TerminalStatus::DryRun("Terminal pane rendered (smoke mode: shell not launched)".to_string()),
                None => TerminalStatus::Failed("no terminal daemon found (set MT_DAEMON_EXE or build daemon/)".to_string()),
            };
            if matches!(dry, TerminalStatus::Failed(_)) {
                self.status = "Terminal daemon unavailable".to_string();
            }
            if let Some(tab) = self.terminals.get_mut(session_id) {
                tab.status = dry;
            }
            cx.notify();
            return;
        }

        let (client, sender, settings_shell, sid) = (
            Arc::clone(&self.pty_client),
            self.bridge.sender(),
            self.settings.shell.clone(),
            session_id.to_string(),
        );
        match self.bridge.handle() {
            Ok(handle) => {
                drop(handle.spawn_blocking(move || {
                    let default_shell = mt_core::shell::default_shell();
                    let options = options_for_session(&session, &default_shell, settings_shell.as_deref(), DEFAULT_COLS, DEFAULT_ROWS);
                    let result = client.create(&options);
                    let _ = sender.send(AppMessage::TerminalCreatedFor { session_id: sid, result });
                }));
            }
            Err(error) => {
                if let Some(tab) = self.terminals.get_mut(session_id) {
                    tab.status = TerminalStatus::Failed(format!("background runtime unavailable: {error}"));
                }
                self.status = format!("Terminal failed: {error}");
            }
        }
        cx.notify();
    }

    pub(super) fn retry_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(sid) = self.active_session.clone() else { return };
        if !self.terminals.get(&sid).is_some_and(|t| t.status.is_retryable()) {
            return;
        }
        if let Some(view) = self.terminals.get(&sid).map(|t| t.view.clone()) {
            view.update(cx, |v, cx| {
                v.terminal_mut().reset();
                cx.notify();
            });
        }
        if let Some(tab) = self.terminals.get_mut(&sid) {
            tab.started = false;
        }
        self.ensure_session_started(&sid, cx);
    }

    pub(super) fn new_terminal_tab(
        &mut self,
        pane_anchor: Option<String>,
        command: Option<String>,
        title_base: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.new_terminal_tab_with_shell(pane_anchor, command, title_base, None, cx);
    }

    pub(super) fn new_terminal_tab_with_shell(
        &mut self,
        pane_anchor: Option<String>,
        command: Option<String>,
        title_base: Option<String>,
        shell: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = self
            .selected_project
            .as_deref()
            .and_then(|id| self.workspace.state.projects.iter().find(|p| p.id == id))
            .cloned()
        else {
            self.status = "Add a project first".to_string();
            cx.notify();
            return;
        };
        let model = ModelProject {
            id: p.id.clone(),
            name: p.name,
            path: p.path,
            collapsed: p.collapsed,
            workspace_id: p.workspace_id,
        };
        let cwd = project_terminal_cwd(&model, self.git_meta.get(&p.id));
        self.open_new_terminal(
            NewTerminalOptions {
                project_id: Some(p.id),
                cwd: Some(cwd),
                pane_anchor,
                command,
                shell,
                title_base,
                session_id: None,
                handoff_doc: None,
                conversation_id: None,
            },
            cx,
        );
    }

    fn apply_created_terminal(
        &mut self,
        out: project_layouts::NewTerminalOutcome,
        activate_terminal_tab: bool,
        verb: &str,
        cx: &mut Context<Self>,
    ) {
        self.clear_orch_overlay(cx);
        self.layout = out.layout;
        self.active_session = Some(out.focus);
        self.selected_project = self.workspace.state.active_project_id.clone();
        self.groups = sidebar_groups(&self.workspace.state);
        if activate_terminal_tab {
            self.active_tab = MainTab::Terminal;
            self.pending_chat_open = None;
        }
        self.pending_terminal_focus = true;
        self.ensure_session_started(&out.session.id, cx);
        self.status = format!("{verb}: {}", out.session.title);
        self.persist_state();
    }

    pub(super) fn open_new_terminal(&mut self, options: NewTerminalOptions, cx: &mut Context<Self>) {
        match project_layouts::new_terminal(&mut self.workspace.state, self.layout.as_ref(), options) {
            Ok(out) => self.apply_created_terminal(out, true, "New terminal", cx),
            Err(error) => self.status = error,
        }
        cx.notify();
    }

    pub(super) fn split_active_terminal(&mut self, side: SplitSide, cx: &mut Context<Self>) {
        let Some(anchor) = self.active_session.clone() else {
            self.status = "Open a terminal first".to_string();
            cx.notify();
            return;
        };
        match project_layouts::split_terminal(&mut self.workspace.state, self.layout.as_ref(), &anchor, side) {
            Ok(out) => self.apply_created_terminal(out, false, "Split terminal", cx),
            Err(error) => self.status = error,
        }
        cx.notify();
    }

    pub(super) fn close_session_tab(&mut self, session_id: &str, cx: &mut Context<Self>) {
        self.clear_orch_overlay(cx);
        let outcome = project_layouts::close_session(&mut self.workspace.state, self.layout.clone(), session_id);
        let Some(removed) = outcome.removed else {
            self.status = "Terminal not found".to_string();
            cx.notify();
            return;
        };
        self.attention.forget(&notify::session_attention_key(&removed.id));
        self.background_agent_trackers.remove(&removed.id);
        self.live_titles.remove(&removed.id);
        let (removed_id, removed_title, removed_conv) = (removed.id.clone(), removed.title.clone(), removed.conversation_id.clone());
        if let Ok(handle) = self.bridge.handle() {
            let (client, sender) = (Arc::clone(&self.pty_client), self.bridge.sender());
            drop(handle.spawn_blocking(move || {
                client.terminate(&removed_id);
                let stopped = mt_core::orchestration::close_workers_for_session(&removed_id, removed_conv.as_deref());
                if stopped > 0 {
                    let _ = sender.send(AppMessage::ClosedTerminalStopped { title: removed_title, stopped });
                }
            }));
        } else {
            self.pty_client.terminate(&removed.id);
            let _ = mt_core::orchestration::close_workers_for_session(&removed.id, removed.conversation_id.as_deref());
        }
        self.chat.update(cx, |c, cx| c.close_terminal_follow(&removed.id, cx));
        self.terminals.remove(&removed.id);
        self.layout = outcome.layout;
        self.active_session = outcome.next_focus.clone();
        self.selected_project = self.workspace.state.active_project_id.clone();
        self.groups = sidebar_groups(&self.workspace.state);
        self.pending_terminal_focus = true;
        if let Some(next_id) = outcome.next_focus.as_deref() {
            self.ensure_session_started(next_id, cx);
        }
        self.status = format!("Closed terminal: {}", removed.title);
        self.persist_state();
        cx.notify();
    }

    pub(super) fn leave_split(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let Some(session) = self.workspace.state.sessions.iter().find(|s| s.id == session_id).cloned() else {
            self.status = "Terminal not found".to_string();
            cx.notify();
            return;
        };
        let host = self.workspace.state.active_project_id.clone();
        if host.as_deref() != Some(session.project_id.as_str()) {
            if let Some(host_id) = host {
                let (layout, focus) = project_layouts::restore_project_layout(&self.workspace.state, &host_id, None);
                let visible = layout.as_ref().map(|t| pane_layout::visible_sessions(Some(t))).unwrap_or_default();
                self.layout = layout;
                self.active_session = focus;
                self.selected_project = Some(host_id);
                self.groups = sidebar_groups(&self.workspace.state);
                self.pending_terminal_focus = true;
                self.open_restored_sessions(&visible, cx);
                self.persist_state();
                self.status = "Returned to this project's layout".to_string();
                cx.notify();
            }
            return;
        }
        let target = pane_layout::sibling_pane(self.layout.as_ref(), session_id).and_then(|sib| {
            if !sib.active.is_empty() { Some(sib.active) } else { sib.tabs.first().cloned() }
        });
        let Some(target) = target else {
            self.status = "Terminal is not in a split".to_string();
            cx.notify();
            return;
        };
        if let Some(next) = pane_layout::move_tab(self.layout.as_ref(), session_id, &target) {
            self.layout = Some(next);
            self.active_session = Some(session_id.to_string());
            self.selected_project = self.workspace.state.active_project_id.clone();
            self.groups = sidebar_groups(&self.workspace.state);
            self.pending_terminal_focus = true;
            self.persist_state();
            self.status = "Left the split".to_string();
        }
        cx.notify();
    }

    pub(super) fn close_chat_session_tab(&mut self, session_id: &str, cx: &mut Context<Self>) {
        self.clear_orch_overlay(cx);
        self.close_chat_session_tab_inner(session_id, false, false, cx);
    }

    pub(super) fn close_bots_chat_session(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let archived = self.plugins.bots.read(cx, |v| v.state().snapshot.bots.iter().any(|b| b.sessions.iter().any(|s| s.id == session_id && s.archived))).unwrap_or(false);
        self.clear_orch_overlay(cx);
        self.close_chat_session_tab_inner(session_id, true, archived, cx);
    }

    fn close_chat_session_tab_inner(&mut self, session_id: &str, allow_bot_main: bool, skip_worker_stop: bool, cx: &mut Context<Self>) {
        if pane_layout::contains_session(self.layout.as_ref(), session_id) {
            self.layout = pane_layout::close_tab(self.layout.as_ref(), session_id).root;
        }
        self.attention.forget(&notify::session_attention_key(session_id));
        let was_hydrated = self.hydrated_chat_ids.remove(session_id);
        if !skip_worker_stop {
            let stop_id = session_id.to_string(); let stop_conv = self.workspace.state.sessions.iter().find(|s| s.id == session_id).and_then(|s| s.conversation_id.clone());
            if let Ok(handle) = self.bridge.handle() {
                drop(handle.spawn_blocking(move || { let _ = mt_core::orchestration::close_workers_for_session(&stop_id, stop_conv.as_deref()); }));
            } else {
                let _ = mt_core::orchestration::close_workers_for_session(session_id, stop_conv.as_deref());
            }
        }
        let closed_in_chat = self.chat.update(cx, |c, cx| if allow_bot_main { c.close_archived_bot_session(session_id, cx) } else { c.close_session_tab(session_id, cx) });
        let before = self.workspace.state.sessions.len();
        self.workspace.state.sessions.retain(|s| s.id != session_id);
        let removed_from_state = self.workspace.state.sessions.len() != before;
        if self.active_chat_session.as_deref() == Some(session_id) {
            self.active_chat_session = None;
        }
        if closed_in_chat || was_hydrated || removed_from_state {
            self.sync_chat_sessions_to_state(cx);
            self.groups = sidebar_groups(&self.workspace.state);
            self.persist_state();
            self.status = "Closed chat".to_string();
        }
        cx.notify();
    }

    pub(super) fn focus_or_add_session(&mut self, session_id: &str, pane_anchor: Option<&str>, cx: &mut Context<Self>) {
        self.clear_orch_overlay(cx);
        if !self.workspace.state.sessions.iter().any(|s| s.id == session_id) {
            return;
        }
        self.layout = project_layouts::focus_session(&mut self.workspace.state, self.layout.as_ref(), session_id, pane_anchor);
        self.active_session = Some(session_id.to_string());
        self.selected_project = self.workspace.state.active_project_id.clone();
        self.groups = sidebar_groups(&self.workspace.state);
        self.pending_terminal_focus = true;
        self.ensure_session_started(session_id, cx);
        self.persist_state();
        cx.notify();
    }

    pub(super) fn show_session(&mut self, session_id: &str, cx: &mut Context<Self>) {
        self.clear_orch_overlay(cx);
        let Some(session) = self.workspace.state.sessions.iter().find(|s| s.id == session_id).cloned() else {
            self.status = "Terminal not found".to_string();
            cx.notify();
            return;
        };
        let on_screen = pane_layout::contains_session(self.layout.as_ref(), session_id);
        if self.selected_project.as_deref() != Some(session.project_id.as_str()) && !on_screen {
            self.switch_to_project(&session.project_id, Some(session_id), cx);
            return;
        }
        self.chat.update(cx, |c, cx| c.close_terminal_follow(session_id, cx));
        self.active_tab = MainTab::Terminal;
        self.focus_or_add_session(session_id, None, cx);
    }

    pub(super) fn switch_to_project(&mut self, project_id: &str, preferred_session: Option<&str>, cx: &mut Context<Self>) {
        self.clear_orch_overlay(cx);
        let (target_tab, chat_target) = self.project_default_tab(project_id);
        if self.active_tab != target_tab {
            self.select_tab(target_tab, cx);
        }
        let out = project_layouts::switch_project(&mut self.workspace.state, self.layout.as_ref(), project_id, preferred_session);
        self.layout = out.layout;
        self.active_session = out.focus;
        self.selected_project = self.workspace.state.active_project_id.clone();
        self.groups = sidebar_groups(&self.workspace.state);
        self.pending_terminal_focus = target_tab == MainTab::Terminal;
        if let Some(chat_id) = chat_target {
            self.active_chat_session = Some(chat_id.clone());
            self.pending_chat_open = Some(chat_id);
            self.pending_terminal_follow = None;
        }
        for id in &out.sessions_to_open {
            self.ensure_session_started(id, cx);
        }
        let cwd = resolve_terminal_cwd(&self.groups, self.selected_project.as_deref(), &mt_core::paths::home_dir());
        let project_name = selected_project_name(&self.groups, self.selected_project.as_deref());
        self.chat.update(cx, |c, cx| c.set_project_context(cwd, project_name.clone(), cx));
        self.refresh_git_meta(project_id.to_string());
        if let Some(name) = project_name {
            self.status = format!("Selected project: {name}");
        }
        self.persist_state();
        cx.notify();
    }

    fn prepare_state_snapshot(&mut self) -> mt_core::types::PersistedState {
        if let Some(active) = self.selected_project.clone() {
            project_layouts::remember_active_layout(
                &mut self.workspace.state,
                self.layout.as_ref(),
                Some(&active),
                self.active_session.as_deref(),
            );
        }
        self.workspace.state.active_project_id = self.selected_project.clone();
        self.workspace.state.active_session_id = if self.active_tab == MainTab::Chat {
            self.active_chat_session.clone().or_else(|| self.active_session.clone())
        } else {
            self.active_session.clone()
        };
        self.workspace.state.clone()
    }

    pub(super) fn handle_save_result(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) if self.save_error_active => {
                self.save_error_active = false;
                if self.state_warning.as_deref().is_some_and(|w| w.starts_with("Could not save")) {
                    self.state_warning = None;
                }
                self.set_toast("Workspace saved", false);
            }
            Ok(()) => {}
            Err(error) => self.report_save_failure(error),
        }
    }

    pub(super) fn persist_state(&mut self) {
        let snapshot = self.prepare_state_snapshot();
        if !self.persistence.is_persistent() {
            return;
        }
        self.save_debounce_gen = self.save_debounce_gen.wrapping_add(1);
        let gen = self.save_debounce_gen;
        LATEST_SAVE_GEN.store(gen, std::sync::atomic::Ordering::SeqCst);
        if let Ok(handle) = self.bridge.handle() {
            let (persistence, sender) = (self.persistence.clone(), self.bridge.sender());
            drop(handle.spawn(async move {
                tokio::time::sleep(Duration::from_millis(400)).await;
                if LATEST_SAVE_GEN.load(std::sync::atomic::Ordering::SeqCst) != gen {
                    return;
                }
                let result = tokio::task::spawn_blocking(move || persistence.save_state(&snapshot))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
                let _ = sender.send(AppMessage::SaveResult(result));
            }));
        } else {
            let result = self.persistence.save_state(&snapshot);
            self.handle_save_result(result);
        }
    }

    pub(super) fn persist_state_now(&mut self) {
        self.save_debounce_gen = self.save_debounce_gen.wrapping_add(1);
        LATEST_SAVE_GEN.store(self.save_debounce_gen, std::sync::atomic::Ordering::SeqCst);
        let snapshot = self.prepare_state_snapshot();
        let result = self.persistence.save_state(&snapshot);
        self.handle_save_result(result);
    }

    pub(super) fn refresh_git_meta(&mut self, project_id: String) {
        let Some(path) = self.workspace.state.projects.iter().find(|p| p.id == project_id).map(|p| p.path.clone()) else {
            self.git_meta.remove(&project_id);
            return;
        };
        if let Ok(handle) = self.bridge.handle() {
            let sender = self.bridge.sender();
            drop(handle.spawn_blocking(move || {
                let meta = git_meta::probe_git_meta(&path);
                let _ = sender.send(AppMessage::GitMeta { project_id, meta });
            }));
        }
    }

    pub(super) fn refresh_all_git(&mut self) {
        let ids: Vec<String> = self.workspace.state.projects.iter().map(|p| p.id.clone()).collect();
        for id in ids {
            self.refresh_git_meta(id);
        }
    }

    pub(super) fn toggle_collapse_all_workspaces(&mut self) {
        let any_open = self.workspace.state.workspaces.iter().any(|w| !w.collapsed);
        for ws in &mut self.workspace.state.workspaces {
            ws.collapsed = any_open;
        }
        self.groups = sidebar_groups(&self.workspace.state);
        self.persist_state();
    }

    pub(super) fn sync_bots_projects(&mut self, cx: &mut Context<Self>) {
        if self.plugins.bots.is_mounted() {
            let projects = self
                .workspace
                .state
                .projects
                .iter()
                .map(|p| mt_plugin_bots::types::BotLinkedProject {
                    project_id: p.id.clone(),
                    name: p.name.clone(),
                    path: p.path.clone(),
                })
                .collect();
            self.plugins.bots.update(cx, |v, cx| v.set_known_projects(projects, cx));
        }
    }

    pub(super) fn sync_bots_agents(&mut self, cx: &mut Context<Self>) {
        if self.plugins.bots.is_mounted() {
            let agents = self
                .agents
                .as_deref()
                .unwrap_or_default()
                .iter()
                .filter_map(|a| match a.command.as_str() {
                    "pi" => Some(mt_plugin_bots::types::BotAgent::Pi),
                    "claude" => Some(mt_plugin_bots::types::BotAgent::Claude),
                    "codex" => Some(mt_plugin_bots::types::BotAgent::Codex),
                    _ => None,
                })
                .collect();
            self.plugins.bots.update(cx, |v, cx| v.set_available_agents(agents, cx));
        }
    }

    pub(super) fn sync_bot_workers(&mut self, cx: &mut Context<Self>) {
        if self.plugins.bots.cloned().is_none() {
            return;
        }
        // Fetch worker list off the UI thread: in host mode `list_workers` is an
        // IPC RPC and must never block the window.
        let task = cx
            .background_executor()
            .spawn(async { mt_core::orchestration::list_workers(None) });
        cx.spawn(async move |this, cx| {
            let workers = task.await;
            let _ = this.update(cx, |view, cx| view.apply_bot_workers_snapshot(workers, cx));
        })
        .detach();
    }

    fn apply_bot_workers_snapshot(
        &mut self,
        workers: Vec<mt_core::orchestration::WorkerRecord>,
        cx: &mut Context<Self>,
    ) {
        let Some(bots) = self.plugins.bots.cloned() else { return };
        let workers: Vec<BotWorker> = workers
            .into_iter()
            .filter(|w| w.status != mt_core::orchestration::WorkerStatus::Cancelled)
            .map(|w| {
                let bot_id = bots
                    .read(cx)
                    .state()
                    .snapshot
                    .bots
                    .iter()
                    .find(|b| {
                        b.id == w.parent_session_id
                            || b.sessions.iter().any(|s| {
                                s.id == w.parent_session_id
                                    || s.session_id == w.parent_session_id
                                    || s.id == w.tab_id
                                    || s.session_id == w.tab_id
                            })
                    })
                    .map_or_else(|| w.parent_session_id.clone(), |b| b.id.clone());
                let status = match w.status {
                    mt_core::orchestration::WorkerStatus::Running => "running",
                    mt_core::orchestration::WorkerStatus::WaitingAnswer => "waiting_answer",
                    mt_core::orchestration::WorkerStatus::Completed => "done",
                    mt_core::orchestration::WorkerStatus::Failed => "failed",
                    mt_core::orchestration::WorkerStatus::Cancelled => "cancelled",
                    mt_core::orchestration::WorkerStatus::Interrupted => "interrupted",
                };
                BotWorker {
                    id: w.id,
                    bot_id,
                    bot_item_id: w.bot_item_id,
                    title: w.title,
                    status: status.to_string(),
                    waiting_approval: w.waiting_approval,
                    created_at: w.created_at,
                    stalled: w.stalled,
                    approval_tool: w.approval_tool,
                    pending_question: w.pending_question.map(|q| q.question),
                }
            })
            .collect();
        #[cfg(any(test, feature = "test-fixtures"))]
        let workers = if crate::plugins::e2e_fixture_working_on_requested() {
            mt_gpui_bots::headless::fixture_working_on_workers()
        } else {
            workers
        };
        bots.update(cx, |v, cx| v.set_workers(workers, cx));
    }

    pub(super) fn load_agents(&mut self) {
        if let Ok(handle) = self.bridge.handle() {
            let sender = self.bridge.sender();
            drop(handle.spawn_blocking(move || {
                let list = mt_core::agents::list_agents()
                    .into_iter()
                    .map(|a| AgentEntry { command: a.command, label: a.label })
                    .collect();
                let _ = sender.send(AppMessage::Agents(list));
            }));
        }
    }

    pub(super) fn ensure_e2e_terminal(&mut self, cx: &mut Context<Self>) {
        if self.smoke || self.layout.is_some() || self.selected_project.is_none() {
            return;
        }
        if std::env::var("MT_GPUI_E2E_TERMINAL_CMD").unwrap_or_default().trim().is_empty() {
            return;
        }
        self.new_terminal_tab(None, None, None, cx);
        self.status = "E2E terminal started".to_string();
    }

    pub(super) fn capture_window_bounds(&mut self, window: &Window) {
        let scale = Some(f64::from(window.scale_factor()));
        let (observed, maximized) = match window.window_bounds() {
            WindowBounds::Windowed(b) => (
                Some((
                    f64::from(b.origin.x.as_f32()),
                    f64::from(b.origin.y.as_f32()),
                    f64::from(b.size.width.as_f32()),
                    f64::from(b.size.height.as_f32()),
                )),
                false,
            ),
            WindowBounds::Maximized(_) | WindowBounds::Fullscreen(_) => (None, true),
        };
        self.workspace.state.window =
            window_state::merge_captured_with_scale(&self.workspace.state.window, observed, maximized, scale);
    }

    fn live_daemon_session_count(&self) -> usize {
        let alive = self.pty_client.list().iter().filter(|s| s.alive).count();
        if alive > 0 {
            alive
        } else {
            self.terminals.values().filter(|t| matches!(t.status, TerminalStatus::Running { .. })).count()
        }
    }

    pub(super) fn flush_bot_bindings_sync(&mut self, cx: &mut Context<Self>) {
        let Some(bots) = self.plugins.bots.cloned() else { return };
        for (bot_id, thread_id, conversation, title, title_auto) in self.chat.read(cx).bot_bindings() {
            bots.update(cx, |v, _| {
                let conv = conversation.as_deref().filter(|s| !s.trim().is_empty());
                let _ = v.persist_thread_binding_opt_sync(&bot_id, &thread_id, conv, &title, title_auto);
            });
        }
    }

    fn working_chat_answer_count(&self, cx: &Context<Self>) -> usize {
        working_chat_keys(self.chat.read(cx).working_answer_tab_ids(), &self.bot_thread_working).len()
    }

    fn flush_before_close(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.flush_bot_bindings_sync(cx);
        self.capture_window_bounds(window);
        self.chat.update(cx, |chat, _| chat.flush_hot_checkpoints());
        self.persist_state_now();
        mt_gpui_browser::close(cx); mt_core::host_spi::set_browser_open(false);
        self.close_all_pptx_reviewers(cx);
    }

    pub(super) fn on_should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.sync_chat_sessions_to_state(cx);
        if close_flow::skip_close_prompt(self.smoke, headless_requested()) {
            self.flush_before_close(window, cx);
            return true;
        }
        match self.close_controller.claim_close() {
            CloseAsk::AlreadyAsking => false,
            CloseAsk::Close => {
                self.flush_before_close(window, cx);
                true
            }
            CloseAsk::Ask => {
                let running = self.live_daemon_session_count();
                let working = self.working_chat_answer_count(cx);
                match close_flow::close_prompt_with_host(running, working, self.agent_host_active) {
                    None => {
                        self.close_controller.allow_close();
                        self.flush_before_close(window, cx);
                        true
                    }
                    Some(prompt) => {
                        self.close_prompt = Some(prompt);
                        cx.notify();
                        false
                    }
                }
            }
        }
    }

    pub(super) fn request_exit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.on_should_close(window, cx) {
            cx.quit();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CloseCleanupPlan {
    pub stop_orchestration: bool,
    pub shutdown_all_backend: bool,
    pub clear_hot_checkpoints: bool,
    pub disconnect_backend: bool,
    pub shutdown_host_daemon: bool,
}

/// Close-cleanup policy for the close modal.
///
/// - `KeepAndClose` ("Keep running in background" / "Keep terminals"): detaches
///   the UI from backend/host connections and never stops chat sessions or host
///   orchestration.
/// - `KillAndClose` ("Quit completely" / Kill all): stops orchestration
///   background and all chat sessions on the backend(s) regardless of whether
///   local or host mode is active, and shuts down the host daemon when host
///   mode is active.
pub(super) fn close_cleanup_plan(
    action: close_flow::CloseAction,
    host_active: bool,
) -> CloseCleanupPlan {
    match action {
        close_flow::CloseAction::Cancel => CloseCleanupPlan {
            stop_orchestration: false,
            shutdown_all_backend: false,
            clear_hot_checkpoints: false,
            disconnect_backend: false,
            shutdown_host_daemon: false,
        },
        close_flow::CloseAction::KeepAndClose => CloseCleanupPlan {
            stop_orchestration: false,
            shutdown_all_backend: false,
            clear_hot_checkpoints: false,
            disconnect_backend: true,
            shutdown_host_daemon: false,
        },
        close_flow::CloseAction::KillAndClose => CloseCleanupPlan {
            stop_orchestration: true,
            shutdown_all_backend: true,
            clear_hot_checkpoints: true,
            disconnect_backend: true,
            shutdown_host_daemon: host_active,
        },
    }
}

impl AppView {
    pub(super) fn answer_close(&mut self, answer: CloseAnswer, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_chat_sessions_to_state(cx);
        let action = close_flow::close_action(answer);
        let host_selected = self.agent_host_active
            || self.chat.read(cx).agent_host_enabled()
            || mt_core::agent_host::launch_active();
        let plan = close_cleanup_plan(action, host_selected);
        match action {
            CloseAction::Cancel => {
                self.close_prompt = None;
                self.close_controller.release_close();
                cx.notify();
            }
            CloseAction::KeepAndClose => {
                self.close_prompt = None;
                self.close_controller.allow_close();
                self.flush_before_close(window, cx);
                if plan.disconnect_backend {
                    self.chat.update(cx, |chat, _| chat.disconnect_backend());
                }
                self.pty_client.disconnect();
                cx.quit();
            }
            CloseAction::KillAndClose => {
                self.close_prompt = None;
                self.close_controller.allow_close();
                self.pty_client.shutdown();
                self.pty_client.disconnect();
                self.flush_before_close(window, cx);
                if plan.stop_orchestration {
                    mt_core::orchestration::shutdown_background();
                }
                self.chat.update(cx, |chat, _| {
                    if plan.shutdown_all_backend {
                        chat.shutdown_all_backend();
                    }
                    if plan.clear_hot_checkpoints {
                        chat.clear_hot_checkpoints();
                    }
                    if plan.disconnect_backend {
                        chat.disconnect_backend();
                    }
                });
                if plan.shutdown_host_daemon {
                    let _ = mt_core::agent_host::shutdown_host(&mt_core::paths::user_data_dir());
                }
                cx.quit();
            }
        }
    }
}
