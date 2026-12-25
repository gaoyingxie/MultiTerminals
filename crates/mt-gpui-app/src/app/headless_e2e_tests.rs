//! Headless end-to-end integration test suite (`HeadlessIntegrationDriver`).
//!
//! Probe conclusion (Windows + `gpui 0.3.0` + `gpui-kit 1.0.0` + `--locked --offline`):
//! Enabling `gpui/test-support` (`TestAppContext` / `VisualTestContext`) requires
//! `proptest`, `postage`, and `futures-concurrency`, which are absent from
//! `Cargo.lock` and the offline registry cache; moreover in `gpui 0.3.0`
//! `VisualTestPlatform` is macOS-only and `current_headless_renderer()` returns
//! `Ok(None)` on Windows. Therefore we use Plan B: a zero-GPU, pure-headless
//! `HeadlessIntegrationDriver` that wires real shell workspace/layout state,
//! `ChatSessionState` + `TimelineScroll`, `BotsUiState` + real on-disk
//! `BotsService`, `WorkflowsUiState`, real
//! `mt_core::chat_process::validate()` / `build_args()`, real shortcut
//! resolution/interception, and real `SettingsPersistence` / `workspace.json`
//! inside an RAII-cleaned temp directory (never touching `%APPDATA%/MultiTerminals`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gpui::{px, Keystroke, ListOffset, Modifiers as GpuiModifiers};
use mt_core::chat_process::{self, ChatProcessSpec};
use mt_core::types::{PersistedState, ProjectRecord, Session};
use mt_gpui_bots::actions::BotsAction;
use mt_gpui_bots::events::BotsViewEvent;
use mt_gpui_bots::forms::{AutomationDraft, BotWorker};
use mt_gpui_bots::headless::write_fixture;
use mt_gpui_bots::model::SchedulePreview;
use mt_gpui_bots::{
    session_is_closable, sorted_active_sessions, BotClickTarget, BotWorkspaceTab, BotsUiState,
    SilentAutomationRunner,
};
use mt_gpui_chat::model::persist::PersistedChatSession;
use mt_gpui_chat::model::timeline::ChatToolState;
use mt_gpui_chat::model::types::ChatPermission;
use mt_gpui_chat::view::state::{ChatMessage, ChatState, DisplayRow, MessageStatus, Role};
use mt_gpui_chat::view::timeline_scroll::{SyncOutcome, TimelineScroll};
use mt_gpui_shell::shortcuts::ShellAction;
use mt_gpui_workflows::state::{apply_override_to_spec, default_custom_template, WorkflowsUiState};
use mt_plugin_bots::types::{
    BotAgent, BotAutomation, BotAutomationKind, BotItemLink, BotItemLinkKind, BotScheduleKind,
    BotSessionRecord, BotSessionSource,
};
use mt_plugin_bots::BotsService;
use mt_plugin_workflows::templates::validate_step_spec;
use mt_plugin_workflows::types::{WorkflowSnapshot, WorkflowStepOverride};
use mt_workspace_model::layout::{self as pane_layout, PaneLayout};

use crate::actions::{self, KeyIntercept};
use crate::chat::engine::{self, ChatSessionState};
use crate::chat::session_rules;
use crate::chat::workspace_sessions::{
    bot_thread_launch, chat_slot_is_persisted, plan_tab_close, SlotCloseDescriptor, TabClosePlan,
};
use crate::chat::{
    workflow_resume_spec, workflow_step_launch, AgentKind, BotChatLaunch, WorkflowStepChatOpen,
};
use crate::persist::{startup_workspace_path_with_override, SettingsPersistence};
use crate::project_layouts;
use crate::workspace::{load_workspace, sidebar_groups, LoadedWorkspace};

use super::render::session_has_chat_face;
use super::tabs::project_strip_entries;
use super::sessions::{merge_chat_sessions, same_workspace_path};
use super::{AppView, MainTab};

const NOW_MS: u64 = 1_700_000_000_000;
static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

/// One chat slot mounted inside [`HeadlessIntegrationDriver`].
struct HeadlessChatSlot {
    state: ChatSessionState,
    bot_is_main: bool,
    worker_id: Option<String>,
    workflow_step: bool,
    chat_state: ChatState,
    scroll: TimelineScroll,
}

impl HeadlessChatSlot {
    fn new(state: ChatSessionState) -> Self {
        Self {
            state,
            bot_is_main: false,
            worker_id: None,
            workflow_step: false,
            chat_state: ChatState::new(),
            scroll: TimelineScroll::new(),
        }
    }
}

/// Zero-GPU, pure-headless end-to-end driver binding real app/chat/bots/workflow
/// state machines and real disk persistence inside a private temp directory.
struct HeadlessIntegrationDriver {
    root: PathBuf,
    workspace_path: PathBuf,
    persistence: SettingsPersistence,
    workspace: LoadedWorkspace,
    layout: Option<PaneLayout>,
    active_tab: MainTab,
    selected_project: Option<String>,
    active_session: Option<String>,
    active_chat_session: Option<String>,
    sidebar_visible: bool,
    menu_open: bool,
    find_bar_open: bool,
    zoom_delta: f64,
    chat_slots: Vec<HeadlessChatSlot>,
    active_chat_index: usize,
    next_chat_seq: usize,
    placeholder_id: Option<String>,
    hydrated_chat_ids: HashSet<String>,
    started_ptys: HashSet<String>,
    pty_spawn_log: Vec<String>,
    terminated_ptys: Vec<String>,
    stop_all_log: Vec<String>,
    side_chat_close_log: Vec<(String, String)>,
    bots_backend: Arc<BotsService>,
    bots: BotsUiState,
}

impl Drop for HeadlessIntegrationDriver {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl HeadlessIntegrationDriver {
    fn new(label: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "mt-headless-e2e-{label}-{}-{seq}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create isolated e2e temp dir");
        Self::in_root(root)
    }

    /// Re-open an existing temp directory to simulate an app restart under
    /// `MT_HEADLESS=1` with explicit `MT_USER_DATA_DIR`.
    fn in_root(root: PathBuf) -> Self {
        let workspace_path = startup_workspace_path_with_override(
            false,
            true,
            true,
            root.join("workspace.json"),
        );
        let persistence = SettingsPersistence::for_launch_with_override(
            false,
            true,
            true,
            &workspace_path,
        );
        let workspace = load_workspace(&workspace_path);
        let selected_project = workspace.state.active_project_id.clone().or_else(|| {
            workspace.state.projects.first().map(|p| p.id.clone())
        });
        let active_session = workspace.state.active_session_id.clone();

        // Real on-disk BotsService rooted inside our private temp dir.
        let bots_dir = root.join("bots_store");
        if !bots_dir.join("bots").join("registry.json").exists() {
            write_fixture(&bots_dir).expect("write isolated bots fixture");
        }
        let bots_service = BotsService::new_for_test(bots_dir, Arc::new(SilentAutomationRunner));
        let bots_backend = bots_service;
        let snapshot = bots_backend.snapshot();
        let mut bots = BotsUiState::new(snapshot);
        bots.run_sync(&bots_backend, BotsAction::Refresh, NOW_MS);
        let _ = bots.take_events();

        // Mirror ChatWorkspace::new startup placeholder `gpui_1` / `Chat 1`.
        let mut placeholder = ChatSessionState::new("gpui_1", AgentKind::Pi, root.to_string_lossy());
        placeholder.title = "Chat 1".to_string();

        Self {
            root,
            workspace_path,
            persistence,
            workspace,
            layout: None,
            active_tab: MainTab::Terminal,
            selected_project,
            active_session,
            active_chat_session: None,
            sidebar_visible: true,
            menu_open: false,
            find_bar_open: false,
            zoom_delta: 0.0,
            chat_slots: vec![HeadlessChatSlot::new(placeholder)],
            active_chat_index: 0,
            next_chat_seq: 2,
            placeholder_id: Some("gpui_1".to_string()),
            hydrated_chat_ids: HashSet::new(),
            started_ptys: HashSet::new(),
            pty_spawn_log: Vec::new(),
            terminated_ptys: Vec::new(),
            stop_all_log: Vec::new(),
            side_chat_close_log: Vec::new(),
            bots_backend,
            bots,
        }
    }

    fn seed_project(&mut self, id: &str, name: &str, path: &str) {
        self.workspace.state.projects.push(ProjectRecord {
            id: id.into(),
            name: name.into(),
            path: path.into(),
            collapsed: false,
            workspace_id: None,
        });
        if self.selected_project.is_none() {
            self.selected_project = Some(id.into());
            self.workspace.state.active_project_id = Some(id.into());
        }
    }

    fn seed_terminal_session(
        &mut self,
        id: &str,
        project_id: &str,
        title: &str,
        command: Option<&str>,
        cwd: &str,
    ) {
        self.workspace.state.sessions.push(Session {
            id: id.into(),
            project_id: project_id.into(),
            title: title.into(),
            cwd: cwd.into(),
            shell: None,
            command: command.map(str::to_string),
            conversation_id: None,
            handoff_doc: None,
            surface: None,
            chat_permission: None,
            chat_model: None,
            chat_draft: None,
            chat_drafts: None,
            chat_draft_index: None,
            title_auto: None,
            unread: None,
            chat_provider: None,
            chat_effort: None,
            chat_thinking: None,
            chat_delivery_ledger: None,
            side: None,
            side_ordinal: None,
        });
        self.layout = project_layouts::focus_session(
            &mut self.workspace.state,
            self.layout.as_ref(),
            id,
            None,
        );
        self.active_session = Some(id.into());
        self.ensure_pty_started(id);
    }

    fn ensure_pty_started(&mut self, session_id: &str) {
        if self.started_ptys.insert(session_id.to_string()) {
            self.pty_spawn_log.push(session_id.to_string());
        }
    }

    fn persist(&self) {
        self.persistence
            .save_state(&self.workspace.state)
            .expect("save workspace.json");
    }

    fn export_chat_sessions(&self) -> Vec<PersistedChatSession> {
        self.chat_slots
            .iter()
            .filter(|slot| {
                chat_slot_is_persisted(&slot.state, slot.worker_id.as_deref(), slot.workflow_step)
            })
            .map(|slot| slot.state.to_persisted())
            .collect()
    }

    fn sync_chat_sessions_to_state(&mut self, fallback_project_id: &str) {
        let records = self.export_chat_sessions();
        let merged = merge_chat_sessions(
            &self.workspace.state.projects,
            &self.workspace.state.sessions,
            records,
            fallback_project_id,
            &mut self.placeholder_id,
            &mut self.hydrated_chat_ids,
            |_| false,
        );
        let existing = std::mem::take(&mut self.workspace.state.sessions);
        let mut latest: Vec<Option<Session>> = merged.into_iter().map(Some).collect();
        let mut slot: std::collections::HashMap<String, usize> = latest.iter().enumerate().filter_map(|(i, s)| s.as_ref().map(|s| (s.id.clone(), i))).collect();
        let mut sessions = Vec::with_capacity(existing.len() + latest.len());
        for session in existing {
            if session.surface.as_deref() != Some("chat") { sessions.push(session); }
            else if let Some(i) = slot.remove(&session.id) { sessions.extend(latest[i].take()); }
        }
        sessions.extend(latest.into_iter().flatten());
        self.workspace.state.sessions = sessions;
    }

    /// Click `+` in the Chat tab strip: mint an empty standalone `Chat N`,
    /// make it active, and sync into shell state + TitleBar + Sidebar.
    fn click_plus_new_chat(&mut self, cwd: &str, fallback_project_id: &str) -> String {
        let n = self.next_chat_seq;
        self.next_chat_seq += 1;
        let id = format!("gpui_{n}");
        let mut state = ChatSessionState::new(id.clone(), AgentKind::Pi, cwd.to_string());
        state.title = format!("Chat {n}");
        self.chat_slots.push(HeadlessChatSlot::new(state));
        self.active_chat_index = self.chat_slots.len() - 1;
        self.active_chat_session = Some(id.clone());
        self.active_tab = MainTab::Chat;
        self.sync_chat_sessions_to_state(fallback_project_id);
        id
    }

    fn visible_chat_strip_ids(&self, project_id: &str) -> Vec<String> {
        let allowed: std::collections::HashSet<String> = project_strip_entries(
            &self.workspace.state.sessions,
            Some(project_id),
            &[],
        )
        .into_iter()
        .map(|entry| entry.id)
        .collect();
        self.chat_slots
            .iter()
            .filter(|slot| !slot.state.side && allowed.contains(slot.state.tab_id.as_str()))
            .map(|slot| slot.state.tab_id.clone())
            .collect()
    }

