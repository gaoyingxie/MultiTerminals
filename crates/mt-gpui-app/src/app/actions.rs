//! Commands, shortcuts, menus, context actions, prompts, and workspace mutations.

use std::collections::HashSet;
use std::sync::Arc;

use mt_core::agent_host::ChatBackend;

use gpui::{px, Context, Entity, ExternalPaths, Focusable, KeyDownEvent, Window};
use mt_core::platform::PlatformOps;
use mt_core::types::{CloseAnswer, DefaultSurface, TranscriptRef};
use mt_gpui_chat::model::continuation::{
    build_continuation_prompt, ContinuationMode, ContinuationSource,
};
use mt_gpui_shell::menu::MenuItem;
use mt_gpui_shell::shortcuts::ShellAction;
use mt_gpui_terminal::TerminalView;
use mt_gpui_theme::apply_theme;
use mt_workspace_model::layout::{self as pane_layout, SplitSide};

use crate::actions::{self, KeyIntercept, MenuEffect};
use crate::context_menu::{self, ContextAction, ContextTarget, ShellEntry};
use crate::drop_paths::DropAction;
use crate::menu_ui::{self, MenuNav, MenuOutcome};
use crate::notify;
use crate::plugins::headless_requested;
use crate::project_layouts::{self, NewTerminalOptions};
use crate::settings::{AppTheme, SettingsState, FONT_SIZE_STEP};
use crate::terminal::TerminalStatus;
use crate::updates::{self, UpdateCommand};
use crate::workspace::{
    add_project, add_workspace, edit_project_path, remove_project, remove_workspace,
    rename_project, rename_workspace, sidebar_groups, toggle_project_collapsed,
    toggle_workspace_collapsed,
};

use super::plugin_surface::PluginSurface;
use super::session_registry::SurfaceSwitchPlan;
use super::*;

pub(super) use super::session_registry::preferred_chat_session;

pub(crate) fn chat_agent_host_toggle_message(
    setting_enabled: bool,
    active_host: bool,
    env_override: Option<&str>,
) -> String {
    let current_backend = if active_host { "the agent host" } else { "the in-process backend" };
    if let Some(val) = env_override.map(str::trim).filter(|v| matches!(*v, "1" | "0")) {
        return format!(
            "Background chat keepalive preference saved, but MT_AGENT_HOST={val} overrides it on launch. Restarting with the same MT_AGENT_HOST keeps {}; this window is unchanged.",
            if val == "1" { "the agent host" } else { "the in-process backend" }
        );
    }
    let word = if setting_enabled { "enabled" } else { "disabled" };
    if setting_enabled == active_host {
        format!("Background chat keepalive {word}; this window is already using {current_backend}.")
    } else {
        format!(
            "Background chat keepalive {word} for the next launch. Takes effect only after restarting the app; this window keeps using {current_backend}."
        )
    }
}

fn menu_item(id: &str, label: &str, group_start: bool) -> MenuItem {
    MenuItem {
        id: id.to_string(),
        label: label.to_string(),
        action: None,
        shortcut: None,
        value: None,
        checked: None,
        group_start,
        info: false,
        submenu: Vec::new(),
    }
}

fn close_chat_process_sync(
    backend: &Arc<dyn ChatBackend>,
    tab_id: &str,
    pid: Option<u32>,
    was_started: bool,
) {
    if !was_started {
        return;
    }
    let _ = backend.close_if_pid(tab_id, pid, "switch-to-terminal");
}

/// The shell settings rows plus the `Terminal >` submenu migrated from the removed drawer.
pub(super) fn gear_menu_items_for(settings: &SettingsState, shells: &[ShellEntry], version: &str) -> Vec<MenuItem> {
    let mut items = mt_gpui_shell::menu::settings_menu(&settings.to_settings(), version);
    let at = items.iter().position(|item| item.id == "settings.notifications").unwrap_or(items.len());
    items.insert(at, actions::terminal_menu(settings, shells));
    items
}

impl AppView {
    fn for_each_terminal(&self, cx: &mut Context<Self>, mut f: impl FnMut(&mut TerminalView, &mut Context<TerminalView>)) {
        let views: Vec<Entity<TerminalView>> = self.terminals.values().map(|t| t.view.clone()).collect();
        for view in views {
            view.update(cx, |v, cx| f(v, cx));
        }
    }

    fn apply_live_settings_to_views(&mut self, cx: &mut Context<Self>) {
        self.apply_font_size(cx);
        self.apply_chat_width(cx);
        self.apply_scrollback(cx);
        self.apply_pptx_reviewer_enabled(cx);
        self.sync_plugin_host_width(cx);
    }

    pub(super) fn commit_settings(&mut self, cx: &mut Context<Self>) {
        let saved = self.settings.to_settings();
        self.workspace.state.settings = saved.clone();
        self.settings = SettingsState::from_settings(&saved);
        self.apply_live_settings_to_views(cx);
        self.persist_state();
        cx.notify();
    }