    fn sidebar_session_ids_for_project(&self, project_id: &str) -> Vec<String> {
        let project_visible = sidebar_groups(&self.workspace.state)
            .into_iter()
            .flat_map(|group| group.projects)
            .any(|p| p.id == project_id);
        if !project_visible {
            return Vec::new();
        }
        self.workspace
            .state
            .sessions
            .iter()
            .filter(|s| s.project_id == project_id)
            .map(|s| s.id.clone())
            .collect()
    }

    fn is_following_terminal(&self, session_id: &str) -> bool {
        self.chat_slots
            .iter()
            .any(|slot| slot.state.tab_id == session_id && slot.state.following_terminal())
    }

    fn terminal_chat_face_active(&self, session_id: &str) -> bool {
        self.active_tab == MainTab::Chat
            && self.is_following_terminal(session_id)
            && self.active_chat_session.as_deref() == Some(session_id)
    }

    /// Mirrors `AppView::toggle_terminal_chat_face`: per-tab Terminal ↔ Chat
    /// face toggle without affecting sibling tabs or respawning the PTY.
    fn toggle_terminal_chat_face(&mut self, session_id: &str) -> bool {
        let Some(session) = self
            .workspace
            .state
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .cloned()
        else {
            return false;
        };
        if !session_has_chat_face(&session) {
            return false;
        }
        if self.terminal_chat_face_active(session_id) {
            self.show_terminal_session(session_id);
            return true;
        }
        // Focus terminal tab (never spawns a duplicate PTY).
        self.layout = project_layouts::focus_session(
            &mut self.workspace.state,
            self.layout.as_ref(),
            session_id,
            None,
        );
        self.active_session = Some(session_id.to_string());
        self.ensure_pty_started(session_id);

        // Open (or reuse) the ephemeral terminal-follow chat face.
        if let Some(idx) = self
            .chat_slots
            .iter()
            .position(|slot| slot.state.tab_id == session_id)
        {
            self.active_chat_index = idx;
        } else {
            let agent = session
                .command
                .as_deref()
                .and_then(AgentKind::from_command)
                .unwrap_or(AgentKind::Pi);
            let mut state = ChatSessionState::new(session_id, agent, &session.cwd);
            state.title = session.title.clone();
            match agent {
                AgentKind::Pi => state.follow.follow(session_id.to_string()),
                AgentKind::Claude | AgentKind::Codex => {
                    state.transcript_follow.follow(session_id.to_string());
                }
            }
            self.chat_slots.push(HeadlessChatSlot::new(state));
            self.active_chat_index = self.chat_slots.len() - 1;
        }
        self.active_chat_session = Some(session_id.to_string());
        self.active_tab = MainTab::Chat;
        true
    }

    /// Mirrors `AppView::show_session`: close follow face for `session_id` and
    /// switch back to the existing terminal without respawning its PTY.
    fn show_terminal_session(&mut self, session_id: &str) {
        self.chat_slots.retain(|slot| {
            !(slot.state.tab_id == session_id && slot.state.following_terminal())
        });
        if self.active_chat_session.as_deref() == Some(session_id) {
            self.active_chat_session = self
                .chat_slots
                .first()
                .map(|slot| slot.state.tab_id.clone());
        }
        self.active_tab = MainTab::Terminal;
        self.layout = project_layouts::focus_session(
            &mut self.workspace.state,
            self.layout.as_ref(),
            session_id,
            None,
        );
        self.active_session = Some(session_id.to_string());
        self.ensure_pty_started(session_id);
    }

    fn open_side_chat_for(&mut self, parent_tab_id: &str) -> String {
        let parent = self
            .chat_slots
            .iter()
            .find(|s| s.state.tab_id == parent_tab_id)
            .expect("parent chat tab exists");
        let ordinal = self
            .chat_slots
            .iter()
            .filter(|s| s.state.side)
            .map(|s| s.state.side_ordinal)
            .max()
            .unwrap_or(0)
            + 1;
        let side_id = engine::side_tab_id(parent_tab_id, ordinal);
        let mut state =
            ChatSessionState::new(side_id.clone(), parent.state.agent, parent.state.cwd.clone());
        state.side = true;
        state.side_ordinal = ordinal;
        state.side_parent = Some(parent_tab_id.to_string());
        state.title = format!("Side {ordinal}");
        state.model = parent.state.model.clone();
        state.provider = parent.state.provider.clone();
        state.effort = parent.state.effort.clone();
        state.permission = parent.state.permission;
        self.chat_slots.push(HeadlessChatSlot::new(state));
        side_id
    }

    /// Mirrors `ChatWorkspace::close_session_tab` + `AppView::close_chat_session_tab`
    /// using the shared production `plan_tab_close` planner.
    fn close_chat_tab(&mut self, tab_id: &str, fallback_project_id: &str) -> bool {
        let Some(index) = self
            .chat_slots
            .iter()
            .position(|slot| slot.state.tab_id == tab_id)
        else {
            return false;
        };
        let descriptors: Vec<SlotCloseDescriptor<'_>> = self
            .chat_slots
            .iter()
            .map(|slot| SlotCloseDescriptor {
                tab_id: slot.state.tab_id.as_str(),
                side: slot.state.side,
                side_parent: slot.state.side_parent.as_deref(),
                side_ordinal: slot.state.side_ordinal,
                bot_is_main: slot.bot_is_main,
            })
            .collect();
        match plan_tab_close(&descriptors, index, false) {
            TabClosePlan::NotFound | TabClosePlan::BlockedMain => false,
            TabClosePlan::ResetLastSlot { side_indices } => {
                for side_idx in side_indices.into_iter().rev() {
                    let side = self.chat_slots.remove(side_idx);
                    self.side_chat_close_log
                        .push((side.state.tab_id, "parent closed".into()));
                }
                let _ = mt_core::orchestration::stop_all(tab_id);
                self.stop_all_log.push(tab_id.to_string());
                let n = self.next_chat_seq;
                self.next_chat_seq += 1;
                let fresh_id = format!("gpui_{n}");
                let cwd = self.chat_slots[0].state.cwd.clone();
                let mut state = ChatSessionState::new(fresh_id.clone(), AgentKind::Pi, cwd);
                state.title = format!("Chat {n}");
                self.chat_slots[0] = HeadlessChatSlot::new(state);
                self.active_chat_index = 0;
                self.active_chat_session = Some(fresh_id);
                self.workspace.state.sessions.retain(|s| s.id != tab_id);
                self.sync_chat_sessions_to_state(fallback_project_id);
                true
            }
            TabClosePlan::Remove {
                target_index,
                side_indices,
            } => {
                let mut remove_indices = side_indices.clone();
                remove_indices.push(target_index);
                remove_indices.sort_unstable();
                remove_indices.dedup();
                for idx in remove_indices.into_iter().rev() {
                    let removed = self.chat_slots.remove(idx);
                    if idx != target_index {
                        self.side_chat_close_log
                            .push((removed.state.tab_id, "parent closed".into()));
                    }
                }
                let _ = mt_core::orchestration::stop_all(tab_id);
                self.stop_all_log.push(tab_id.to_string());
                self.workspace.state.sessions.retain(|s| s.id != tab_id);
                self.active_chat_index = self
                    .active_chat_index
                    .min(self.chat_slots.len().saturating_sub(1));
                self.active_chat_session = self
                    .chat_slots
                    .get(self.active_chat_index)
                    .map(|s| s.state.tab_id.clone());
                self.sync_chat_sessions_to_state(fallback_project_id);
                true
            }
        }
    }

    /// Mirrors `AppView::close_session_tab` for a terminal session.
    fn close_terminal_tab(&mut self, session_id: &str) -> bool {
        let outcome = project_layouts::close_session(
            &mut self.workspace.state,
            self.layout.clone(),
            session_id,
        );
        let Some(removed) = outcome.removed else {
            return false;
        };
        self.terminated_ptys.push(removed.id.clone());
        let _ = mt_core::orchestration::stop_all(&removed.id);
        self.stop_all_log.push(removed.id.clone());
        self.chat_slots.retain(|slot| {
            !(slot.state.tab_id == removed.id && slot.state.following_terminal())
        });
        self.layout = outcome.layout;
        self.active_session = outcome.next_focus;
        true
    }

    /// Route a real `gpui::Keystroke` through `actions::action_for_keystroke`
    /// and `actions::intercept_decision`, then execute the resulting `ShellAction`.
    fn press_keystroke(&mut self, keystroke: &Keystroke) -> KeyIntercept {
        let action = actions::action_for_keystroke(keystroke);
        let overlays_open = self.menu_open;
        let terminal_active = self.active_tab == MainTab::Terminal && !overlays_open;
        let decision = actions::intercept_decision(action, overlays_open, terminal_active);
        if let KeyIntercept::Dispatch(shell_action) = decision {
            self.dispatch_shell_action(shell_action);
        }
        decision
    }

    fn dispatch_shell_action(&mut self, action: ShellAction) {
        match action {
            ShellAction::Find => {
                if self.active_tab == MainTab::Chat {
                    self.find_bar_open = true;
                }
            }
            ShellAction::NextTab => self.cycle_terminal_tab(1),
            ShellAction::PrevTab => self.cycle_terminal_tab(-1),
            ShellAction::CloseTab => {
                if self.active_tab == MainTab::Chat {
                    if let Some(id) = self.active_chat_session.clone() {
                        let fallback = self.selected_project.clone().unwrap_or_default();
                        self.close_chat_tab(&id, &fallback);
                    }
                } else if let Some(id) = self.active_session.clone() {
                    self.close_terminal_tab(&id);
                }
            }
            ShellAction::NewChat => {
                let project = self.selected_project.clone().unwrap_or_default();
                let cwd = self
                    .workspace
                    .state
                    .projects
                    .iter()
                    .find(|p| p.id == project)
                    .map(|p| p.path.clone())
                    .unwrap_or_else(|| self.root.to_string_lossy().to_string());
                self.click_plus_new_chat(&cwd, &project);
            }
            ShellAction::ToggleSidebar => {
                self.sidebar_visible = !self.sidebar_visible;
            }
            ShellAction::OpenSettings => {
                self.menu_open = !self.menu_open;
            }
            ShellAction::DismissOverlay => {
                self.menu_open = false;
            }
            ShellAction::ZoomIn => self.zoom_delta += 1.0,
            ShellAction::ZoomOut => self.zoom_delta -= 1.0,
            ShellAction::ZoomReset => self.zoom_delta = 0.0,
            ShellAction::SelectProject(ordinal) => {
                if let Some(project) = self
                    .workspace
                    .state
                    .projects
                    .get(ordinal.saturating_sub(1) as usize)
                {
                    self.selected_project = Some(project.id.clone());
                    self.workspace.state.active_project_id = Some(project.id.clone());
                }
            }
            _ => {}
        }
    }

    fn cycle_terminal_tab(&mut self, step: isize) {
        let tabs = pane_layout::all_tabs(self.layout.as_ref());
        if tabs.len() <= 1 {
            return;
        }
        let Some(active) = self.active_session.as_deref() else {
            return;
        };
        let pos = tabs.iter().position(|t| t == active).unwrap_or(0);
        let len = tabs.len() as isize;
        let next = ((pos as isize + step).rem_euclid(len)) as usize;
        let target = tabs[next].clone();
        self.layout = project_layouts::focus_session(
            &mut self.workspace.state,
            self.layout.as_ref(),
            &target,
            None,
        );
        self.active_session = Some(target);
    }
}

fn keystroke(key: &str, ctrl: bool, shift: bool, alt: bool) -> Keystroke {
    Keystroke {
        modifiers: GpuiModifiers {
            control: ctrl,
            shift,
            alt,
            platform: false,
            function: false,
        },
        key: key.to_string(),
        key_char: None,
    }
}

fn sample_uuid(agent: AgentKind, idx: u8) -> String {
    match agent {
        AgentKind::Claude | AgentKind::Codex => {
            format!("11111111-2222-4333-8444-5555555555{idx:02x}")
        }
        AgentKind::Pi => format!("pi-session-{idx:02x}"),
    }
}

fn task_session_from(
    base: &BotSessionRecord,
    id: &str,
    worker_id: &str,
    status: &str,
    archived: bool,
) -> BotSessionRecord {
    let mut s = base.clone();
    s.id = id.into();
    s.session_id = format!("sess_{id}");
    s.title = format!("Task {id}");
    s.source = BotSessionSource::Task;
    s.worker_id = Some(worker_id.into());
    s.worker_status = Some(status.into());
    s.archived = archived;
    s.created_at = base.created_at + 100;
    s.updated_at = base.updated_at + 100;
    s
}

fn bot_worker(id: &str, bot_id: &str, status: &str, title: &str) -> BotWorker {
    BotWorker {
        id: id.into(),
        bot_id: bot_id.into(),
        bot_item_id: None,
        title: title.into(),
        status: status.into(),
        waiting_approval: false,
        created_at: 100,
        stalled: false,
        approval_tool: None,
        pending_question: None,
    }
}

// =========================================================================
// Case 1: Click `+` -> empty chat appears in TitleBar strip + Sidebar
//         with Windows case/backslash path normalization
// =========================================================================
#[test]
fn e2e_01_plus_new_empty_chat_appears_in_titlebar_and_sidebar_with_windows_path_matching() {
    let mut driver = HeadlessIntegrationDriver::new("case01");
    driver.seed_project("p_other", "Other", "C:\\Users\\alice\\projects\\Other");
    driver.seed_project("p_demo", "Demo", "C:/Users/alice/projects/Demo/");
    driver.seed_terminal_session(
        "t_demo",
        "p_demo",
        "Pi Terminal",
        Some("pi"),
        "C:\\Users\\alice\\projects\\Demo",
    );

    // Start from the terminal's chat face (matches the real regression scenario).
    assert!(driver.toggle_terminal_chat_face("t_demo"));
    assert_eq!(driver.visible_chat_strip_ids("p_demo"), vec!["t_demo"]);

    // Verify Windows path normalization across case, `/` vs `\\`, trailing slash.
    assert!(same_workspace_path(
        "C:/Users/alice/projects/Demo/",
        "c:\\users\\alice\\projects\\demo"
    ));

    // Click `+` three times using mixed-case backslash cwd while supplying the
    // WRONG fallback project ("p_other") so only normalized path matching routes
    // the new empty chats to Demo.
    let mut created = Vec::new();
    for expected_n in 2..=4 {
        let id = driver.click_plus_new_chat("c:\\users\\alice\\projects\\demo", "p_other");
        assert_eq!(id, format!("gpui_{expected_n}"));
        created.push(id.clone());

        // Startup placeholder `gpui_1` must stay hidden as a ghost chat.
        assert!(
            !driver.workspace.state.sessions.iter().any(|s| s.id == "gpui_1"),
            "pristine startup placeholder must not leak into shell sessions"
        );
        // Must appear in TitleBar tab strip under Demo.
        let strip = driver.visible_chat_strip_ids("p_demo");
        assert!(
            strip.contains(&id),
            "new chat {id} missing from TitleBar strip: {strip:?}"
        );
        assert_eq!(strip.last().map(String::as_str), Some(id.as_str()));

        // Must appear in Sidebar under Demo (never under p_other).
        let sidebar_demo = driver.sidebar_session_ids_for_project("p_demo");
        let sidebar_other = driver.sidebar_session_ids_for_project("p_other");
        assert!(
            sidebar_demo.contains(&id),
            "new chat {id} missing from Demo sidebar: {sidebar_demo:?}"
        );
        assert!(!sidebar_other.contains(&id));
    }

    // Persist to isolated workspace.json and confirm every `+` chat survives.
    driver.persist();
    let reloaded = load_workspace(&driver.workspace_path);
    for id in &created {
        let saved = reloaded
            .state
            .sessions
            .iter()
            .find(|s| s.id == *id)
            .expect("empty + chat persisted");
        assert_eq!(saved.project_id, "p_demo");
        assert_eq!(saved.surface.as_deref(), Some("chat"));
    }
}

// =========================================================================
// Case 2: Per-tab Terminal <-> Chat switch is isolated and never spawns
//         a duplicate PTY
// =========================================================================
#[test]
fn e2e_02_per_tab_terminal_chat_switching_isolated_and_no_duplicate_pty() {
    let mut driver = HeadlessIntegrationDriver::new("case02");
    let cwd = driver.root.to_string_lossy().to_string();
    driver.seed_project("p1", "Alpha", &cwd);
    driver.seed_terminal_session("t_claude", "p1", "Claude Term", Some("claude"), &cwd);
    driver.seed_terminal_session("t_pi", "p1", "Pi Term", Some("pi"), &cwd);
    driver.seed_terminal_session("t_shell", "p1", "Plain Shell", None, &cwd);
    let standalone_chat = driver.click_plus_new_chat(&cwd, "p1");

    // Plain shell and standalone chat have no Terminal->Chat face toggle.
    let find_session = |id: &str| {
        driver
            .workspace
            .state
            .sessions
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .expect("session exists")
    };
    assert!(session_has_chat_face(&find_session("t_claude")));
    assert!(session_has_chat_face(&find_session("t_pi")));
    assert!(!session_has_chat_face(&find_session("t_shell")));
    assert!(!session_has_chat_face(&find_session(&standalone_chat)));
    assert!(!driver.toggle_terminal_chat_face("t_shell"));

    let initial_claude_spawns = driver
        .pty_spawn_log
        .iter()
        .filter(|id| id.as_str() == "t_claude")
        .count();
    assert_eq!(initial_claude_spawns, 1);

    // Toggle t_claude to Chat face: only t_claude follows; t_pi is untouched.
    assert!(driver.toggle_terminal_chat_face("t_claude"));
    assert_eq!(driver.active_tab, MainTab::Chat);
    assert!(driver.terminal_chat_face_active("t_claude"));
    assert!(!driver.is_following_terminal("t_pi"));
    assert!(!driver.is_following_terminal("t_shell"));

    // Toggle t_claude back to Terminal, and back to Chat again.
    assert!(driver.toggle_terminal_chat_face("t_claude"));
    assert_eq!(driver.active_tab, MainTab::Terminal);
    assert!(!driver.is_following_terminal("t_claude"));
    assert_eq!(driver.active_session.as_deref(), Some("t_claude"));

    assert!(driver.toggle_terminal_chat_face("t_claude"));
    assert_eq!(driver.active_tab, MainTab::Chat);
    assert!(driver.terminal_chat_face_active("t_claude"));

    // Switching sibling t_pi to Terminal keeps t_pi independent and never
    // respawns either PTY.
    driver.show_terminal_session("t_pi");
    assert_eq!(driver.active_tab, MainTab::Terminal);
    assert_eq!(driver.active_session.as_deref(), Some("t_pi"));
    assert!(driver.is_following_terminal("t_claude"));

    let final_claude_spawns = driver
        .pty_spawn_log
        .iter()
        .filter(|id| id.as_str() == "t_claude")
        .count();
    let final_pi_spawns = driver
        .pty_spawn_log
        .iter()
        .filter(|id| id.as_str() == "t_pi")
        .count();
    assert_eq!(final_claude_spawns, 1, "t_claude PTY must never be respawned");
    assert_eq!(final_pi_spawns, 1, "t_pi PTY must never be respawned");
}

// =========================================================================
// Case 3: Chat / Bot / Workflow three-surface launch specs for
//         Claude / Codex / Pi pass real chat_process::validate() & build_args()
// =========================================================================
#[test]
fn e2e_03_three_surfaces_launch_specs_pass_real_chat_process_validate_and_build_args() {
    let driver = HeadlessIntegrationDriver::new("case03");
    let cwd = driver.root.to_string_lossy().to_string();
    let mut validated_count = 0usize;

    let assert_valid = |label: &str, agent: AgentKind, spec: &ChatProcessSpec, count: &mut usize| {
        let res = chat_process::validate(spec);
        assert!(res.is_ok(), "{label}: validate() failed: {res:?} spec={spec:?}");
        let args = chat_process::build_args(spec);
        assert!(!args.is_empty(), "{label}: build_args() must emit CLI args");
        match agent {
            AgentKind::Pi => {
                assert!(
                    spec.permission.is_none(),
                    "{label}: Pi must never carry permission"
                );
                assert!(
                    !args.iter().any(|a| a.contains("--effort")),
                    "{label}: Pi uses --thinking, never --effort: {args:?}"
                );
            }
            AgentKind::Claude => {
                assert!(
                    !args.iter().any(|a| a == "--thinking"),
                    "{label}: Claude never uses --thinking: {args:?}"
                );
            }
            AgentKind::Codex => {
                assert!(
                    !args.iter().any(|a| a.starts_with("--effort")),
                    "{label}: Codex sends effort per-turn, never CLI --effort: {args:?}"
                );
            }
        }
        *count += 1;
    };

    for (agent_idx, agent) in AgentKind::ALL.into_iter().enumerate() {
        let levels = chat_process::effort_levels(agent.command());
        assert!(!levels.is_empty(), "{agent:?} must define effort levels");
        let bot_agent = match agent {
            AgentKind::Pi => BotAgent::Pi,
            AgentKind::Claude => BotAgent::Claude,
            AgentKind::Codex => BotAgent::Codex,
        };

        for (lvl_idx, &effort) in levels.iter().enumerate() {
            for permission_tier in ["default", "full", "acceptEdits", "bypassPermissions", "plan"] {
                let sid = sample_uuid(agent, (agent_idx * 32 + lvl_idx) as u8);

                // --- Surface 1: Chat (+ side chat) ---
                let mut chat_state = ChatSessionState::new(
                    format!("chat_{}_{}", agent.command(), lvl_idx),
                    agent,
                    cwd.clone(),
                );
                chat_state.conversation_id = Some(sid.clone());
                chat_state.effort = Some(effort.to_string());
                if agent == AgentKind::Pi {
                    chat_state.thinking_level = Some(effort.to_string());
                }
                chat_state.permission = session_rules::parse_permission(permission_tier);
                let mut chat_spec =
                    session_rules::fresh_spec(&chat_state.tab_id, agent, &cwd, &sid);
                session_rules::apply_state_to_launch_spec(&chat_state, &mut chat_spec);
                assert_valid("chat", agent, &chat_spec, &mut validated_count);

                let side_spec = session_rules::side_spec(&chat_spec, 1, &sample_uuid(agent, 200));
                assert_valid("chat-side", agent, &side_spec, &mut validated_count);

                // --- Surface 2: Bot ---
                let norm_perm = mt_plugin_bots::types::normalize_bot_permission(permission_tier);
                let norm_effort =
                    mt_plugin_bots::types::normalize_bot_effort(bot_agent, Some(effort));
                assert_eq!(norm_effort.as_deref(), Some(effort));
                let bot_launch = BotChatLaunch {
                    bot_id: "bot_alpha".into(),
                    bot_name: "Alpha".into(),
                    agent: agent.command().into(),
                    cwd: cwd.clone(),
                    title: "Main".into(),
                    title_auto: None,
                    thread_id: format!("bot_{}_{}", agent.command(), lvl_idx),
                    conversation_id: String::new(),
                    provider: None,
                    model: None,
                    effort: norm_effort,
                    permission: norm_perm,
                    initial_prompt: None,
                    persona: None,
                    worker_id: None,
                    is_main: false,
                };
                let (_bot_state, bot_spec) = bot_thread_launch(
                    &bot_launch,
                    agent,
                    &bot_launch.thread_id,
                    &cwd,
                    &sid,
                    false,
                    false,
                );
                assert_valid("bot", agent, &bot_spec, &mut validated_count);

                // --- Surface 3: Workflow (UI overrides + template validation + step launch) ---
                let mut tpl = default_custom_template(1);
                tpl.id = "tpl_e2e".into();
                let step_id = tpl.steps[0].id.clone();
                let wf_perm = if permission_tier == "full" || permission_tier == "bypassPermissions"
                {
                    "full"
                } else {
                    "default"
                };
                let mut wf_state = WorkflowsUiState::new(
                    WorkflowSnapshot {
                        templates: vec![tpl.clone()],
                        runs: Vec::new(),
                    },
                    Vec::new(),
                );
                wf_state.open_launch(Some("tpl_e2e"), 0);
                assert!(wf_state.set_launch_override_agent(&step_id, agent.command()));
                assert!(wf_state.set_launch_override_effort(&step_id, Some(effort)));
                wf_state.launch.overrides[0].permission = Some(wf_perm.into());
                assert!(
                    wf_state.validate_launch_overrides().is_ok(),
                    "workflow override validation failed for {agent:?} {effort} {wf_perm}"
                );
                let mut merged_step = tpl.steps[0].clone();
                apply_override_to_spec(
                    &mut merged_step,
                    &WorkflowStepOverride {
                        step_id: step_id.clone(),
                        agent: Some(agent.command().into()),
                        provider: None,
                        model: None,
                        effort: Some(effort.into()),
                        permission: Some(wf_perm.into()),
                        skipped: false,
                    },
                );
                assert!(
                    validate_step_spec(&merged_step).is_ok(),
                    "workflow step spec validation failed for {agent:?} {effort}"
                );
                let wf_req = WorkflowStepChatOpen {
                    run_id: "run_e2e".into(),
                    step_id: step_id.clone(),
                    project_id: "p1".into(),
                    title: "Step".into(),
                    session_id: Some(sid.clone()),
                    agent: merged_step.agent.clone(),
                    cwd: cwd.clone(),
                    provider: merged_step.provider.clone(),
                    model: merged_step.model.clone(),
                    effort: merged_step.effort.clone(),
                    permission: merged_step.permission.clone(),
                    resume: false,
                    transcript: Vec::new(),
                    active_tab_id: None,
                };
                let (wf_tab, wf_agent, wf_chat_state, _) = workflow_step_launch(&wf_req);
                let wf_spec = workflow_resume_spec(&wf_tab, wf_agent, &cwd, &sid, &wf_chat_state);
                assert_valid("workflow", agent, &wf_spec, &mut validated_count);
            }
        }
    }

    // Invalid cross-agent effort (Codex + "max") must be normalized away and still validate.
    let bad_codex_bot = BotChatLaunch {
        bot_id: "bot_alpha".into(),
        bot_name: "Alpha".into(),
        agent: "codex".into(),
        cwd: cwd.clone(),
        title: "Codex".into(),
        title_auto: None,
        thread_id: "bot_codex_bad".into(),
        conversation_id: String::new(),
        provider: None,
        model: None,
        effort: Some("max".into()),
        permission: "full".into(),
        initial_prompt: None,
        persona: None,
        worker_id: None,
        is_main: false,
    };
    let (codex_state, codex_spec) = bot_thread_launch(
        &bad_codex_bot,
        AgentKind::Codex,
        "bot_codex_bad",
        &cwd,
        &sample_uuid(AgentKind::Codex, 99),
        false,
        false,
    );
    assert!(codex_state.effort.is_none());
    assert_eq!(codex_spec.permission.as_deref(), Some("bypassPermissions"));
    assert_valid(
        "bot-codex-invalid-effort",
        AgentKind::Codex,
        &codex_spec,
        &mut validated_count,
    );

    assert!(validated_count >= 180, "expected full matrix, got {validated_count}");
}