    pub(super) fn update_settings(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut SettingsState)) {
        change(&mut self.settings);
        self.commit_settings(cx);
    }

    pub(super) fn preview_settings(&mut self, change: impl FnOnce(&mut SettingsState), cx: &mut Context<Self>) {
        change(&mut self.settings);
        self.apply_live_settings_to_views(cx);
        cx.notify();
    }

    pub(super) fn copy_text_to_clipboard(&mut self, text: &str, ok_msg: &str) {
        match self.platform.write_clipboard_text(text) {
            Ok(()) => {
                self.status = ok_msg.to_string();
                self.set_toast(ok_msg, false);
            }
            Err(error) => self.status = format!("Clipboard failed: {error}"),
        }
    }

    fn dismiss_active_plugin_overlay(&mut self, cx: &mut Context<Self>) -> bool {
        let close_chat = |chat: &Entity<ChatWorkspace>, cx: &mut Context<Self>| {
            chat.update(cx, |c, cx| {
                let closed = c.dismiss_transient_popups(cx);
                if closed { cx.notify(); }
                closed
            })
        };
        if let Some(surface) = PluginSurface::from_tab(self.active_tab) {
            let closed = self.plugins.dismiss_overlay(surface, cx);
            return closed || (surface == PluginSurface::Bots && close_chat(&self.chat, cx));
        }
        self.active_tab == MainTab::Chat && close_chat(&self.chat, cx)
    }

    fn close_other_sessions(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let Some(layout) = self.layout.clone() else { return };
        let box_all = pane_layout::Box { x: 0.0, y: 0.0, w: 100_000.0, h: 100_000.0 };
        let others: Vec<String> = pane_layout::panes(Some(&layout), box_all)
            .into_iter()
            .find(|pb| pb.tabs.iter().any(|id| id == session_id))
            .map(|pb| pb.tabs.into_iter().filter(|id| id != session_id).collect())
            .unwrap_or_default();
        for id in others {
            self.close_session_tab(&id, cx);
        }
        self.status = "Closed other terminals".to_string();
        cx.notify();
    }

    fn apply_theme_to_views(&mut self, cx: &mut Context<Self>) {
        let graphite = *self.settings.theme.graphite();
        apply_theme(cx, &graphite);
        self.for_each_terminal(cx, |v, cx| v.set_theme(graphite, cx));
        self.chat.update(cx, |c, cx| c.set_theme(graphite, cx));
        self.plugins.set_theme(graphite, cx);
        self.review.update(cx, |v, cx| v.set_theme(graphite, cx));
        mt_gpui_browser::sync_theme(self.settings.theme.browser_theme(), cx);
        self.sync_pptx_reviewer_theme(cx);
    }

    fn apply_font_size(&mut self, cx: &mut Context<Self>) {
        let size = px(self.settings.font_size as f32);
        self.for_each_terminal(cx, |v, cx| v.set_font_size(size, cx));
        let zoom = mt_gpui_shell::shell_settings::chat_zoom_scale(self.settings.font_size);
        self.chat.update(cx, |c, cx| c.set_font_zoom(zoom, cx));
    }

    fn apply_chat_width(&mut self, cx: &mut Context<Self>) {
        let width = self.settings.chat_width.map(|w| w as f32);
        self.chat.update(cx, |c, cx| c.set_chat_width(width, cx));
    }

    fn apply_pptx_reviewer_enabled(&mut self, cx: &mut Context<Self>) {
        let enabled = self.settings.plugins.pptx_reviewer;
        self.chat.update(cx, |c, cx| c.set_pptx_reviewer_enabled(enabled, cx));
    }

    fn apply_scrollback(&mut self, cx: &mut Context<Self>) {
        let lines = self.settings.scrollback as usize;
        self.for_each_terminal(cx, |v, cx| v.set_scrollback(lines, cx));
    }

    pub(super) fn set_theme(&mut self, theme: AppTheme, cx: &mut Context<Self>) {
        self.update_settings(cx, |s| s.set_theme(theme));
        self.apply_theme_to_views(cx);
        cx.notify();
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.set_theme(self.settings.theme.toggled(), cx);
    }

    pub(super) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.update_settings(cx, |s| s.toggle_sidebar());
    }

    pub(super) fn open_browser(&mut self, initial_url: Option<String>, cx: &mut Context<Self>) {
        let sender = self.bridge.sender();
        mt_gpui_browser::set_element_pick_handler(
            Arc::new(move |pick| {
                let _ = sender.send(AppMessage::BrowserElementPick(Box::new(pick)));
            }),
            cx,
        );
        mt_gpui_browser::open_or_focus(initial_url, self.settings.theme.browser_theme(), cx); mt_core::host_spi::set_browser_open(true);
    }

    pub(super) fn adjust_font_size(&mut self, delta: f64, cx: &mut Context<Self>) {
        self.update_settings(cx, |s| s.adjust_font_size(delta));
    }

    fn reset_font_size(&mut self, cx: &mut Context<Self>) {
        self.update_settings(cx, |s| s.reset_font_size());
    }

    pub(super) fn set_default_surface(&mut self, surface: DefaultSurface, cx: &mut Context<Self>) {
        self.update_settings(cx, |s| s.set_default_surface(surface));
        self.status = format!("Default surface: {}", mt_gpui_shell::shell_settings::default_surface_label(surface));
        cx.notify();
    }

    pub(super) fn project_default_tab(&self, project_id: &str) -> (MainTab, Option<String>) {
        match preferred_chat_session(&self.workspace.state.sessions, project_id, self.active_chat_session.as_deref()) {
            Some(chat) => (MainTab::Chat, Some(chat.id.clone())),
            None => (MainTab::Terminal, None),
        }
    }

    pub(super) fn clear_orch_overlay(&mut self, cx: &mut Context<Self>) { self.orch.update(cx, |ui, _| ui.clear_overlay()); }
    pub(super) fn select_project(&mut self, project_id: String, cx: &mut Context<Self>) {
        self.clear_orch_overlay(cx);
        self.workspace_review = None;
        let (target_tab, chat_target) = self.project_default_tab(&project_id);
        if self.active_tab != target_tab {
            self.select_tab(target_tab, cx);
        }
        if let Some(chat_id) = chat_target {
            self.active_chat_session = Some(chat_id.clone());
            self.pending_chat_open = Some(chat_id);
            self.pending_terminal_follow = None;
        }
        let overlaid = pane_layout::all_tabs(self.layout.as_ref()).iter().any(|id| {
            self.workspace.state.sessions.iter().find(|s| &s.id == id).map_or(true, |s| s.project_id != project_id)
        });
        if self.selected_project.as_deref() == Some(project_id.as_str()) && !overlaid {
            self.refresh_git_meta(project_id);
            cx.notify();
            return;
        }
        self.switch_to_project(&project_id, None, cx);
    }

    fn select_project_ordinal(&mut self, ordinal: u8, cx: &mut Context<Self>) {
        let id = self
            .groups
            .iter()
            .flat_map(|g| g.projects.iter())
            .nth((ordinal as usize).saturating_sub(1))
            .map(|p| p.id.clone());
        match id {
            Some(id) => self.select_project(id, cx),
            None => {
                self.status = format!("No project {ordinal}");
                cx.notify();
            }
        }
    }

    pub(super) fn select_tab(&mut self, tab: MainTab, cx: &mut Context<Self>) {
        self.clear_orch_overlay(cx);
        self.workspace_review = None;
        let changed = self.active_tab != tab;
        if changed {
            self.chat.update(cx, |c, cx| {
                if c.dismiss_transient_popups(cx) { cx.notify(); }
            });
            if self.active_tab == MainTab::Chat && tab != MainTab::Chat {
                if let Some(sid) = self.active_session.clone() {
                    self.chat.update(cx, |c, cx| c.close_terminal_follow(&sid, cx));
                }
            }
        }
        self.active_tab = tab;
        if tab == MainTab::Terminal {
            self.pending_terminal_focus = true;
        } else if tab == MainTab::Chat {
            self.clear_active_attention(cx);
            if changed {
                self.pending_terminal_follow = self
                    .active_session
                    .clone()
                    .filter(|sid| self.terminal_follow_target(sid).is_some());
                if self.pending_terminal_follow.is_none() && self.hydrated_chat_ids.is_empty() {
                    self.pending_chat_open = super::session_registry::resolve_chat_restore_target(
                        &self.workspace.state.sessions,
                        self.selected_project.as_deref(),
                        self.active_chat_session.as_deref(),
                    );
                }
            }
        } else if let Some(surface) = PluginSurface::from_tab(tab) {
            if changed {
                self.plugins.refresh(surface, cx);
            }
        }
        self.sync_terminal_focus(cx);
        cx.notify();
    }

    fn preview_notification(&mut self, cx: &mut Context<Self>) {
        let notifications = self.settings.notifications.clone();
        let mut sink = self.os_sink();
        sink.sound_config.enabled = true;
        notify::deliver_preview(&notifications, &mut sink);
        self.status = "Test notification sent".to_string();
        cx.notify();
    }

    pub(super) fn request_update_check(&mut self, cx: &mut Context<Self>) {
        if self.smoke || headless_requested() {
            self.status = "Update checks are disabled in smoke/headless mode".to_string();
            cx.notify();
            return;
        }
        if self.update_phase.is_busy() {
            self.status = "An update action is already running".to_string();
            cx.notify();
            return;
        }
        self.update_dialog_open = false;
        self.send_update_command(UpdateCommand::Check, cx);
    }

    fn send_update_command(&mut self, command: UpdateCommand, cx: &mut Context<Self>) {
        if self.smoke || headless_requested() {
            self.status = "Update checks are disabled in smoke/headless mode".to_string();
            cx.notify();
            return;
        }
        let Some(sender) = &self.update_tx else {
            self.status = "Update worker unavailable".to_string();
            cx.notify();
            return;
        };
        self.status = match &command {
            UpdateCommand::Check => "Checking for updates...".to_string(),
            UpdateCommand::DownloadAndInstall => "Preparing update...".to_string(),
            UpdateCommand::Apply(version) => format!("Installing {version}..."),
        };
        if let Err(error) = sender.send(command) {
            self.status = format!("Update worker unavailable: {error}");
        }
        cx.notify();
    }

    pub(super) fn confirm_update(&mut self, cx: &mut Context<Self>) {
        match updates::confirm_command(&self.update_phase) {
            Some((_, Some(cmd))) => self.send_update_command(cmd, cx),
            _ => self.dismiss_update(cx),
        }
    }

    pub(super) fn retry_update(&mut self, cx: &mut Context<Self>) {
        match updates::retry_command(&self.update_phase) {
            Some(cmd) => self.send_update_command(cmd, cx),
            None => self.dismiss_update(cx),
        }
    }

    pub(super) fn dismiss_update(&mut self, cx: &mut Context<Self>) {
        self.update_dialog_open = false;
        cx.notify();
    }

    fn dismiss_top_overlay(&mut self) -> bool {
        if self.update_dialog_open {
            self.update_dialog_open = false;
        } else if self.menu_open {
            self.menu_open = false;
        } else {
            return false;
        }
        true
    }

    fn dismiss_overlay(&mut self, cx: &mut Context<Self>) {
        self.dismiss_top_overlay();
        cx.notify();
    }

    fn close_current_tab(&mut self, cx: &mut Context<Self>) {
        self.clear_orch_overlay(cx);
        self.workspace_review = None;
        if !self.dismiss_top_overlay() {
            match self.active_tab {
                MainTab::Chat => {
                    self.chat.update(cx, |c, cx| c.close_current_session(cx));
                    self.sync_chat_sessions_to_state(cx);
                    self.persist_state();
                    self.status = "Closed chat session".to_string();
                }
                _ => {
                    if let Some(active) = self.active_session.clone() {
                        self.close_session_tab(&active, cx);
                        return;
                    }
                    self.status = "No terminal to close".to_string();
                }
            }
        }
        cx.notify();
    }

    fn cycle_terminal_session(&mut self, delta: i32, cx: &mut Context<Self>) {
        let ids = pane_layout::all_tabs(self.layout.as_ref());
        if ids.is_empty() {
            self.status = "No terminal tabs to cycle".to_string();
            cx.notify();
            return;
        }
        if self.active_tab != MainTab::Terminal {
            self.select_tab(MainTab::Terminal, cx);
        }
        if ids.len() < 2 {
            self.show_session(&ids[0].clone(), cx);
            return;
        }
        let current = self.active_session.as_deref().and_then(|id| ids.iter().position(|t| t == id)).map(|i| i as i32);
        let base = match current {
            Some(i) => i,
            None if delta < 0 => 0,
            None => -1,
        };
        let next = (base + delta).rem_euclid(ids.len() as i32) as usize;
        self.show_session(&ids[next].clone(), cx);
        self.status = "Switched terminal tab".to_string();
        cx.notify();
    }

    fn dispatch_action(&mut self, action: ShellAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            ShellAction::NewTerminal => {
                self.select_tab(MainTab::Terminal, cx);
                self.new_terminal_tab(None, None, None, cx);
            }
            ShellAction::NewChat => {
                self.open_new_chat_for_command(None, None, window, cx);
                self.status = "New chat session".to_string();
                cx.notify();
            }
            ShellAction::CloseTab => self.close_current_tab(cx),
            ShellAction::SplitRight => {
                self.select_tab(MainTab::Terminal, cx);
                self.split_active_terminal(SplitSide::Right, cx);
            }
            ShellAction::SplitDown => {
                self.select_tab(MainTab::Terminal, cx);
                self.split_active_terminal(SplitSide::Bottom, cx);
            }
            ShellAction::NextTab => self.cycle_terminal_session(1, cx),
            ShellAction::PrevTab => self.cycle_terminal_session(-1, cx),
            ShellAction::SelectProject(ordinal) => self.select_project_ordinal(ordinal, cx),
            ShellAction::ToggleSidebar => self.toggle_sidebar(cx),
            ShellAction::OpenBrowser => self.open_browser(None, cx),
            ShellAction::OpenPptxReviewer => self.pick_presentation_to_review(cx),
            ShellAction::ToggleTheme => self.toggle_theme(cx),
            ShellAction::OpenSettings => {
                self.toggle_gear_menu(cx);
                if self.menu_open {
                    self.status = "Settings opened".to_string();
                }
            }
            ShellAction::ZoomIn => self.adjust_font_size(FONT_SIZE_STEP, cx),
            ShellAction::ZoomOut => self.adjust_font_size(-FONT_SIZE_STEP, cx),
            ShellAction::ZoomReset => self.reset_font_size(cx),
            ShellAction::Find => {
                if self.chat_workspace_visible(cx) {
                    self.chat.update(cx, |c, cx| c.open_find(window, cx));
                    self.status = "Find in chat".to_string();
                    cx.notify();
                }
            }
            ShellAction::CopySelection => {
                if self.active_tab == MainTab::Terminal {
                    let sel = self
                        .active_terminal()
                        .map(|t| t.view.clone())
                        .and_then(|v| v.read(cx).terminal().selection_text())
                        .filter(|s| !s.is_empty());
                    self.status = match sel {
                        Some(text) => match self.platform.write_clipboard_text(&text) {
                            Ok(()) => "Copied to clipboard".to_string(),
                            Err(e) => format!("Clipboard failed: {e}"),
                        },
                        None => "Nothing selected to copy".to_string(),
                    };
                } else {
                    self.status = "Copy uses the focused text field's own shortcut (Ctrl+C)".to_string();
                }
                cx.notify();
            }
            ShellAction::Paste => {
                if self.active_tab == MainTab::Terminal {
                    if let Some(view) = self.active_terminal().map(|t| t.view.clone()) {
                        view.update(cx, |v, cx| v.paste_from_clipboard(cx));
                        self.status = "Pasted into terminal".to_string();
                    } else {
                        self.status = "No terminal focused".to_string();
                    }
                } else {
                    self.status = "Paste uses the focused text field (Ctrl+V)".to_string();
                }
                cx.notify();
            }
            ShellAction::DismissOverlay => self.dismiss_overlay(cx),
            ShellAction::CheckForUpdates => self.request_update_check(cx),
            ShellAction::Exit => self.request_exit(window, cx),
        }
    }

    pub(super) fn submit_text_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.text_prompt.take() else { return };
        let text = if self.pending_text_prompt_init {
            prompt.initial_text.trim().to_string()
        } else {
            self.text_prompt_input.read(cx).value().trim().to_string()
        };
        self.pending_text_prompt_init = false;
        let mut sync_bots = false;
        let mut persist = false;
        match prompt.purpose {
            PromptPurpose::AddProjectPath { workspace_id } => match add_project(&mut self.workspace.state, &text, Some(&workspace_id)) {
                Ok(record) => {
                    self.status = format!("Added project: {}", record.name);
                    self.refresh_git_meta(record.id);
                    sync_bots = true;
                    persist = true;
                }
                Err(error) => self.status = error,
            },
            PromptPurpose::RenameProject(id) => {
                if rename_project(&mut self.workspace.state, &id, &text) {
                    self.status = "Project renamed".to_string();
                    sync_bots = true;
                    persist = true;
                } else {
                    self.status = "Project name unchanged or empty".to_string();
                }
            }
            PromptPurpose::EditProjectPath(id) => match edit_project_path(&mut self.workspace.state, &id, &text) {
                Ok(_) => {
                    self.status = "Project path updated".to_string();
                    self.refresh_git_meta(id);
                    sync_bots = true;
                    persist = true;
                }
                Err(error) => self.status = error,
            },
            PromptPurpose::RenameWorkspace(id) => {
                if rename_workspace(&mut self.workspace.state, &id, &text) {
                    self.status = "Workspace renamed".to_string();
                    persist = true;
                } else {
                    self.status = "Workspace name unchanged or empty".to_string();
                }
            }
            PromptPurpose::NewWorkspace => {
                let record = add_workspace(&mut self.workspace.state, (!text.is_empty()).then_some(text.as_str()));
                self.status = format!("Added workspace: {}", record.name);
                persist = true;
            }
        }
        if persist {
            self.groups = sidebar_groups(&self.workspace.state);
            if sync_bots {
                self.sync_bots_projects(cx);
            }
            self.persist_state();
        }
        cx.notify();
    }

    fn agent_label(&self, command: &str) -> String {
        self.agents
            .as_ref()
            .and_then(|list| list.iter().find(|a| a.command == command))
            .map_or_else(|| command.to_string(), |a| a.label.clone())
    }

    pub(super) fn continuation_agents(&self) -> Vec<AgentEntry> {
        self.agents.clone().unwrap_or_else(|| {
            mt_core::agents::list_agents()
                .into_iter()
                .map(|a| AgentEntry { command: a.command, label: a.label })
                .collect()
        })
    }

    pub(super) fn begin_continue_in_new_session(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let Some(session) = self.workspace.state.sessions.iter().find(|s| s.id == session_id).cloned() else {
            self.status = "Session not found".to_string();
            cx.notify();
            return;
        };
        let Some((captured_text, pid)) = self.terminals.get(session_id).map(|tab| {
            let text = tab.view.read(cx).terminal().buffer_text();
            let pid = match tab.status {
                TerminalStatus::Running { pid } if pid > 0 => Some(pid as u32),
                _ => None,
            };
            (text, pid)
        }) else {
            self.status = "Terminal not found".to_string();
            cx.notify();
            return;
        };
        let source = ContinuationSource {
            source_agent: session.command.as_deref().filter(|c| !c.trim().is_empty()).map(|c| self.agent_label(c)),
            source_title: Some(session.title.clone()),
            source_project: self.workspace.state.projects.iter().find(|p| p.id == session.project_id).map(|p| p.name.clone()),
            source_working_directory: Some(session.cwd.clone()),
            transcript_path: None,
            last_prompt: None,
            last_assistant_message: None,
            captured_text,
        };
        let Some(pid) = pid else {
            self.finish_continuation_prep(session_id.to_string(), source, None, cx);
            return;
        };
        let (cwd, home, sid) = (session.cwd.clone(), mt_core::paths::home_dir(), session_id.to_string());
        if let Ok(handle) = self.bridge.handle() {
            let sender = self.bridge.sender();
            drop(handle.spawn_blocking(move || {
                let transcript = mt_core::agent_session::find_transcript(&home, pid, &cwd);
                let _ = sender.send(AppMessage::ContinuationTranscript { session_id: sid, source, transcript });
            }));
            self.status = "Preparing handoff…".to_string();
        } else {
            let transcript = mt_core::agent_session::find_transcript(&home, pid, &cwd);
            self.finish_continuation_prep(sid, source, transcript, cx);
        }
        cx.notify();
    }

    pub(super) fn finish_continuation_prep(
        &mut self,
        session_id: String,
        mut source: ContinuationSource,
        transcript: Option<TranscriptRef>,
        cx: &mut Context<Self>,
    ) {
        if let Some(t) = transcript {
            source.transcript_path = Some(t.path);
            source.last_prompt = t.last_prompt;
            source.last_assistant_message = t.last_assistant_message;
        }
        if build_continuation_prompt(&source, ContinuationMode::Focused).is_none() {
            self.alert_dialog = Some(AlertDialog {
                title: "Nothing to hand over yet".to_string(),
                note: "This terminal has not printed anything a new session could pick up from.".to_string(),
            });
            cx.notify();
            return;
        }
        let agents = self.continuation_agents();
        if agents.is_empty() {
            self.alert_dialog = Some(AlertDialog {
                title: "No agent to continue in".to_string(),
                note: "No agent CLI was found on this machine, so there is nothing to start the new session with.".to_string(),
            });
            cx.notify();
            return;
        }
        let agent = agents
            .iter()
            .find(|a| Some(a.label.as_str()) == source.source_agent.as_deref())
            .map_or_else(|| agents[0].command.clone(), |a| a.command.clone());
        self.continuation = Some(ContinuationModal { session_id, source, agent, mode: ContinuationMode::Focused });
        self.status = "Continue in a new session".to_string();
        cx.notify();
    }

    pub(super) fn confirm_continuation_session(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.continuation.clone() else { return };
        let Some(markdown) = build_continuation_prompt(&modal.source, modal.mode) else { return };
        let Some(session) = self.workspace.state.sessions.iter().find(|s| s.id == modal.session_id).cloned() else {
            self.continuation = None;
            self.status = "Terminal session is no longer open".to_string();
            cx.notify();
            return;
        };
        let Some(written) = mt_core::handoff::write_handoff(
            &mt_core::paths::handoffs_dir(),
            &modal.session_id,
            &mt_core::handoff::stamp_now(),
            &modal.agent,
            &markdown,
        ) else {
            self.alert_dialog = Some(AlertDialog {
                title: "Could not write the handoff".to_string(),
                note: "The handoff document could not be written, so the new session was not started. See the app log for the reason.".to_string(),
            });
            cx.notify();
            return;
        };
        let label = self.agent_label(&modal.agent);
        self.continuation = None;
        self.open_new_terminal(
            NewTerminalOptions {
                project_id: Some(session.project_id),
                cwd: Some(session.cwd),
                pane_anchor: Some(modal.session_id),
                command: Some(modal.agent.clone()),
                shell: session.shell,
                title_base: Some(label),
                session_id: None,
                handoff_doc: Some(written.file_path),
                conversation_id: None,
            },
            cx,
        );
        self.status = format!("Started continuation session ({})", modal.agent);
        cx.notify();
    }

    pub(super) fn confirm_action(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.confirm_dialog.take() else { return };
        match dialog.action {
            ConfirmAction::RemoveProject(project_id) => {
                let Some(removed_ids) = remove_project(&mut self.workspace.state, &project_id) else {
                    self.status = "Project not found".to_string();
                    cx.notify();
                    return;
                };
                for id in &removed_ids {
                    self.pty_client.terminate(id);
                    self.terminals.remove(id);
                }
                let remaining: HashSet<String> = self.workspace.state.projects.iter().map(|p| p.id.clone()).collect();
                self.git_meta.retain_projects(&remaining);
                self.selected_project = self.workspace.state.active_project_id.clone();
                self.layout = project_layouts::prune_layouts(&mut self.workspace.state, self.layout.take());
                self.active_session = self.workspace.state.active_session_id.clone();
                if self.layout.is_none() {
                    if let Some(pid) = self.selected_project.clone() {
                        let (layout, focus) = project_layouts::restore_project_layout(
                            &self.workspace.state,
                            &pid,
                            self.active_session.as_deref(),
                        );
                        if layout.is_some() {
                            self.layout = layout;
                            self.active_session = focus;
                            self.workspace.state.active_session_id = self.active_session.clone();
                        }
                    }
                }
                if let Some(tree) = self.layout.as_ref() {
                    for id in pane_layout::visible_sessions(Some(tree)) {
                        self.ensure_session_started(&id, cx);
                    }
                }
                self.groups = sidebar_groups(&self.workspace.state);
                self.sync_bots_projects(cx);
                self.status = "Project removed".to_string();
                self.persist_state();
            }
            ConfirmAction::RemoveWorkspace(workspace_id) => {
                if remove_workspace(&mut self.workspace.state, &workspace_id) {
                    self.groups = sidebar_groups(&self.workspace.state);
                    self.sync_bots_projects(cx);
                    self.status = "Workspace removed".to_string();
                    self.persist_state();
                } else {
                    self.status = "Workspace not removed (last workspace or missing)".to_string();
                }
            }
            ConfirmAction::SendConflictFeedback => {
                self.confirm_pending_conflict_feedback(cx);
            }
        }
        cx.notify();
    }

    pub(super) fn handle_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key_lower = event.keystroke.key.to_ascii_lowercase();
        let is_esc = key_lower == "escape";
        let is_enter = key_lower == "enter" || key_lower == "return";

        if self.text_prompt.is_some() {
            if is_esc {
                cx.stop_propagation();
                self.text_prompt = None;
                self.pending_text_prompt_init = false;
                cx.notify();
            } else if is_enter && !self.text_prompt_input.read(cx).focus_handle(cx).is_focused(window) {
                cx.stop_propagation();
                self.submit_text_prompt(cx);
            }
            return;
        }
        if self.close_prompt.is_some() {
            cx.stop_propagation();
            if is_esc {
                self.answer_close(CloseAnswer::Cancel, window, cx);
            }
            return;
        }
        if self.confirm_dialog.is_some() {
            cx.stop_propagation();
            if is_esc {
                self.confirm_dialog = None;
                self.pending_conflict_feedback = None;
                cx.notify();
            } else if is_enter {
                self.confirm_action(cx);
            }
            return;
        }
        if self.alert_dialog.is_some() {
            cx.stop_propagation();
            if is_esc || is_enter {
                self.alert_dialog = None;
                cx.notify();
            }
            return;
        }
        if self.continuation.is_some() {
            cx.stop_propagation();
            if is_esc {
                self.continuation = None;
                cx.notify();
            } else if is_enter {
                self.confirm_continuation_session(cx);
            }
            return;
        }
        if let Some(mut state) = self.context_menu.take() {
            cx.stop_propagation();
            let key = menu_ui::key_from_name(&event.keystroke.key);
            match menu_ui::handle_key(&state.items, &self.settings, &mut state.nav, key) {
                MenuOutcome::Close => {}
                MenuOutcome::Pick { id, .. } => {
                    if let Some(chat_sid) = state.chat_session_id.clone() {
                        self.execute_chat_context_action(&chat_sid, &id, window, cx);
                    } else if let Some(action) = context_menu::action_for(&state.target, &id) {
                        self.execute_context_action(&state.target, action, window, cx);
                    }
                }
                _ => self.context_menu = Some(state),
            }
            cx.notify();
            return;
        }
        if self.menu_open {
            cx.stop_propagation();
            let key = menu_ui::key_from_name(&event.keystroke.key);
            let items = self.gear_menu_items();
            match menu_ui::handle_key(&items, &self.settings, &mut self.menu_nav, key) {
                MenuOutcome::Close => self.menu_open = false,
                MenuOutcome::Adjust { id, value } => {
                    self.preview_settings(|s| menu_ui::apply_slider_value(s, &id, value), cx);
                    self.commit_settings(cx);
                }
                MenuOutcome::Pick { id, action } => {
                    self.apply_menu_effect(actions::menu_effect_for(&id, action), window, cx);
                }
                MenuOutcome::CloseSubmenu | MenuOutcome::Handled => {}
            }
            cx.notify();
            return;
        }
        if is_esc {
            if self.update_dialog_open {
                cx.stop_propagation();
                self.dismiss_update(cx);
                return;
            }
            if self.workspace_review.is_some() {
                if self.review.update(cx, |view, cx| view.dismiss_inline_panel(cx)) {
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                self.close_workspace_review(cx);
                cx.stop_propagation();
                return;
            }
            if self.dismiss_active_plugin_overlay(cx) {
                cx.stop_propagation();
                cx.notify();
                return;
            }
            let in_review = self.orch.read(cx).active_worker_id().is_some()
                && self.orch.read(cx).worker_overlay_mode()
                    == crate::orchestration_ui::WorkerOverlayMode::Review;
            if in_review && self.review.update(cx, |view, cx| view.dismiss_inline_panel(cx)) {
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if self.orch.read(cx).overlay_open() {
                self.orch.update(cx, |ui, cx| {
                    if let Some(action) = ui.request_cancel() {
                        ui.emit_actions(vec![action], cx);
                    }
                });
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        let review_visible = self.workspace_review.is_some()
            || (self.orch.read(cx).active_worker_id().is_some()
                && self.orch.read(cx).worker_overlay_mode()
                    == crate::orchestration_ui::WorkerOverlayMode::Review);
        if !is_esc
            && review_visible
            && !self.update_dialog_open
            && self
                .review
                .update(cx, |view, cx| view.handle_navigation_key(event, window, cx))
        {
            cx.stop_propagation();
            return;
        }
        let action = actions::action_for_keystroke(&event.keystroke);
        let overlays_open = self.menu_open
            || self.update_dialog_open
            || self.text_prompt.is_some()
            || self.continuation.is_some()
            || self.confirm_dialog.is_some()
            || self.close_prompt.is_some()
            || self.alert_dialog.is_some()
            || self.context_menu.is_some()
            || self.workspace_review.is_some();
        let terminal_active = self.active_tab == MainTab::Terminal && !overlays_open;
        if let KeyIntercept::Dispatch(action) = actions::intercept_decision(action, overlays_open, terminal_active) {
            cx.stop_propagation();
            self.dispatch_action(action, window, cx);
        }
    }

    pub(super) fn apply_menu_effect(&mut self, effect: MenuEffect, window: &mut Window, cx: &mut Context<Self>) {
        match effect {
            MenuEffect::Dispatch(action) => {
                self.menu_open = false;
                self.dispatch_action(action, window, cx);
                return;
            }
            MenuEffect::SetFontSize(size) => {
                self.update_settings(cx, |s| s.set_font_size(size));
                return;
            }
            MenuEffect::SetChatWidth(width) => {
                self.update_settings(cx, |s| s.set_chat_width(width));
                return;
            }
            MenuEffect::SetVolume(volume) => {
                self.update_settings(cx, |s| s.set_volume(volume));
                return;
            }
            MenuEffect::SetTheme(theme) => self.set_theme(theme, cx),
            MenuEffect::SetDefaultSurface(surface) => self.set_default_surface(surface, cx),
            MenuEffect::SetShell(shell) => self.update_settings(cx, |s| s.shell = shell),
            MenuEffect::ToggleNotificationsEnabled => self.update_settings(cx, |s| s.toggle_sound()),
            MenuEffect::ToggleTaskComplete => self.update_settings(cx, |s| s.notifications.task_complete = !s.notifications.task_complete),
            MenuEffect::ToggleNeedsInput => self.update_settings(cx, |s| s.notifications.needs_input = !s.notifications.needs_input),
            MenuEffect::ToggleDesktop => self.update_settings(cx, |s| s.notifications.desktop = !s.notifications.desktop),
            MenuEffect::ToggleFlashWindow => self.update_settings(cx, |s| s.notifications.flash_window = !s.notifications.flash_window),
            MenuEffect::SetSound(sound) => self.update_settings(cx, |s| s.set_notification_sound(sound)),
            MenuEffect::PreviewNotification => self.preview_notification(cx),
            MenuEffect::ToggleBots => self.toggle_plugin(PluginSurface::Bots, window, cx),
            MenuEffect::ToggleGroups => self.toggle_plugin(PluginSurface::Groups, window, cx),
            MenuEffect::ToggleWorkflows => self.toggle_plugin(PluginSurface::Workflows, window, cx),
            MenuEffect::ToggleChatAgentHost => {
                self.update_settings(cx, |s| s.toggle_chat_agent_host());
                let enabled = self.settings.chat_agent_host;
                let env_override = std::env::var(mt_core::agent_host::MT_AGENT_HOST_ENV).ok();
                let message = chat_agent_host_toggle_message(enabled, self.agent_host_active, env_override.as_deref());
                self.status = message.clone();
                self.set_toast(message, false);
            }
            MenuEffect::TogglePptxReviewer => self.toggle_pptx_reviewer(cx),
            MenuEffect::None => {}
        }
        self.menu_open = false;
        if self.active_tab == MainTab::Terminal {
            self.pending_terminal_focus = true;
        }
        cx.notify();
    }

    pub(super) fn execute_context_action(
        &mut self,
        target: &ContextTarget,
        action: ContextAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_session = match target {
            ContextTarget::TerminalTab { session_id, .. } => Some(session_id.clone()),
            _ => None,
        };
        match action {
            ContextAction::SplitRight | ContextAction::SplitDown => {
                if let Some(sid) = target_session {
                    let side = if matches!(action, ContextAction::SplitRight) { SplitSide::Right } else { SplitSide::Bottom };
                    self.select_tab(MainTab::Terminal, cx);
                    self.focus_or_add_session(&sid, None, cx);
                    self.split_active_terminal(side, cx);
                }
            }
            ContextAction::ToggleChat => {
                if let Some(sid) = target_session {
                    self.toggle_terminal_chat_face(&sid, window, cx);
                } else {
                    self.select_tab(MainTab::Terminal, cx);
                }
            }
            ContextAction::ContinueInNewSession(sid) => self.begin_continue_in_new_session(&sid, cx),
            ContextAction::CloseSession(sid) => self.close_session_tab(&sid, cx),
            ContextAction::LeaveSplit(sid) => self.leave_split(&sid, cx),
            ContextAction::CloseOtherSessions(sid) => self.close_other_sessions(&sid, cx),
            ContextAction::CopySelection => {
                if let Some(view) = target_session.as_deref().and_then(|id| self.terminals.get(id)).map(|t| t.view.clone()) {
                    match view.read(cx).terminal().selection_text().filter(|s| !s.is_empty()) {
                        Some(text) => self.copy_text_to_clipboard(&text, "Copied to clipboard"),
                        None => self.status = "Nothing selected to copy".to_string(),
                    }
                }
            }
            ContextAction::PasteSelection => {
                if let Some(view) = target_session.as_deref().and_then(|id| self.terminals.get(id)).map(|t| t.view.clone()) {
                    view.update(cx, |v, cx| v.paste_from_clipboard(cx));
                    self.status = "Pasted into terminal".to_string();
                }
            }
            ContextAction::SelectAll => {
                if let Some(view) = target_session.as_deref().and_then(|id| self.terminals.get(id)).map(|t| t.view.clone()) {
                    view.update(cx, |v, cx| {
                        v.terminal_mut().select_all();
                        cx.notify();
                    });
                    self.status = "Selected terminal contents".to_string();
                }
            }
            ContextAction::StartTerminal { project_id, pane_anchor, shell, command, title_base } => {
                if let Some(pid) = project_id {
                    if self.selected_project.as_deref() != Some(pid.as_str()) {
                        self.switch_to_project(&pid, None, cx);
                    }
                }
                if command.is_some() && self.settings.default_surface == DefaultSurface::Chat {
                    self.open_new_chat_for_command(command.as_deref(), title_base.as_deref(), window, cx);
                    self.status = format!("New chat session ({})", title_base.unwrap_or_else(|| "Agent".to_string()));
                } else {
                    self.new_terminal_tab_with_shell(pane_anchor, command, title_base, shell, cx);
                }
            }
            ContextAction::OpenProjectWith { path, opener_id, .. } => {
                let sender = self.bridge.sender();
                if let Ok(handle) = self.bridge.handle() {
                    drop(handle.spawn_blocking(move || {
                        let ok = mt_core::openers::open_with(&opener_id, &path);
                        let msg = if ok { format!("Opened in {opener_id}") } else { format!("Could not open with {opener_id}") };
                        let _ = sender.send(AppMessage::Status(msg));
                    }));
                }
            }
            ContextAction::RenameProject(id) => self.prompt_rename_project(&id, cx),
            ContextAction::EditProjectPath(id) => self.prompt_edit_project_path(&id, cx),
            ContextAction::RemoveProject(id) => self.request_remove_project(&id, cx),
            ContextAction::HandToBot(pid) => self.begin_hand_to_bot(&pid, cx),
            ContextAction::RunWorkflow(pid) => {
                if self.plugins.workflows.is_mounted() {
                    self.select_tab(MainTab::Workflows, cx);
                    self.plugins.workflows.update(cx, |v, cx| v.open_launch_for_project(&pid, window, cx));
                    self.status = "Opening workflow launch".to_string();
                }
            }
            ContextAction::ChatFileOpen { path, line, column, opener_id, force_default } => match opener_id {
                Some(opener_id) => self.open_file_with_opener_async(&opener_id, &path, line, column),
                None => self.open_file_link_async(&path, line, column, force_default),
            },
            ContextAction::ChatFileReveal(path) => self.reveal_path_async(&path),
            ContextAction::ChatFileCopyPath(path) => {
                let display = mt_gpui_terminal::link_panel::display_path(&path, cfg!(target_os = "windows"));
                self.copy_text_to_clipboard(&display, "Copied path");
            }
            ContextAction::AddProjectToWorkspace(ws_id) => self.pick_projects(Some(ws_id), cx),
            ContextAction::RenameWorkspace(id) => self.prompt_rename_workspace(&id, cx),
            ContextAction::RemoveWorkspace(id) => self.request_remove_workspace(&id, cx),
            ContextAction::ToggleWorkspace(id) => self.toggle_workspace(&id, cx),
        }
        cx.notify();
    }

    pub(super) fn gear_menu_items(&self) -> Vec<MenuItem> {
        gear_menu_items_for(&self.settings, &self.shells, updates::current_version())
    }

    pub(super) fn toggle_gear_menu(&mut self, cx: &mut Context<Self>) {
        self.clear_orch_overlay(cx); self.menu_open = !self.menu_open;
        if self.menu_open {
            self.context_menu = None;
            self.workspace_review = None;
            let items = self.gear_menu_items();
            self.menu_nav = MenuNav::new(&items);
        }
        cx.notify();
    }

    pub(super) fn open_context_menu(&mut self, target: ContextTarget, pos: (f32, f32), cx: &mut Context<Self>) {
        let items = context_menu::items_for(&target);
        if items.is_empty() {
            return;
        }
        self.install_context_menu(target, items, pos, None, cx);
    }

    fn install_context_menu(
        &mut self,
        target: ContextTarget,
        items: Vec<MenuItem>,
        pos: (f32, f32),
        chat_session_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let nav = MenuNav::new(&items);
        self.menu_open = false;
        self.context_menu = Some(ContextMenuState { target, items, pos, nav, chat_session_id });
        cx.notify();
    }

    pub(super) fn open_chat_session_context(&mut self, session_id: &str, pos: (f32, f32), cx: &mut Context<Self>) {
        let mut items = vec![menu_item("chat.open", "Open in Chat", false)];
        if self.layout.is_some() {
            items.push(menu_item("chat.split_right", "Split right", true));
            items.push(menu_item("chat.split_down", "Split down", false));
        }
        items.push(menu_item("chat.continue", "Continue in a new session…", true));
        items.push(menu_item("chat.close", "Close chat", true));
        let target = ContextTarget::TerminalTab {
            session_id: session_id.to_string(),
            in_layout: pane_layout::contains_session(self.layout.as_ref(), session_id),
            has_chat: false,
            chat_is_open: true,
            has_view: false,
            has_others: false,
        };
        self.install_context_menu(target, items, pos, Some(session_id.to_string()), cx);
    }

    pub(super) fn open_chat_tab_context(&mut self, session_id: &str, pos: (f32, f32), cx: &mut Context<Self>) {
        let mut items = Vec::new();
        if self.chat.read(cx).can_switch_to_terminal(session_id) {
            items.push(menu_item("chat.tab.terminal", "Back to terminal", false));
        }
        items.push(menu_item("chat.tab.continue", "Continue in a new session…", true));
        items.push(menu_item("chat.tab.close", "Close chat", true));
        let target = ContextTarget::TerminalTab {
            session_id: session_id.to_string(),
            in_layout: false,
            has_chat: true,
            chat_is_open: true,
            has_view: false,
            has_others: false,
        };
        self.install_context_menu(target, items, pos, Some(session_id.to_string()), cx);
    }

    pub(super) fn terminal_chat_face_active(&self, session_id: &str, cx: &Context<Self>) -> bool {
        self.active_tab == MainTab::Chat
            && self.chat.read(cx).is_following_terminal(session_id)
            && self.chat.read(cx).active_tab_id().as_deref() == Some(session_id)
    }

    pub(super) fn toggle_terminal_chat_face(&mut self, session_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let face_active = self.terminal_chat_face_active(session_id, cx);
        let active_chat = self.chat.read(cx).active_tab_id();
        let project_id = match self.session_registry(&[], active_chat.as_deref(), self.active_tab == MainTab::Chat).plan_toggle_terminal_chat_face(session_id, face_active) {
            SurfaceSwitchPlan::Unavailable(msg) => {
                self.status = msg.to_string();
                cx.notify();
                return;
            }
            SurfaceSwitchPlan::ShowTerminal { session_id } => {
                self.show_session(&session_id, cx);
                return;
            }
            SurfaceSwitchPlan::OpenTerminalChatFace { project_id, .. } => project_id,
            SurfaceSwitchPlan::DetachChatToTerminal { .. } => return,
        };
        if self.selected_project.as_deref() != Some(project_id.as_str()) {
            self.switch_to_project(&project_id, Some(session_id), cx);
        }
        self.focus_or_add_session(session_id, None, cx);
        let Some((agent, cwd, conv_id, title)) = self.terminal_follow_target(session_id) else {
            self.status = "Chat is unavailable for this terminal".to_string();
            cx.notify();
            return;
        };
        let opened = self.chat.update(cx, |chat, cx| {
            chat.open_terminal_follow(window, cx, session_id, agent, &cwd, conv_id.as_deref(), Some(&title))
        });
        if opened {
            self.select_tab(MainTab::Chat, cx);
            self.pending_terminal_follow = None;
            self.pending_terminal_focus = false;
            self.clear_active_attention(cx);
            self.status = format!("Chat: {title}");
        } else {
            self.status = "Could not open chat".to_string();
        }
        cx.notify();
    }

    pub(super) fn switch_chat_tab_to_terminal(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let following = self.chat.read(cx).is_following_terminal(session_id);
        let active_chat = self.chat.read(cx).active_tab_id();
        let (project_id, title) = match self.session_registry(&[], active_chat.as_deref(), self.active_tab == MainTab::Chat).plan_switch_chat_to_terminal(session_id, following) {
            SurfaceSwitchPlan::ShowTerminal { session_id } => {
                self.show_session(&session_id, cx);
                return;
            }
            SurfaceSwitchPlan::DetachChatToTerminal { project_id, title, .. } => (project_id, title),
            SurfaceSwitchPlan::Unavailable(msg) => {
                self.status = msg.to_string();
                cx.notify();
                return;
            }
            SurfaceSwitchPlan::OpenTerminalChatFace { .. } => return,
        };
        let Some(target) = self.chat.update(cx, |c, cx| c.detach_for_terminal(session_id, cx)) else {
            self.status = "Terminal view is unavailable for this chat".to_string();
            cx.notify();
            return;
        };
        self.workspace.state.sessions.retain(|s| s.id != session_id);
        self.hydrated_chat_ids.remove(session_id);
        if self.active_chat_session.as_deref() == Some(session_id) {
            self.active_chat_session = None;
        }
        self.groups = sidebar_groups(&self.workspace.state);
        let backend = self.chat.read(cx).backend_arc();
        if let Ok(handle) = self.bridge.handle() {
            let sender = self.bridge.sender();
            drop(handle.spawn_blocking(move || {
                close_chat_process_sync(&backend, &target.tab_id, target.pid, target.was_started);
                let _ = sender.send(AppMessage::ChatTerminalReady {
                    session_id: target.tab_id,
                    project_id,
                    cwd: target.cwd,
                    title: target.title,
                    command: target.command,
                    conversation_id: target.conversation_id,
                });
            }));
        } else {
            close_chat_process_sync(&backend, &target.tab_id, target.pid, target.was_started);
            self.open_terminal_from_chat_target(
                &target.tab_id,
                &project_id,
                &title,
                &target.cwd,
                &target.command,
                target.conversation_id.as_deref(),
                cx,
            );
        }
        self.status = "Switching to terminal…".to_string();
        cx.notify();
    }

    pub(super) fn open_terminal_from_chat_target(
        &mut self,
        session_id: &str,
        project_id: &str,
        title: &str,
        cwd: &str,
        command: &str,
        conversation_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if self.selected_project.as_deref() != Some(project_id) {
            self.switch_to_project(project_id, None, cx);
        }
        self.open_new_terminal(
            NewTerminalOptions {
                project_id: Some(project_id.to_string()),
                cwd: Some(cwd.to_string()),
                pane_anchor: None,
                command: Some(command.to_string()),
                shell: None,
                title_base: Some(title.to_string()),
                session_id: Some(session_id.to_string()),
                handoff_doc: None,
                conversation_id: conversation_id.map(str::to_string),
            },
            cx,
        );
        self.status = format!("Terminal: {title}");
    }

    pub(super) fn execute_chat_context_action(
        &mut self,
        session_id: &str,
        action_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action_id {
            "chat.open" => {
                self.activate_titlebar_tab(session_id, window, cx);
            }
            "chat.split_right" | "chat.split_down" => {
                let side = if action_id == "chat.split_right" { SplitSide::Right } else { SplitSide::Bottom };
                if let Some(anchor) = self.active_session.clone() {
                    if let Some(next) = pane_layout::split_with_tab(self.layout.as_ref(), &anchor, side, session_id) {
                        self.select_tab(MainTab::Terminal, cx);
                        self.apply_tab_layout(next, session_id, cx);
                    }
                }
            }
            "chat.continue" | "chat.tab.continue" => self.begin_continue_in_new_session(session_id, cx),
            "chat.close" | "chat.tab.close" => self.close_chat_session_tab(session_id, cx),
            "chat.tab.terminal" => self.switch_chat_tab_to_terminal(session_id, cx),
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn open_terminal_context(&mut self, session_id: &str, pos: (f32, f32), cx: &mut Context<Self>) {
        let in_layout = pane_layout::contains_session(self.layout.as_ref(), session_id);
        let box_all = pane_layout::Box { x: 0.0, y: 0.0, w: 100_000.0, h: 100_000.0 };
        let has_others = self.layout.as_ref().is_some_and(|l| {
            pane_layout::panes(Some(l), box_all).iter().any(|pb| pb.tabs.iter().any(|id| id == session_id) && pb.tabs.len() > 1)
        });
        let has_chat = self.workspace.state.sessions.iter().find(|s| s.id == session_id).is_some_and(super::render::session_has_chat_face);
        self.open_context_menu(
            ContextTarget::TerminalTab {
                session_id: session_id.to_string(),
                in_layout,
                has_chat,
                chat_is_open: self.terminal_chat_face_active(session_id, cx),
                has_view: true,
                has_others,
            },
            pos,
            cx,
        );
    }

    fn begin_hand_to_bot(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let Some(project) = self.workspace.state.projects.iter().find(|p| p.id == project_id).cloned() else {
            self.status = "Project not found".to_string();
            return;
        };
        let source_tab = if self.active_tab == MainTab::Chat {
            self.chat.read(cx).active_tab_id()
        } else {
            self.active_session.clone().or_else(|| self.workspace.state.active_session_id.clone())
        };
        if !self.plugins.bots.is_mounted() {
            self.status = "Bots workspace is not available".to_string();
            return;
        }
        self.select_tab(MainTab::Bots, cx);
        self.plugins.bots.update(cx, |v, cx| {
            v.open_takeover_for_project_with_context(&project.path, Some(&project.name), source_tab.as_deref(), cx);
        });
        self.status = format!("Hand {} to a bot", project.name);
        cx.notify();
    }

    pub(super) fn open_project_context(&mut self, project_id: &str, pos: (f32, f32), cx: &mut Context<Self>) {
        let Some(p) = self.workspace.state.projects.iter().find(|p| p.id == project_id).cloned() else { return };
        self.open_context_menu(
            ContextTarget::Project {
                project_id: p.id,
                path: p.path,
                collapsed: p.collapsed,
                shells: self.shells.clone(),
                agents: self.agents.clone().unwrap_or_default(),
                openers: self.openers.clone(),
                workflows: self.plugins.workflows.is_mounted(),
            },
            pos,
            cx,
        );
    }

    pub(super) fn open_workspace_context(&mut self, workspace_id: &str, collapsed: bool, pos: (f32, f32), cx: &mut Context<Self>) {
        self.open_context_menu(ContextTarget::Workspace { workspace_id: workspace_id.to_string(), collapsed }, pos, cx);
    }

    pub(super) fn open_new_terminal_context(
        &mut self,
        project_id: Option<String>,
        pane_anchor: Option<String>,
        pos: (f32, f32),
        cx: &mut Context<Self>,
    ) {
        self.open_context_menu(
            ContextTarget::NewTerminal {
                project_id,
                pane_anchor,
                shells: self.shells.clone(),
                agents: self.agents.clone().unwrap_or_default(),
            },
            pos,
            cx,
        );
    }

    fn terminal_session_at_pointer(&self) -> Option<String> {
        let area = (*self.pane_area.borrow())?;
        let layout = self.layout.as_ref()?;
        let (px, py) = (f64::from(self.last_pointer.0), f64::from(self.last_pointer.1));
        pane_layout::panes(Some(layout), area.to_model())
            .into_iter()
            .find(|pb| Self::model_box_contains(&pb.r#box, px, py))
            .map(|pb| pb.active)
    }

    pub(super) fn handle_external_drop(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        use crate::drop_paths::{self, DropSurface};
        let list = drop_paths::normalize_paths(paths.paths());
        let bots_modal = self.plugins.bots.read(cx, |b| b.has_open_modal()).unwrap_or(false);
        let surface = match self.active_tab {
            MainTab::Terminal => Some(DropSurface::Terminal),
            MainTab::Chat => Some(DropSurface::Chat),
            MainTab::Bots if self.plugins.bots.is_mounted() && !bots_modal && self.chat_workspace_visible(cx) => Some(DropSurface::Chat),
            _ => None,
        };
        match drop_paths::plan_drop(surface, &list) {
            DropAction::PasteTerminal(list) => {
                let view = self
                    .terminal_session_at_pointer()
                    .as_deref()
                    .and_then(|id| self.terminals.get(id))
                    .or_else(|| self.active_terminal())
                    .map(|t| t.view.clone());
                if let Some(view) = view {
                    let count = list.len();
                    view.update(cx, |v, cx| v.paste_file_paths(&list, cx));
                    self.status = format!("Dropped {count} path(s) into terminal");
                    self.set_toast("Dropped paths into terminal", false);
                } else {
                    self.status = "No terminal focused".to_string();
                }
            }
            DropAction::QueueChat(list) => {
                let count = list.len();
                self.pending_chat_drop.extend(list);
                self.status = format!("Queued {count} dropped path(s) for chat");
                self.set_toast("Chat attachment dropped", false);
            }
            DropAction::Ignore => {}
        }
        cx.notify();
    }

    fn open_text_prompt(
        &mut self,
        title: impl Into<String>,
        note: impl Into<String>,
        placeholder: impl Into<String>,
        initial_text: impl Into<String>,
        purpose: PromptPurpose,
        cx: &mut Context<Self>,
    ) {
        self.text_prompt = Some(TextPrompt {
            title: title.into(),
            note: note.into(),
            placeholder: placeholder.into(),
            initial_text: initial_text.into(),
            purpose,
        });
        self.pending_text_prompt_init = true;
        cx.notify();
    }

    fn open_add_project_prompt(&mut self, workspace_id: Option<String>, cx: &mut Context<Self>) {
        let workspace_id = workspace_id
            .or_else(|| self.workspace.state.workspaces.first().map(|w| w.id.clone()))
            .unwrap_or_default();
        self.open_text_prompt(
            "Add project by path",
            "Full path to a project folder",
            "C:\\path\\to\\project",
            "",
            PromptPurpose::AddProjectPath { workspace_id },
            cx,
        );
    }

    pub(super) fn pick_projects(&mut self, workspace_id: Option<String>, cx: &mut Context<Self>) {
        let workspace_id = workspace_id
            .or_else(|| self.workspace.state.workspaces.first().map(|w| w.id.clone()))
            .unwrap_or_default();
        if self.smoke || headless_requested() || self.platform.is_headless() {
            self.open_add_project_prompt(Some(workspace_id), cx);
            return;
        }
        self.pending_pick_workspace = Some(workspace_id);
        let (platform, sender) = (self.platform.clone(), self.bridge.sender());
        match self.bridge.handle() {
            Ok(handle) => {
                drop(handle.spawn_blocking(move || {
                    let _ = sender.send(AppMessage::ProjectsPicked(platform.pick_directories()));
                }));
                self.status = "Choosing project folder...".to_string();
                cx.notify();
            }
            Err(error) => {
                self.status = format!("Folder picker failed: {error}");
                let pending = self.pending_pick_workspace.take();
                self.open_add_project_prompt(pending, cx);
            }
        }
    }

    fn prompt_rename_project(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let Some(name) = self.workspace.state.projects.iter().find(|p| p.id == project_id).map(|p| p.name.clone()) else { return };
        self.open_text_prompt(
            "Rename project",
            "Only the name shown here changes. The folder on disk keeps its name.",
            "Project name",
            name,
            PromptPurpose::RenameProject(project_id.to_string()),
            cx,
        );
    }

    fn prompt_edit_project_path(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let Some(path) = self.workspace.state.projects.iter().find(|p| p.id == project_id).map(|p| p.path.clone()) else { return };
        self.open_text_prompt(
            "Edit project path",
            "Folder used by new terminals in this project",
            "C:\\path\\to\\project",
            path,
            PromptPurpose::EditProjectPath(project_id.to_string()),
            cx,
        );
    }

    fn prompt_rename_workspace(&mut self, workspace_id: &str, cx: &mut Context<Self>) {
        let Some(name) = self.workspace.state.workspaces.iter().find(|w| w.id == workspace_id).map(|w| w.name.clone()) else { return };
        self.open_text_prompt(
            "Rename workspace",
            "A group in the sidebar. Projects keep their own folders and terminals.",
            "Workspace name",
            name,
            PromptPurpose::RenameWorkspace(workspace_id.to_string()),
            cx,
        );
    }

    pub(super) fn prompt_new_workspace(&mut self, cx: &mut Context<Self>) {
        self.open_text_prompt("New workspace", "Name for the new sidebar group", "Workspace name", "", PromptPurpose::NewWorkspace, cx);
    }

    fn request_remove_project(&mut self, project_id: &str, cx: &mut Context<Self>) {
        self.pending_conflict_feedback = None;
        let Some(name) = self.workspace.state.projects.iter().find(|p| p.id == project_id).map(|p| p.name.clone()) else { return };
        self.confirm_dialog = Some(ConfirmDialog {
            title: format!("Remove project \"{name}\"?"),
            note: "Its terminals will be closed and its panes removed. The folder on disk is not changed.".to_string(),
            confirm_label: "Remove".to_string(),
            action: ConfirmAction::RemoveProject(project_id.to_string()),
        });
        cx.notify();
    }

    fn request_remove_workspace(&mut self, workspace_id: &str, cx: &mut Context<Self>) {
        self.pending_conflict_feedback = None;
        let Some(name) = self.workspace.state.workspaces.iter().find(|w| w.id == workspace_id).map(|w| w.name.clone()) else { return };
        if self.workspace.state.workspaces.len() <= 1 {
            self.status = "Cannot remove the last workspace".to_string();
            cx.notify();
            return;
        }
        self.confirm_dialog = Some(ConfirmDialog {
            title: format!("Remove workspace \"{name}\"?"),
            note: "Its projects move to the first remaining workspace. Projects, terminals and panes keep running.".to_string(),
            confirm_label: "Remove".to_string(),
            action: ConfirmAction::RemoveWorkspace(workspace_id.to_string()),
        });
        cx.notify();
    }

    pub(super) fn toggle_workspace(&mut self, workspace_id: &str, cx: &mut Context<Self>) {
        if toggle_workspace_collapsed(&mut self.workspace.state, workspace_id) {
            self.groups = sidebar_groups(&self.workspace.state);
            self.persist_state();
            cx.notify();
        }
    }

    pub(super) fn toggle_project(&mut self, project_id: &str, cx: &mut Context<Self>) {
        if toggle_project_collapsed(&mut self.workspace.state, project_id) {
            self.groups = sidebar_groups(&self.workspace.state);
            self.persist_state();
            cx.notify();
        }
    }
}