// =========================================================================
// Case 4: Automation create form -> pristine Idle (no danger box) ->
//         touched empty error -> valid schedule persists through BotsService
// =========================================================================
#[test]
fn e2e_04_automation_create_form_pristine_idle_to_touched_error_to_valid_submit() {
    let mut driver = HeadlessIntegrationDriver::new("case04");
    driver.bots.start_new_automation();

    // 1. Pristine form must stay quiet (SchedulePreview::Idle, no error).
    assert!(!driver.bots.automation_draft.schedule_touched);
    assert_eq!(driver.bots.automation_draft.schedule_error(), None);
    assert_eq!(
        driver.bots.automation_draft.schedule_preview(NOW_MS),
        SchedulePreview::Idle
    );

    // 2. Submitting while schedule is empty fails validation, and touching
    //    surfaces the inline error + SchedulePreview::Invalid.
    driver.bots.automation_draft.title = "Nightly Health".into();
    driver.bots.automation_draft.prompt = "Verify build status".into();
    assert!(driver.bots.automation_draft.to_action("bot_alpha").is_err());
    driver.bots.automation_draft.mark_schedule_touched();
    assert_eq!(
        driver.bots.automation_draft.schedule_error().as_deref(),
        Some("Schedule expression is required.")
    );
    assert!(matches!(
        driver.bots.automation_draft.schedule_preview(NOW_MS),
        SchedulePreview::Invalid(_)
    ));

    // 3. Invalid expression surfaces Invalid and blocks submit.
    driver.bots.automation_draft.expr = "2s".into();
    assert!(driver.bots.automation_draft.schedule_error().is_some());
    assert!(matches!(
        driver.bots.automation_draft.schedule_preview(NOW_MS),
        SchedulePreview::Invalid(_)
    ));
    assert!(driver.bots.automation_draft.to_action("bot_alpha").is_err());

    // 4. Valid interval expression passes, previews Next run, and creates a
    //    real persisted automation via ServiceBackend / BotsService.
    driver.bots.automation_draft.expr = "30m".into();
    assert_eq!(driver.bots.automation_draft.schedule_error(), None);
    match driver.bots.automation_draft.schedule_preview(NOW_MS) {
        SchedulePreview::Valid(text) => assert!(text.contains("Next run"), "preview={text}"),
        other => panic!("expected Valid preview, got {other:?}"),
    }
    let create_action = driver
        .bots
        .automation_draft
        .to_action("bot_alpha")
        .expect("valid create action");
    let before_count = driver.bots.bot_automations().len();
    driver
        .bots
        .run_sync(&driver.bots_backend, create_action, NOW_MS);
    assert_eq!(
        driver.bots.bot_automations().len(),
        before_count + 1,
        "new automation must persist in BotsService snapshot"
    );
    assert!(driver
        .bots
        .bot_automations()
        .iter()
        .any(|a| a.title == "Nightly Health"));

    // 5. Resetting form for another new automation clears touched/error back to Idle.
    let mut fresh = AutomationDraft::new_for_bot(driver.bots.selected_bot());
    assert!(!fresh.schedule_touched);
    assert_eq!(fresh.schedule_preview(NOW_MS), SchedulePreview::Idle);
    fresh.schedule_kind = BotScheduleKind::Cron;
    fresh.expr = "0 9 * * *".into();
    assert!(matches!(
        fresh.schedule_preview(NOW_MS),
        SchedulePreview::Valid(_)
    ));
}

// =========================================================================
// Case 5: Bots Working-on / Automation / Recent runs / Sidebar clicks
//         route accurately, and closing a thread does NOT bubble to select
// =========================================================================
#[test]
fn e2e_05_bots_navigation_routing_and_close_no_bubble() {
    let mut driver = HeadlessIntegrationDriver::new("case05");

    // Create a real non-Main manual thread + register a mirrored Task thread
    // on the real BotsService so every action round-trips through disk.
    driver.bots.run_sync(
        &driver.bots_backend,
        BotsAction::CreateSession {
            bot_id: "bot_alpha".into(),
            title: Some("Side investigation".into()),
            agent: None,
        },
        NOW_MS,
    );
    let _ = driver.bots.take_events();

    let manual_session = driver
        .bots
        .bot_sessions()
        .into_iter()
        .find(|s| s.title == "Side investigation")
        .expect("manual session created");

    let base_main = driver
        .bots
        .selected_bot()
        .expect("bot_alpha")
        .sessions[0]
        .clone();
    let mirrored_task = task_session_from(&base_main, "orch-wrk-live", "wrk-live", "running", false);
    driver
        .bots
        .snapshot
        .bots
        .iter_mut()
        .find(|b| b.id == "bot_alpha")
        .expect("bot_alpha")
        .sessions
        .push(mirrored_task.clone());
    driver.bots.set_workers(vec![
        bot_worker("wrk-live", "bot_alpha", "running", "Mapped worker"),
        bot_worker("wrk-raw", "bot_alpha", "running", "Unmapped worker"),
    ]);

    // 1. Working-on worker with mirrored thread -> routes to BotChat thread.
    let target = driver.bots.click_worker("bot_alpha", "wrk-live");
    match target {
        BotClickTarget::Chat(BotsAction::SelectSession { bot_id, session_id }) => {
            assert_eq!(bot_id, "bot_alpha");
            assert_eq!(session_id, "orch-wrk-live");
        }
        other => panic!("expected Chat route for mapped worker, got {other:?}"),
    }
    assert_eq!(driver.bots.workspace_tab, BotWorkspaceTab::Chat);
    assert!(driver.bots.take_events().iter().any(|ev| matches!(
        ev,
        BotsViewEvent::OpenBotChat { bot_id, session_id }
            if bot_id == "bot_alpha" && session_id == "orch-wrk-live"
    )));

    // 2. Unmapped Working-on worker -> opens worker overlay.
    let raw_target = driver.bots.click_worker("bot_alpha", "wrk-raw");
    assert!(matches!(raw_target, BotClickTarget::Worker));
    assert!(driver.bots.take_events().iter().any(|ev| matches!(
        ev,
        BotsViewEvent::OpenWorker { worker_id } if worker_id == "wrk-raw"
    )));

    // 3. Item linked to mapped worker -> routes directly to worker thread.
    let mut linked_item = driver
        .bots
        .snapshot
        .items
        .iter()
        .find(|item| item.bot_id == "bot_alpha")
        .expect("fixture item for bot_alpha")
        .clone();
    linked_item.id = "item_linked".into();
    linked_item.session_id = None;
    linked_item.links = vec![BotItemLink {
        kind: BotItemLinkKind::Worker,
        r#ref: "wrk-live".into(),
        label: Some("worker".into()),
        url: None,
        linked_at: 1,
    }];
    assert!(matches!(
        driver.bots.click_item(&linked_item),
        BotClickTarget::Chat(_)
    ));
    let _ = driver.bots.take_events();

    // 4. Automation row click -> switches to Automations tab & loads draft.
    let auto = BotAutomation {
        id: "auto_nav".into(),
        bot_id: "bot_alpha".into(),
        title: "Daily Digest".into(),
        prompt: "Summarize".into(),
        kind: BotAutomationKind::Standard,
        enabled: true,
        schedule_kind: BotScheduleKind::Cron,
        schedule_expr: "0 9 * * *".into(),
        last_run_at: None,
        next_run_at: None,
        last_status: None,
        last_summary: None,
        created_at: 1,
        updated_at: 1,
        extra: Default::default(),
    };
    driver.bots.click_automation(&auto);
    assert_eq!(driver.bots.workspace_tab, BotWorkspaceTab::Automations);
    assert_eq!(driver.bots.automation_draft.title, "Daily Digest");

    // 5. Recent run click -> stays on Automations tab & returns RunTranscriptRead.
    let mut run = driver
        .bots
        .snapshot
        .runs
        .iter()
        .find(|r| r.bot_id == "bot_alpha")
        .expect("fixture run for bot_alpha")
        .clone();
    run.id = "run_42".into();
    run.automation_id = "auto_nav".into();
    let run_action = driver.bots.click_run(&run);
    assert_eq!(driver.bots.workspace_tab, BotWorkspaceTab::Automations);
    assert!(matches!(
        run_action,
        BotsAction::RunTranscriptRead { ref bot_id, ref run_id, .. }
            if bot_id == "bot_alpha" && run_id == "run_42"
    ));

    // 6. Close thread action from Sidebar/row must NOT bubble into selecting or
    //    switching workspace_tab away from Automations.
    let _ = driver.bots.take_events();
    let delete_action = driver
        .bots
        .close_session_by_id("bot_alpha", &manual_session.id)
        .expect("non-Main thread is closable");
    assert_eq!(
        driver.bots.workspace_tab,
        BotWorkspaceTab::Automations,
        "closing a thread must not switch tabs or bubble into row select"
    );
    let close_events = driver.bots.take_events();
    assert!(close_events.iter().any(|ev| matches!(
        ev,
        BotsViewEvent::CloseBotChat { session_id } if session_id == &manual_session.id
    )));
    assert!(
        !close_events
            .iter()
            .any(|ev| matches!(ev, BotsViewEvent::OpenBotChat { .. })),
        "close action must never emit OpenBotChat"
    );
    driver
        .bots
        .run_sync(&driver.bots_backend, delete_action, NOW_MS);
    assert!(driver
        .bots
        .bot_sessions()
        .iter()
        .all(|s| s.id != manual_session.id));

    // 7. Sidebar thread row click -> routes to OpenBotChat + SelectSession.
    let main_session = driver
        .bots
        .selected_bot()
        .expect("bot_alpha")
        .sessions[0]
        .clone();
    let select_action = driver.bots.click_session("bot_alpha", &main_session);
    assert!(matches!(
        select_action,
        BotsAction::SelectSession { ref bot_id, ref session_id }
            if bot_id == "bot_alpha" && session_id == &main_session.id
    ));
    assert!(driver.bots.take_events().iter().any(|ev| matches!(
        ev,
        BotsViewEvent::OpenBotChat { bot_id, session_id }
            if bot_id == "bot_alpha" && session_id == &main_session.id
    )));
}

// =========================================================================
// Case 6: Cancelled worker threads filtered simultaneously across ALL 4
//         surfaces: Sidebar, Tab strip, Right panel, Workspace bar
// =========================================================================
#[test]
fn e2e_06_cancelled_worker_threads_filtered_across_all_four_surfaces() {
    let mut driver = HeadlessIntegrationDriver::new("case06");
    let base = driver
        .bots
        .selected_bot()
        .expect("bot_alpha")
        .sessions[0]
        .clone();

    let mut manual = base.clone();
    manual.id = "bsess_manual".into();
    manual.session_id = "sess_manual".into();
    manual.title = "Manual chat".into();
    manual.source = BotSessionSource::Chat;

    let running = task_session_from(&base, "orch-running", "wrk-running", "running", false);
    let completed = task_session_from(&base, "orch-completed", "wrk-completed", "completed", false);
    let cancelled = task_session_from(&base, "orch-cancelled", "wrk-cancelled", "cancelled", false);
    let archived_cancelled = task_session_from(
        &base,
        "orch-old-cancelled",
        "wrk-old-cancelled",
        "cancelled",
        true,
    );
    let stopped = task_session_from(&base, "orch-stopped", "wrk-stopped", "stopped", false);

    // Inject raw sessions directly (including cancelled/stopped) to verify
    // every single UI projection filters them defensively on its own.
    {
        let bot = driver
            .bots
            .snapshot
            .bots
            .iter_mut()
            .find(|b| b.id == "bot_alpha")
            .expect("bot_alpha");
        bot.sessions.extend([
            manual,
            running,
            completed,
            cancelled,
            archived_cancelled,
            stopped,
        ]);
        bot.active_session_id = Some("orch-cancelled".into());
    }
    driver.bots.set_workers(vec![
        bot_worker("wrk-running", "bot_alpha", "running", "Active worker"),
        bot_worker("wrk-cancelled", "bot_alpha", "cancelled", "Cancelled worker"),
    ]);

    let bot = driver.bots.selected_bot().expect("bot_alpha").clone();
    let hidden = ["orch-cancelled", "orch-old-cancelled", "orch-stopped"];

    // 1. Sidebar threads & sidebar workers
    let sidebar_ids: Vec<String> = sorted_active_sessions(&bot)
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert!(sidebar_ids.iter().any(|id| id == "bsess_alpha"));
    assert!(sidebar_ids.iter().any(|id| id == "orch-running"));
    for bad in hidden {
        assert!(!sidebar_ids.iter().any(|id| id == bad), "Sidebar leaked {bad}");
    }
    assert!(driver
        .bots
        .sidebar_workers_for_bot("bot_alpha")
        .iter()
        .all(|w| w.id != "wrk-cancelled"));

    // 2. Tab strip (`bot_tab_sessions`)
    let tab_ids: Vec<String> = driver
        .bots
        .bot_tab_sessions()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert!(tab_ids.iter().any(|id| id == "bsess_alpha"));
    assert!(tab_ids.iter().any(|id| id == "bsess_manual"));
    assert!(tab_ids.iter().any(|id| id == "orch-running"));
    // Completed task threads stay out of the tab strip by default (reachable from Bot history).
    assert!(!tab_ids.iter().any(|id| id == "orch-completed"));
    for bad in hidden {
        assert!(!tab_ids.iter().any(|id| id == bad), "Tab strip leaked {bad}");
    }

    let history = driver.bots.bot_history_entries("bot_alpha", NOW_MS);
    let history_ids: Vec<&str> = history.iter().map(|e| e.thread_id.as_str()).collect();
    assert!(history_ids.contains(&"bsess_alpha"));
    assert!(history_ids.contains(&"bsess_manual"));
    assert!(history_ids.contains(&"orch-running"));
    assert!(history_ids.contains(&"orch-completed"));
    for bad in hidden {
        assert!(!history_ids.contains(&bad), "History leaked {bad}");
    }
    let active_workers = driver.bots.active_workers_for_bot("bot_alpha");
    assert_eq!(active_workers.len(), 1);
    assert_eq!(active_workers[0].id, "wrk-running");

    // 4. Workspace bar (active thread resolution + thread_context + session lookup)
    let workspace_bar_active = bot
        .active_session_id
        .as_deref()
        .and_then(|id| bot.sessions.iter().find(|s| s.id == id && !s.is_cancelled_task()))
        .or_else(|| bot.sessions.iter().find(|s| !s.is_cancelled_task()))
        .expect("workspace bar falls back to non-cancelled session");
    assert_eq!(workspace_bar_active.id, "bsess_alpha");
    assert!(driver
        .bots
        .thread_context("bot_alpha", "orch-cancelled")
        .is_none());
    assert!(driver
        .bots
        .session_for_worker_or_thread("bot_alpha", "wrk-cancelled")
        .is_none());

    // Live snapshot transition: when a running worker transitions to cancelled,
    // `apply_snapshot_at` strips it and emits `CloseBotChat` for the closed slot.
    let mut next_snap = driver.bots.snapshot.clone();
    {
        let b = next_snap
            .bots
            .iter_mut()
            .find(|b| b.id == "bot_alpha")
            .expect("bot_alpha");
        b.active_session_id = Some("orch-running".into());
        if let Some(s) = b.sessions.iter_mut().find(|s| s.id == "orch-running") {
            s.worker_status = Some("cancelled".into());
        }
    }
    let _ = driver.bots.take_events();
    driver.bots.apply_snapshot_at(next_snap, NOW_MS + 10);
    let events = driver.bots.take_events();
    assert!(events.iter().any(|ev| matches!(
        ev,
        BotsViewEvent::CloseBotChat { session_id } if session_id == "orch-running"
    )));
    assert!(driver
        .bots
        .bot_sessions()
        .iter()
        .all(|s| !s.is_cancelled_task()));
}

// =========================================================================
// Case 7: Chat off-bottom scroll preserves anchor across streaming chunks,
//         tool-run folding, and history prefix insertion (never jumps to 0)
// =========================================================================
#[test]
fn e2e_07_chat_timeline_scroll_off_bottom_preserves_anchor_across_stream_fold_and_prefix() {
    let mut driver = HeadlessIntegrationDriver::new("case07");
    let slot = &mut driver.chat_slots[0];

    let mut initial = Vec::new();
    for i in 0..4 {
        let mut u = ChatMessage::new(Role::User, format!("user turn {i}"))
            .with_status(MessageStatus::Complete);
        u.id = Some(format!("msg-u-{i}"));
        initial.push(u);

        let mut t1 = ChatMessage::new(Role::Tool, format!("read_file #{i}"))
            .with_status(MessageStatus::Complete);
        t1.id = Some(format!("msg-t1-{i}"));
        t1.tool = Some(ChatToolState {
            id: format!("tool-read-{i}"),
            name: "read".into(),
            args: Some(serde_json::json!({ "path": format!("src/f{i}.rs") })),
            output: "ok".into(),
            ..Default::default()
        });
        initial.push(t1);

        let mut t2 = ChatMessage::new(Role::Tool, format!("grep #{i}"))
            .with_status(MessageStatus::Complete);
        t2.id = Some(format!("msg-t2-{i}"));
        t2.tool = Some(ChatToolState {
            id: format!("tool-grep-{i}"),
            name: "grep".into(),
            args: Some(serde_json::json!({ "pattern": "foo" })),
            output: "hit".into(),
            ..Default::default()
        });
        initial.push(t2);

        let mut a = ChatMessage::new(Role::Assistant, format!("assistant answer {i}"))
            .with_status(MessageStatus::Complete);
        a.id = Some(format!("msg-a-{i}"));
        initial.push(a);
    }

    slot.chat_state.set_messages(initial.clone());
    assert_eq!(
        slot.scroll.sync_replace(&slot.chat_state),
        SyncOutcome::ResetToBottom
    );
    assert!(slot.scroll.is_following());

    // Locate the display row for message `msg-a-2` and scroll off-bottom there.
    let row_index_for_msg = |state: &ChatState, msg_id: &str| -> usize {
        state
            .display_rows()
            .iter()
            .position(|row| match row {
                DisplayRow::Item { item_index } => state.timeline()[*item_index]
                    .indices
                    .iter()
                    .any(|&idx| state.messages()[idx].id.as_deref() == Some(msg_id)),
                _ => false,
            })
            .expect("anchor message row exists")
    };
    let anchor_row = row_index_for_msg(&slot.chat_state, "msg-a-2");
    assert!(anchor_row > 0, "anchor must be mid-history, not row 0");
    slot.scroll.handle().scroll_to(ListOffset {
        item_ix: anchor_row,
        offset_in_item: px(19.0),
    });
    assert!(!slot.scroll.is_following());

    // 1. Append streaming chunks at the tail -> anchor stays exact (not 0).
    slot.chat_state.push_text("streaming chunk 1");
    assert_eq!(
        slot.scroll.sync_streaming(&slot.chat_state),
        SyncOutcome::Preserved
    );
    slot.chat_state.push_text(" + streaming chunk 2");
    assert_eq!(
        slot.scroll.sync_streaming(&slot.chat_state),
        SyncOutcome::Preserved
    );
    let top_after_stream = slot.scroll.handle().logical_scroll_top();
    assert_eq!(top_after_stream.item_ix, anchor_row);
    assert_eq!(top_after_stream.offset_in_item.as_f32(), 19.0);
    assert!(!slot.scroll.is_following());

    // 2. Toggle an earlier tool-run fold (changes row count above our anchor!)
    //    -> anchor remaps to the exact same `msg-a-2` row, never row 0.
    let first_tool_run_id = slot
        .chat_state
        .display_rows()
        .iter()
        .find_map(|row| match row {
            DisplayRow::ToolRun { id, .. } => Some(id.clone()),
            _ => None,
        })
        .expect("at least one collapsible tool run exists");
    slot.chat_state.toggle_tool_run(&first_tool_run_id);
    assert_eq!(
        slot.scroll.sync_general(&slot.chat_state),
        SyncOutcome::Preserved
    );
    let expected_after_toggle = row_index_for_msg(&slot.chat_state, "msg-a-2");
    let top_after_toggle = slot.scroll.handle().logical_scroll_top();
    assert_eq!(top_after_toggle.item_ix, expected_after_toggle);
    assert_ne!(top_after_toggle.item_ix, 0);
    assert!(!slot.scroll.is_following());

    // 3. Prepend older history messages (prefix insertion) -> anchor shifts by
    //    exactly the inserted prefix rows and stays pinned to `msg-a-2`.
    let mut with_prefix = Vec::new();
    for p in 0..3 {
        let mut old = ChatMessage::new(Role::User, format!("older history {p}"))
            .with_status(MessageStatus::Complete);
        old.id = Some(format!("msg-old-{p}"));
        with_prefix.push(old);
    }
    with_prefix.extend(slot.chat_state.messages().iter().cloned());
    slot.chat_state.set_messages(with_prefix);
    assert_eq!(
        slot.scroll.sync_replace(&slot.chat_state),
        SyncOutcome::Preserved
    );
    let expected_after_prefix = row_index_for_msg(&slot.chat_state, "msg-a-2");
    let top_after_prefix = slot.scroll.handle().logical_scroll_top();
    assert_eq!(top_after_prefix.item_ix, expected_after_prefix);
    assert!(top_after_prefix.item_ix >= expected_after_toggle + 3);
    assert!(!slot.scroll.is_following());
}

// =========================================================================
// Case 8: Closing a tab with side chat / workers cleans up child side chats
//         + triggers stop_all, AND Bot Main thread 3-layer close protection
// =========================================================================
#[test]
fn e2e_08_close_tab_cleans_side_chat_triggers_stop_all_and_protects_bot_main_3_layers() {
    let mut driver = HeadlessIntegrationDriver::new("case08");
    let cwd = driver.root.to_string_lossy().to_string();
    driver.seed_project("p1", "Alpha", &cwd);
    driver.seed_terminal_session("term_a", "p1", "Agent A", Some("claude"), &cwd);
    driver.seed_terminal_session("term_b", "p1", "Shell B", None, &cwd);
    assert!(driver.toggle_terminal_chat_face("term_a"));

    // Part A: Chat tab with associated side chat + sibling tab.
    let chat_parent = driver.click_plus_new_chat(&cwd, "p1");
    let chat_sibling = driver.click_plus_new_chat(&cwd, "p1");
    let side_id = driver.open_side_chat_for(&chat_parent);
    assert!(driver.chat_slots.iter().any(|s| s.state.tab_id == side_id));

    // Close parent chat tab via tab close path -> removes parent AND its side chat,
    // triggers orchestration::stop_all, leaves sibling intact.
    assert!(driver.close_chat_tab(&chat_parent, "p1"));
    assert!(driver
        .chat_slots
        .iter()
        .all(|s| s.state.tab_id != chat_parent));
    assert!(
        driver.chat_slots.iter().all(|s| s.state.tab_id != side_id),
        "closing parent chat tab must remove associated side chat"
    );
    assert!(driver
        .side_chat_close_log
        .iter()
        .any(|(id, reason)| id == &side_id && reason == "parent closed"));
    assert!(driver.stop_all_log.iter().any(|id| id == &chat_parent));
    assert!(driver
        .chat_slots
        .iter()
        .any(|s| s.state.tab_id == chat_sibling));

    // Closing the LAST main chat when it still has a side chat must close its
    // side chat AND reset the remaining slot (never leaving 0 slots!).
    driver.chat_slots.retain(|s| s.state.tab_id == chat_sibling);
    let last_side = driver.open_side_chat_for(&chat_sibling);
    assert_eq!(driver.chat_slots.len(), 2);
    assert!(driver.close_chat_tab(&chat_sibling, "p1"));
    assert_eq!(driver.chat_slots.len(), 1, "workspace must keep 1 reset slot");
    assert!(driver.chat_slots.iter().all(|s| s.state.tab_id != last_side));
    assert!(!driver.chat_slots[0].state.side);

    // Part B: Closing terminal tab with follow face & workers calls stop_all,
    // terminates PTY, removes follow face, and focuses sibling terminal.
    assert!(driver.close_terminal_tab("term_a"));
    assert!(driver.terminated_ptys.iter().any(|id| id == "term_a"));
    assert!(driver.stop_all_log.iter().any(|id| id == "term_a"));
    assert!(!driver.is_following_terminal("term_a"));
    assert_eq!(driver.active_session.as_deref(), Some("term_b"));

    // Part C: Bot Main Coordinator thread 3-layer protection.
    let bot = driver.bots.selected_bot().expect("bot_alpha").clone();
    let main_thread = bot.sessions[0].clone();
    assert!(bot.is_main_session(&main_thread.id));

    // Layer 1 (Backend BotsService): rejects deletion by record id AND session_id alias.
    let err_by_id = driver
        .bots_backend
        .session_delete("bot_alpha", &main_thread.id)
        .expect_err("backend must reject deleting Main by record id");
    assert!(err_by_id.contains("Main thread cannot be closed"), "{err_by_id}");
    let err_by_alias = driver
        .bots_backend
        .session_delete("bot_alpha", &main_thread.session_id)
        .expect_err("backend must reject deleting Main by conversation alias");
    assert!(
        err_by_alias.contains("Main thread cannot be closed"),
        "{err_by_alias}"
    );

    // Layer 2 (BotsUiState navigation + DeleteSession action): returns None, emits 0 events.
    let _ = driver.bots.take_events();
    assert!(driver.bots.is_main_thread_session("bot_alpha", &main_thread.id));
    assert!(driver
        .bots
        .close_session_by_id("bot_alpha", &main_thread.id)
        .is_none());
    assert!(driver.bots.take_events().is_empty());
    driver.bots.run_sync(
        &driver.bots_backend,
        BotsAction::DeleteSession {
            bot_id: "bot_alpha".into(),
            session_id: main_thread.id.clone(),
        },
        NOW_MS,
    );
    assert!(driver
        .bots
        .bot_sessions()
        .iter()
        .any(|s| s.id == main_thread.id));

    // Layer 3 (UI close-eligibility + ChatWorkspace slot close guard).
    assert!(
        !session_is_closable(&bot, &main_thread),
        "UI must never mark Main thread as closable"
    );
    let mut main_slot =
        HeadlessChatSlot::new(ChatSessionState::new(&main_thread.id, AgentKind::Pi, &cwd));
    main_slot.bot_is_main = true;
    driver.chat_slots.push(main_slot);
    assert!(
        !driver.close_chat_tab(&main_thread.id, "p1"),
        "ChatWorkspace close planner must refuse closing bot_is_main slot"
    );
    assert!(driver
        .chat_slots
        .iter()
        .any(|s| s.state.tab_id == main_thread.id));
}

// =========================================================================
// Case 9: Keyboard shortcut dispatch against actual BINDINGS & intercept rules
// =========================================================================
#[test]
fn e2e_09_keyboard_shortcut_dispatch_matches_actual_bindings() {
    let mut driver = HeadlessIntegrationDriver::new("case09");
    let cwd = driver.root.to_string_lossy().to_string();
    driver.seed_project("p1", "Alpha", &cwd);
    driver.seed_project("p2", "Beta", &cwd);
    driver.seed_terminal_session("t1", "p1", "Term 1", None, &cwd);
    driver.seed_terminal_session("t2", "p1", "Term 2", None, &cwd);
    driver.seed_terminal_session("t3", "p1", "Term 3", None, &cwd);
    assert_eq!(driver.active_session.as_deref(), Some("t3"));

    // 1. Ctrl+F in Terminal -> MUST Propagate (do not steal readline/vim Ctrl+F).
    driver.active_tab = MainTab::Terminal;
    assert_eq!(
        driver.press_keystroke(&keystroke("f", true, false, false)),
        KeyIntercept::Propagate
    );
    assert!(!driver.find_bar_open);

    // 2. Ctrl+- in Terminal -> Propagate (readline undo); in Chat -> ZoomOut.
    assert_eq!(
        driver.press_keystroke(&keystroke("-", true, false, false)),
        KeyIntercept::Propagate
    );
    assert_eq!(driver.zoom_delta, 0.0);

    // 3. Ctrl+Tab / Ctrl+Shift+Tab -> cycle terminal tabs with wrap-around.
    assert_eq!(
        driver.press_keystroke(&keystroke("tab", true, false, false)),
        KeyIntercept::Dispatch(ShellAction::NextTab)
    );
    assert_eq!(driver.active_session.as_deref(), Some("t1"));
    assert_eq!(
        driver.press_keystroke(&keystroke("tab", true, true, false)),
        KeyIntercept::Dispatch(ShellAction::PrevTab)
    );
    assert_eq!(driver.active_session.as_deref(), Some("t3"));

    // 4. Ctrl+Shift+W -> CloseTab closes active terminal tab (t3 -> focuses t2).
    assert_eq!(
        driver.press_keystroke(&keystroke("w", true, true, false)),
        KeyIntercept::Dispatch(ShellAction::CloseTab)
    );
    assert_eq!(driver.active_session.as_deref(), Some("t2"));
    assert!(driver.terminated_ptys.iter().any(|id| id == "t3"));

    // 5. Ctrl+Shift+T -> NewChat opens chat surface; Ctrl+F inside Chat opens Find!
    assert_eq!(
        driver.press_keystroke(&keystroke("t", true, true, false)),
        KeyIntercept::Dispatch(ShellAction::NewChat)
    );
    assert_eq!(driver.active_tab, MainTab::Chat);
    assert_eq!(
        driver.press_keystroke(&keystroke("f", true, false, false)),
        KeyIntercept::Dispatch(ShellAction::Find)
    );
    assert!(driver.find_bar_open);

    // 6. Ctrl+- inside Chat -> Dispatches ZoomOut; Ctrl+0 -> ZoomReset.
    assert_eq!(
        driver.press_keystroke(&keystroke("-", true, false, false)),
        KeyIntercept::Dispatch(ShellAction::ZoomOut)
    );
    assert_eq!(driver.zoom_delta, -1.0);
    assert_eq!(
        driver.press_keystroke(&keystroke("0", true, false, false)),
        KeyIntercept::Dispatch(ShellAction::ZoomReset)
    );
    assert_eq!(driver.zoom_delta, 0.0);

    // 7. Ctrl+B toggles sidebar; Ctrl+, toggles the gear settings menu; Escape dismisses overlay
    //    only while an overlay is open (otherwise Propagates).
    assert!(driver.sidebar_visible);
    assert_eq!(
        driver.press_keystroke(&keystroke("b", true, false, false)),
        KeyIntercept::Dispatch(ShellAction::ToggleSidebar)
    );
    assert!(!driver.sidebar_visible);

    assert_eq!(
        driver.press_keystroke(&keystroke("escape", false, false, false)),
        KeyIntercept::Propagate
    );
    assert_eq!(
        driver.press_keystroke(&keystroke(",", true, false, false)),
        KeyIntercept::Dispatch(ShellAction::OpenSettings)
    );
    assert!(driver.menu_open);
    assert_eq!(
        driver.press_keystroke(&keystroke("escape", false, false, false)),
        KeyIntercept::Dispatch(ShellAction::DismissOverlay)
    );
    assert!(!driver.menu_open);


    // 8. Ctrl+2 selects second project.
    assert_eq!(
        driver.press_keystroke(&keystroke("2", true, false, false)),
        KeyIntercept::Dispatch(ShellAction::SelectProject(2))
    );
    assert_eq!(driver.selected_project.as_deref(), Some("p2"));
}

// =========================================================================
// Case 10: MT_HEADLESS=1 workspace.json cross-restart write/reload/reconcile
//          with legacy chatThinking-only, empty model, legacy permission compat
// =========================================================================
#[test]
fn e2e_10_headless_workspace_json_roundtrip_and_legacy_compat() {
    // 1. Verify headless launch isolation contract:
    //    - headless WITHOUT explicit MT_USER_DATA_DIR stays in-memory & isolated path
    //    - headless WITH explicit MT_USER_DATA_DIR persists to the injected file
    let fake_real = PathBuf::from("C:/Users/fake/AppData/Roaming/MultiTerminals/workspace.json");
    let isolated_path = startup_workspace_path_with_override(false, true, false, &fake_real);
    assert_ne!(isolated_path, fake_real);
    assert!(!SettingsPersistence::for_launch_with_override(false, true, false, &fake_real)
        .is_persistent());

    let driver = HeadlessIntegrationDriver::new("case10");
    let root_for_restart = driver.root.clone();
    let ws_path = driver.workspace_path.clone();
    assert!(driver.persistence.is_persistent());
    assert_eq!(driver.persistence.path(), Some(ws_path.as_path()));

    // 2. Seed a legacy workspace.json containing:
    //    - unknown extra top-level key ("futureMeta") that must survive saves
    //    - legacy Pi session with ONLY `chatThinking: "max"` (no chatEffort)
    //    - stale Pi session with blank model `"   "`, stray provider, bogus effort
    //    - Codex session with padded model, stray provider, unsupported effort "max",
    //      and legacy permission `"full"`
    //    - Claude session with empty model `""`, effort `"xhigh"`, legacy permission `"default"`
    let cwd = driver.root.to_string_lossy().to_string();
    let seed_json = serde_json::json!({
        "version": 1,
        "futureMeta": { "keepAcrossRestart": true },
        "workspaces": [],
        "projects": [
            { "id": "p1", "name": "Demo", "path": cwd, "collapsed": false }
        ],
        "sessions": [
            {
                "id": "legacy-pi-thinking",
                "projectId": "p1",
                "title": "Legacy Pi",
                "cwd": cwd,
                "command": "pi",
                "surface": "chat",
                "conversationId": "pi-sess-legacy",
                "chatThinking": "max"
            },
            {
                "id": "stale-pi-empty",
                "projectId": "p1",
                "title": "Stale Pi",
                "cwd": cwd,
                "command": "pi",
                "surface": "chat",
                "conversationId": "pi-sess-stale",
                "chatModel": "   ",
                "chatProvider": "anthropic",
                "chatEffort": "bogus",
                "chatThinking": "bogus"
            },
            {
                "id": "legacy-codex",
                "projectId": "p1",
                "title": "Legacy Codex",
                "cwd": cwd,
                "command": "codex",
                "surface": "chat",
                "conversationId": "11111111-2222-4333-8444-555555555501",
                "chatModel": " gpt-5 ",
                "chatProvider": "openai",
                "chatEffort": "max",
                "chatPermission": "full"
            },
            {
                "id": "legacy-claude",
                "projectId": "p1",
                "title": "Legacy Claude",
                "cwd": cwd,
                "command": "claude",
                "surface": "chat",
                "conversationId": "11111111-2222-4333-8444-555555555502",
                "chatModel": "",
                "chatProvider": "anthropic",
                "chatEffort": "xhigh",
                "chatPermission": "default"
            }
        ],
        "activeProjectId": "p1",
        "activeSessionId": "legacy-pi-thinking",
        "layouts": {}
    });
    std::fs::write(
        &ws_path,
        serde_json::to_string_pretty(&seed_json).expect("serialize seed"),
    )
    .expect("write seed workspace.json");

    // 3. First boot: load, restore each chat session through ChatSessionState,
    //    validate every launch spec via real chat_process::validate() & build_args(),
    //    then merge & save normalized state back to workspace.json.
    let loaded = load_workspace(&ws_path);
    assert_eq!(loaded.state.sessions.len(), 4);

    let mut normalized_records = Vec::new();
    for session in &loaded.state.sessions {
        let record = AppView::chat_record_from_session(session).expect("chat session");
        let agent = AgentKind::from_command(&record.agent).expect("known agent");
        let mut chat = ChatSessionState::new(&record.id, agent, &record.cwd);
        chat.apply_persisted(&record);
        let spec = chat.restart_spec(&record.id, None);
        assert!(
            chat_process::validate(&spec).is_ok(),
            "restored {} failed validate(): {:?}",
            record.id,
            chat_process::validate(&spec)
        );
        let args = chat_process::build_args(&spec);
        match record.id.as_str() {
            "legacy-pi-thinking" => {
                assert_eq!(chat.thinking_level.as_deref(), Some("max"));
                assert_eq!(chat.effort.as_deref(), Some("max"));
                assert!(args.windows(2).any(|w| w == ["--thinking", "max"]));
            }
            "stale-pi-empty" => {
                assert!(chat.model.is_none());
                assert!(chat.provider.is_none());
                assert!(chat.effort.is_none());
                assert!(chat.thinking_level.is_none());
            }
            "legacy-codex" => {
                assert_eq!(chat.model.as_deref(), Some("gpt-5"));
                assert!(chat.provider.is_none());
                assert!(chat.effort.is_none(), "Codex must drop invalid 'max'");
                assert_eq!(chat.permission, ChatPermission::BypassPermissions);
            }
            "legacy-claude" => {
                assert!(chat.model.is_none());
                assert!(chat.provider.is_none());
                assert_eq!(chat.effort.as_deref(), Some("xhigh"));
                assert_eq!(chat.permission, ChatPermission::AcceptEdits);
                assert!(args.iter().any(|a| a == "--effort=xhigh"));
            }
            other => panic!("unexpected session {other}"),
        }
        normalized_records.push(chat.to_persisted());
    }

    let mut next_state: PersistedState = loaded.state.clone();
    next_state.sessions = normalized_records
        .into_iter()
        .map(|rec| AppView::session_from_chat_record(rec, "p1".into()))
        .collect();
    driver
        .persistence
        .save_state(&next_state)
        .expect("persist normalized workspace.json");

    // 4. Simulate restart: open a fresh driver pointing at the same workspace.json
    //    (we prevent the first driver from deleting the shared root by forgetting
    //    it only after transferring ownership to `restarted`).
    std::mem::forget(driver);
    let restarted = HeadlessIntegrationDriver::in_root(root_for_restart);
    assert_eq!(restarted.workspace.state.projects.len(), 1);
    assert_eq!(restarted.workspace.state.sessions.len(), 4);

    let find = |id: &str| {
        restarted
            .workspace
            .state
            .sessions
            .iter()
            .find(|s| s.id == id)
            .expect("reconciled session present after restart")
    };
    assert_eq!(find("legacy-pi-thinking").chat_thinking.as_deref(), Some("max"));
    assert_eq!(find("legacy-pi-thinking").chat_effort.as_deref(), Some("max"));
    assert!(find("stale-pi-empty").chat_model.is_none());
    assert!(find("stale-pi-empty").chat_provider.is_none());
    assert_eq!(find("legacy-codex").chat_model.as_deref(), Some("gpt-5"));
    assert!(find("legacy-codex").chat_provider.is_none());
    assert!(find("legacy-codex").chat_effort.is_none());
    assert_eq!(
        find("legacy-codex").chat_permission.as_deref(),
        Some("bypassPermissions")
    );
    assert!(find("legacy-claude").chat_model.is_none());
    assert_eq!(find("legacy-claude").chat_effort.as_deref(), Some("xhigh"));
    assert_eq!(
        find("legacy-claude").chat_permission.as_deref(),
        Some("acceptEdits")
    );

    // Extra unknown top-level keys must survive the round-trip untouched.
    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&restarted.workspace_path).expect("read persisted json"),
    )
    .expect("valid persisted json");
    assert_eq!(raw["futureMeta"]["keepAcrossRestart"], serde_json::json!(true));

    // Confirm temp dir cleanup works cleanly when `restarted` drops.
    let cleanup_path: PathBuf = restarted.root.clone();
    drop(restarted);
    assert!(
        !Path::new(&cleanup_path).exists(),
        "RAII drop must leave zero temp files behind"
    );
}


// =========================================================================
// Case 11: Stopping running/failed workers and `mt-bot thread close` sync
//          every GPUI surface (sidebar, titlebar tabs, Working on, Chats+History)
//          and emit `CloseBotChat` while strictly protecting Main.
// =========================================================================
#[test]
fn e2e_11_orch_stop_failed_worker_and_bot_thread_close_sync_all_surfaces() {
    let dir = std::env::temp_dir().join(format!(
        "mt-e2e-case11-{}-{}",
        std::process::id(),
        NOW_MS
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let svc = mt_plugin_bots::BotsService::new_for_test(
        dir.clone(),
        Arc::new(SilentAutomationRunner),
    );
    let bot = svc
        .create_bot(mt_plugin_bots::types::BotCreateInput {
            name: "E2E Stop & Close".into(),
            ..Default::default()
        })
        .expect("create bot");
    let main_id = bot.main_session_id.clone().expect("main session id");
    let side = svc
        .session_create(&bot.id, Some("Side topic".into()), None)
        .expect("create side chat");

    let sync = |wid: &str, status: &str| {
        svc.sync_worker_session(
            &bot.id,
            &mt_core::host_spi::BotWorkerSessionSync {
                worker_id: wid.into(),
                tab_id: format!("orch-{wid}"),
                session_id: format!("conv-{wid}"),
                parent_session_id: main_id.clone(),
                title: format!("Task {wid}"),
                agent: "pi".into(),
                cwd: dir.display().to_string(),
                status: status.into(),
                worktree_path: None,
            },
        );
    };
    sync("wrk-run", "running");
    sync("wrk-fail", "failed");
    sync("wrk-done", "completed");

    let mut ui = mt_gpui_bots::state::BotsUiState::new(svc.snapshot());
    ui.select_bot(&bot.id);
    ui.set_workers(vec![
        mt_gpui_bots::forms::BotWorker {
            id: "wrk-run".into(),
            bot_id: bot.id.clone(),
            bot_item_id: None,
            title: "Task wrk-run".into(),
            status: "running".into(),
            waiting_approval: false,
            created_at: 10,
            stalled: false,
            approval_tool: None,
            pending_question: None,
        },
        mt_gpui_bots::forms::BotWorker {
            id: "wrk-fail".into(),
            bot_id: bot.id.clone(),
            bot_item_id: None,
            title: "Task wrk-fail".into(),
            status: "failed".into(),
            waiting_approval: false,
            created_at: 11,
            stalled: false,
            approval_tool: None,
            pending_question: None,
        },
    ]);
    let _ = ui.take_events();

    // 1. Stop both the running worker and the already-failed worker.
    sync("wrk-run", "cancelled");
    sync("wrk-fail", "cancelled");
    ui.set_workers(vec![mt_gpui_bots::forms::BotWorker {
        id: "wrk-run".into(),
        bot_id: bot.id.clone(),
        bot_item_id: None,
        title: "Task wrk-run".into(),
        status: "cancelled".into(),
        waiting_approval: false,
        created_at: 10,
        stalled: false,
        approval_tool: None,
        pending_question: None,
    }]);
    ui.apply_snapshot_at(svc.snapshot(), NOW_MS + 10);
    let stop_events = ui.take_events();
    assert!(stop_events.iter().any(|ev| matches!(
        ev,
        BotsViewEvent::CloseBotChat { session_id } if session_id == "orch-wrk-run"
    )));
    assert!(stop_events.iter().any(|ev| matches!(
        ev,
        BotsViewEvent::CloseBotChat { session_id } if session_id == "orch-wrk-fail"
    )));

    let selected = ui.selected_bot().unwrap().clone();
    for removed in ["orch-wrk-run", "orch-wrk-fail"] {
        assert!(sorted_active_sessions(&selected)
            .iter()
            .all(|s| s.id != removed));
        assert!(ui.bot_tab_sessions().iter().all(|s| s.id != removed));
        assert!(ui
            .bot_history_entries(&bot.id, NOW_MS + 10)
            .iter()
            .all(|e| e.thread_id != removed));
    }
    assert!(ui.sidebar_workers_for_bot(&bot.id).is_empty());
    assert!(ui.active_workers_for_bot(&bot.id).is_empty());

    // 2. `mt-bot thread close` HTTP route rejects Main (403) and deletes normal Chat & completed Task.
    let mut headers = std::collections::HashMap::new();
    headers.insert("X-MT-Bot-Id".into(), bot.id.clone());

    let (main_status, _) = mt_plugin_bots::http::dispatch(
        &svc,
        "POST",
        "/v1/bots/threads/close",
        "",
        &headers,
        serde_json::json!({ "id": main_id }).to_string().as_bytes(),
    );
    assert_eq!(main_status, 403);

    for target in [side.id.as_str(), "orch-wrk-done"] {
        let (code, body) = mt_plugin_bots::http::dispatch(
            &svc,
            "POST",
            "/v1/bots/threads/close",
            "",
            &headers,
            serde_json::json!({ "id": target }).to_string().as_bytes(),
        );
        assert_eq!(code, 200, "close {target}: {body}");
    }
    ui.apply_snapshot_at(svc.snapshot(), NOW_MS + 20);
    let close_events = ui.take_events();
    assert!(close_events.iter().any(|ev| matches!(
        ev,
        BotsViewEvent::CloseBotChat { session_id } if session_id == &side.id
    )));
    assert!(close_events.iter().any(|ev| matches!(
        ev,
        BotsViewEvent::CloseBotChat { session_id } if session_id == "orch-wrk-done"
    )));
    let remaining = ui.selected_bot().unwrap();
    assert_eq!(remaining.sessions.len(), 1);
    assert_eq!(remaining.sessions[0].id, main_id);

    let _ = std::fs::remove_dir_all(&dir);
}


// =========================================================================
// Case 12: SSOT projection invariants — Project SessionRegistry (TitleBar
//          + Sidebar + Close/Switch plans) and BotThreadProjection across
//          all four surfaces (Sidebar / TitleBar Tabs / Working on / Chats).
// =========================================================================
#[test]
fn e2e_12_session_registry_and_bot_four_view_projection_invariants() {
    use super::session_registry::{
        SessionActivatePlan, SessionClosePlan, SessionRegistry, SurfaceSwitchPlan,
    };
    use mt_gpui_bots::{BotThreadProjection, ThreadDotKind};
    use mt_plugin_bots::types::{
        BotCreateInput, BotItemCreateInput, BotItemLinkInput, BotItemLinkKind, BotItemStatus,
    };

    // ---- Part A: Project SessionRegistry SSOT ----
    let mut driver = HeadlessIntegrationDriver::new("case12");
    driver.seed_project("p_alpha", "Alpha", "C:\\Users\\alice\\projects\\Alpha\\");
    driver.seed_project("p_beta", "Beta", "C:\\Users\\alice\\projects\\Beta");
    driver.seed_terminal_session("t_alpha_pi", "p_alpha", "Pi", Some("pi"), "C:\\Users\\alice\\projects\\Alpha");
    driver.seed_terminal_session("t_alpha_sh", "p_alpha", "Shell", None, "C:\\Users\\alice\\projects\\Alpha");
    driver.seed_terminal_session("t_beta_sh", "p_beta", "Beta", None, "C:\\Users\\alice\\projects\\Beta");

    let merged_chat = driver.click_plus_new_chat("c:/users/alice/projects/alpha", "p_beta");
    let slots = vec![
        (merged_chat.clone(), "Chat 1".into()),
        ("gpui_unmerged".into(), "Chat 2".into()),
        ("gpui_placeholder".into(), "Blank".into()),
    ];
    let registry = SessionRegistry {
        sessions: &driver.workspace.state.sessions,
        chat_slots: &slots,
        selected_project: Some("p_alpha"),
        active_chat: Some("gpui_unmerged"),
        active_session: Some("t_alpha_pi"),
        chat_placeholder_id: Some("gpui_placeholder"),
        layout: driver.layout.as_ref(),
        chat_surface_visible: false,
    };

    let titlebar_alpha = registry.titlebar_entries();
    let sidebar_alpha = registry.sidebar_entries("p_alpha");
    assert_eq!(titlebar_alpha, sidebar_alpha, "titlebar and sidebar must never drift");
    assert_eq!(registry.project_session_count("p_alpha"), titlebar_alpha.len());
    let alpha_ids: Vec<&str> = titlebar_alpha.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(alpha_ids, vec!["t_alpha_pi", "t_alpha_sh", merged_chat.as_str(), "gpui_unmerged"]);
    let beta_ids: Vec<String> = registry.sidebar_entries("p_beta").into_iter().map(|e| e.id).collect();
    assert_eq!(beta_ids, vec!["t_beta_sh".to_string()]);

    assert_eq!(
        registry.plan_activate("gpui_unmerged"),
        SessionActivatePlan::HydrateAndShowChat {
            project_id: "p_alpha".into(),
            session_id: "gpui_unmerged".into(),
        }
    );
    assert_eq!(
        registry.plan_close("gpui_unmerged"),
        SessionClosePlan::CloseChat { session_id: "gpui_unmerged".into() }
    );
    assert_eq!(
        registry.plan_toggle_terminal_chat_face("t_alpha_pi", false),
        SurfaceSwitchPlan::OpenTerminalChatFace { session_id: "t_alpha_pi".into(), project_id: "p_alpha".into() }
    );
    assert!(matches!(
        registry.plan_toggle_terminal_chat_face("t_alpha_sh", false),
        SurfaceSwitchPlan::Unavailable(_)
    ));
    assert_eq!(
        registry.plan_switch_chat_to_terminal(&merged_chat, false),
        SurfaceSwitchPlan::DetachChatToTerminal {
            session_id: merged_chat.clone(),
            project_id: "p_alpha".into(),
            title: "Chat 2".into(),
        }
    );

    // ---- Part B: Bot four-view projection SSOT ----
    let dir = std::env::temp_dir().join(format!("mt-e2e-case12-{}-{}", std::process::id(), NOW_MS));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let svc = mt_plugin_bots::BotsService::new_for_test(dir.clone(), Arc::new(SilentAutomationRunner));
    let bot = svc
        .create_bot(BotCreateInput { name: "SSOT Bot".into(), ..Default::default() })
        .expect("create bot");
    let main_id = bot.main_session_id.clone().expect("main id");
    let normal_chat = svc.session_create(&bot.id, Some("Architecture Q&A".into()), None).expect("chat");

    let mk_item = |title: &str, status: BotItemStatus| {
        svc.create_item(BotItemCreateInput {
            bot_id: bot.id.clone(),
            title: title.into(),
            status: Some(status),
            ..Default::default()
        })
        .expect("create item")
    };
    let item_direct = mk_item("Item linked via bot_item_id", BotItemStatus::Working);
    let item_link = mk_item("Item linked via Worker link", BotItemStatus::Working);
    let _ = svc.link_item(
        Some(&bot.id),
        BotItemLinkInput {
            item_id: item_link.id.clone(),
            kind: BotItemLinkKind::Worker,
            r#ref: "wrk-wait".into(),
            label: None,
            url: None,
        },
    );
    let item_free = mk_item("Standalone open item", BotItemStatus::Planned);

    let sync_worker = |wid: &str, status: &str| {
        svc.sync_worker_session(
            &bot.id,
            &mt_core::host_spi::BotWorkerSessionSync {
                worker_id: wid.into(),
                tab_id: format!("orch-{wid}"),
                session_id: format!("conv-{wid}"),
                parent_session_id: main_id.clone(),
                title: format!("Task {wid}"),
                agent: "pi".into(),
                cwd: dir.display().to_string(),
                status: status.into(),
                worktree_path: None,
            },
        );
    };
    sync_worker("wrk-run", "running");
    sync_worker("wrk-wait", "waiting_answer");
    sync_worker("wrk-done", "completed");
    sync_worker("wrk-fail", "failed");

    let mut ui = mt_gpui_bots::state::BotsUiState::new(svc.snapshot());
    ui.select_bot(&bot.id);
    if let Some(b) = ui.snapshot.bots.iter_mut().find(|b| b.id == bot.id) {
        if let Some(main) = b.sessions.iter_mut().find(|s| s.id == main_id) {
            main.title = "  ".into();
        }
        let template = b.sessions[0].clone();
        b.sessions.push(task_session_from(&template, "orch-wrk-cancel", "wrk-cancel", "cancelled", false));
        b.sessions.push(task_session_from(&template, "orch-wrk-stop", "wrk-stop", "stopped", true));
        b.active_session_id = Some("orch-wrk-cancel".into());
    }
    let mut w_run = bot_worker("wrk-run", &bot.id, "running", "Task wrk-run");
    w_run.bot_item_id = Some(item_direct.id.clone());
    ui.set_workers(vec![
        w_run,
        bot_worker("wrk-wait", &bot.id, "waiting_answer", "Task wrk-wait"),
        bot_worker("wrk-standalone", &bot.id, "running", "Standalone worker"),
        bot_worker("wrk-cancel", &bot.id, "cancelled", "Cancelled worker"),
    ]);
    ui.set_thread_activity(&bot.id, &normal_chat.id, false, true);

    let proj = BotThreadProjection::for_bot(&ui, &bot.id, NOW_MS).expect("bot projection");
    assert_eq!(proj.active_session_id.as_deref(), Some(main_id.as_str()));

    for bad in ["orch-wrk-cancel", "orch-wrk-stop"] {
        assert!(proj.all_visible.iter().all(|t| t.session.id != bad));
        assert!(proj.sidebar_threads.iter().all(|t| t.session.id != bad));
        assert!(proj.tab_threads.iter().all(|t| t.session.id != bad));
        assert!(ui
            .bot_history_entries(&bot.id, NOW_MS)
            .iter()
            .all(|e| e.thread_id != bad));
    }

    for list in [&proj.sidebar_threads, &proj.tab_threads] {
        assert_eq!(list[0].session.id, main_id);
        assert!(list[0].is_main && !list[0].closable && list[0].display_title == "Main");
    }
    assert!(ui.close_session_by_id(&bot.id, &main_id).is_none());

    for (id, expected_dot) in [
        ("orch-wrk-run", ThreadDotKind::Running),
        ("orch-wrk-wait", ThreadDotKind::Waiting),
        ("orch-wrk-fail", ThreadDotKind::Failed),
        (normal_chat.id.as_str(), ThreadDotKind::Attention),
    ] {
        let sb = proj.sidebar_threads.iter().find(|t| t.session.id == id).expect("in sidebar");
        let tb = proj.tab_threads.iter().find(|t| t.session.id == id).expect("in tabs");
        let visible = proj
            .all_visible
            .iter()
            .find(|t| t.session.id == id)
            .expect("in all_visible");
        assert_eq!((sb.dot, tb.dot, visible.dot), (expected_dot, expected_dot, expected_dot));
        assert_eq!((&sb.display_title, &tb.display_title), (&visible.display_title, &visible.display_title));
        assert_eq!((sb.closable, tb.closable), (visible.closable, visible.closable));
    }
    // Completed task threads stay out of sidebar/tabs by default and remain in Bot history.
    assert!(proj.sidebar_threads.iter().all(|t| t.session.id != "orch-wrk-done"));
    assert!(proj.tab_threads.iter().all(|t| t.session.id != "orch-wrk-done"));
    let done = proj
        .all_visible
        .iter()
        .find(|t| t.session.id == "orch-wrk-done")
        .expect("completed task remains visible in history source");
    assert!(done.is_history);
    assert_eq!(done.dot, ThreadDotKind::Completed);
    let history = ui.bot_history_entries(&bot.id, NOW_MS);
    let done_entry = history
        .iter()
        .find(|e| e.thread_id == "orch-wrk-done")
        .expect("completed task remains in Bot history entries");
    assert!(done_entry.meta.contains("Task · completed"));
    assert!(!done_entry.archived);

    let vis = ui.right_panel_card_visibility(&bot.id, NOW_MS);
    assert_eq!((proj.working_on.active_workers.len(), vis.active_workers_count), (3, 3));
    assert_eq!((proj.working_on.open_items.len(), vis.open_items_count), (1, 1));
    assert_eq!(proj.working_on.open_items[0].id, item_free.id);

    let visible_before = proj.all_visible.len();
    sync_worker("wrk-run", "cancelled");
    ui.apply_snapshot_at(svc.snapshot(), NOW_MS + 10);
    let after = BotThreadProjection::for_bot(&ui, &bot.id, NOW_MS + 10).expect("after stop");
    assert!(after.sidebar_threads.iter().all(|t| t.session.id != "orch-wrk-run"));
    assert!(after.tab_threads.iter().all(|t| t.session.id != "orch-wrk-run"));
    assert!(after.all_visible.iter().all(|t| t.session.id != "orch-wrk-run"));
    assert!(ui
        .bot_history_entries(&bot.id, NOW_MS + 10)
        .iter()
        .all(|e| e.thread_id != "orch-wrk-run"));
    assert_eq!(after.all_visible.len(), visible_before - 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn e2e_13_bots_memory_history_undo_refreshes_host_state() {
    let mut driver = HeadlessIntegrationDriver::new("memory-undo");
    let before = "# Memory\n\nRestored by undo\n";
    let bots_dir = driver.root.join("bots_store").join("bots");
    std::fs::create_dir_all(bots_dir.join("memory-history")).expect("create history dir");
    let json = format!(
        r##"{{"last_tidy_fingerprint":"fp","snapshots":[{{"id":"mem_host1","created_at":{NOW_MS},"summary":"+1 / -1 lines","before_content":"# Memory\n\nRestored by undo\n","after_content":"# Memory\n\nTidied\n","added_lines":1,"removed_lines":1,"undone":false}}]}}"##
    );
    std::fs::write(bots_dir.join("memory-history").join("bot_alpha.json"), json).expect("write history");
    driver.bots.run_sync(&driver.bots_backend, BotsAction::Refresh, NOW_MS);
    driver.bots.run_sync(&driver.bots_backend, BotsAction::ListMemoryHistory { bot_id: "bot_alpha".into() }, NOW_MS);
    let undo = driver.bots.undo_memory_snapshot_action("mem_host1").expect("undo action");
    driver.bots.run_sync(&driver.bots_backend, undo, NOW_MS);
    assert!(driver.bots.error.is_none(), "{:?}", driver.bots.error);
    assert_eq!(std::fs::read_to_string(bots_dir.join("alpha-bot").join("MEMORY.md")).expect("read memory"), before);
    assert_eq!(driver.bots.profile.as_ref().expect("profile").files.memory, before);
    assert!(driver.bots.snapshot.memory_history["bot_alpha"][0].undone);
    let again = driver.bots.undo_memory_snapshot_action("mem_host1").expect("undo again");
    driver.bots.run_sync(&driver.bots_backend, again, NOW_MS);
    assert!(driver.bots.notice.as_deref().unwrap_or("").to_lowercase().contains("already"));
}
#[path = "bot_reset_e2e_tests.rs"]
mod bot_reset_e2e_tests;
