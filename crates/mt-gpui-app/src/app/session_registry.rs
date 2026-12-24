//! Single source of truth for Project Session projections, path normalization,
//! deduplication, and close / Terminal↔Chat transition plans.
//!
//! The unified title-bar tab strip (`app/tabs.rs`), sidebar project rows
//! (`app/sidebar.rs`), split-pane chips (`app/render.rs`), and session actions
//! (`app/sessions.rs`, `app/actions.rs`) all query this module instead of
//! filtering `workspace.state.sessions` or `ChatWorkspace::project_chat_slots()`
//! independently.

use std::collections::{HashMap, HashSet};

use mt_core::types::{ProjectRecord, Session};
use mt_gpui_chat::model::persist::PersistedChatSession;
use mt_workspace_model::layout as pane_layout;

use crate::chat::AgentKind;

use super::MainTab;

/// One projected session item shared by the title-bar strip and sidebar rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SessionEntry {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub cwd: String,
    pub is_chat: bool,
    pub has_chat_face: bool,
    pub command: Option<String>,
    pub conversation_id: Option<String>,
    /// True when backed by `workspace.state.sessions`; false when projected
    /// directly from a hydrated chat slot before the next state merge.
    pub merged: bool,
}

/// Unified close decision shared by title-bar `×`/middle-click, sidebar
/// close/middle-click, and split-pane close buttons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SessionClosePlan {
    CloseChat { session_id: String },
    AskSplitChoice { session_id: String },
    CloseTerminal { session_id: String },
    NotFound,
}

/// Unified click/activation decision shared by title-bar chips and sidebar rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SessionActivatePlan {
    HydrateAndShowChat { project_id: String, session_id: String },
    ShowTerminal { session_id: String },
    NotFound,
}

/// Unified Terminal ↔ Chat transition plan for a single session tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SurfaceSwitchPlan {
    ShowTerminal {
        session_id: String,
    },
    OpenTerminalChatFace {
        session_id: String,
        project_id: String,
    },
    DetachChatToTerminal {
        session_id: String,
        project_id: String,
        title: String,
    },
    Unavailable(&'static str),
}

/// Normalize a workspace / project path for Windows-safe comparison
/// (trim, `\` → `/`, strip trailing slashes, ASCII lowercase).
pub(crate) fn normalize_workspace_path(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

/// True when two non-empty paths identify the same workspace directory across
/// Windows case and path-separator differences.
pub(super) fn same_workspace_path(a: &str, b: &str) -> bool {
    let a = normalize_workspace_path(a);
    let b = normalize_workspace_path(b);
    !a.is_empty() && a == b
}

/// Resolve the owning project id for a session record:
/// 1. Keep `previous_project_id` if it still points to a known project.
/// 2. Match `cwd` against `projects` using `same_workspace_path`.
/// 3. Fall back to `fallback_project_id`.
pub(super) fn resolve_project_id_for_cwd(
    projects: &[ProjectRecord],
    previous_project_id: Option<&str>,
    cwd: &str,
    fallback_project_id: &str,
) -> String {
    previous_project_id
        .filter(|id| projects.iter().any(|p| p.id == *id))
        .map(str::to_string)
        .or_else(|| {
            projects
                .iter()
                .find(|p| same_workspace_path(&p.path, cwd))
                .map(|p| p.id.clone())
        })
        .unwrap_or_else(|| fallback_project_id.to_string())
}

/// Whether a persisted session record represents a standalone Chat tab.
pub(super) fn is_chat_surface(session: &Session) -> bool {
    session.surface.as_deref() == Some("chat")
}

/// Whether a terminal tab starts an agent that has a chat face (0.9.9
/// `hasChat`: pi / Claude / Codex only, never a plain shell or standalone chat).
pub(super) fn session_has_chat_face(session: &Session) -> bool {
    !is_chat_surface(session)
        && session
            .command
            .as_deref()
            .and_then(AgentKind::from_command)
            .is_some()
}

/// A chat-only project opens on its active chat when it belongs to that project,
/// otherwise the first available chat. Returns `None` when the project has a
/// terminal session or no chat sessions.
pub(super) fn preferred_chat_session<'a>(
    sessions: &'a [Session],
    project_id: &str,
    active: Option<&str>,
) -> Option<&'a Session> {
    let has_terminal = sessions
        .iter()
        .any(|s| s.project_id == project_id && !is_chat_surface(s));
    if has_terminal {
        return None;
    }
    let matches = |s: &&Session| s.project_id == project_id && is_chat_surface(s);
    active
        .and_then(|id| sessions.iter().find(|s| s.id == id && matches(s)))
        .or_else(|| sessions.iter().find(matches))
}

/// Resolve which chat session should open when restoring or entering the Chat
/// surface: explicit active chat (if valid), then first chat in the selected
/// project, then first chat anywhere in the workspace.
pub(super) fn resolve_chat_restore_target(
    sessions: &[Session],
    selected_project: Option<&str>,
    active_chat: Option<&str>,
) -> Option<String> {
    active_chat
        .filter(|id| sessions.iter().any(|s| s.id == *id && is_chat_surface(s)))
        .map(str::to_string)
        .or_else(|| {
            selected_project.and_then(|pid| {
                sessions
                    .iter()
                    .find(|s| s.project_id == pid && is_chat_surface(s))
                    .map(|s| s.id.clone())
            })
        })
        .or_else(|| {
            sessions
                .iter()
                .find(|s| is_chat_surface(s))
                .map(|s| s.id.clone())
        })
}

/// Resolve the display title for a session across title bar, sidebar, and panes.
pub(super) fn resolved_session_title(
    base_title: &str,
    is_chat: bool,
    terminal_title: Option<&str>,
    live_title: Option<&str>,
) -> String {
    if is_chat {
        return base_title.to_string();
    }
    terminal_title
        .filter(|title| !title.trim().is_empty())
        .or_else(|| live_title.filter(|title| !title.trim().is_empty()))
        .unwrap_or(base_title)
        .to_string()
}

/// Whether a projected session entry is currently highlighted as active.
pub(super) fn is_session_selected(
    entry: &SessionEntry,
    active_tab: MainTab,
    chat_surface_visible: bool,
    active_session: Option<&str>,
    active_chat_tab: Option<&str>,
    terminal_chat_face_active: bool,
) -> bool {
    if entry.is_chat {
        active_tab == MainTab::Chat
            && chat_surface_visible
            && active_chat_tab == Some(entry.id.as_str())
    } else {
        (active_tab == MainTab::Terminal && active_session == Some(entry.id.as_str()))
            || terminal_chat_face_active
    }
}

/// Whether a chip's `×` / middle-click asks first (a terminal that lives in a
/// split pane) instead of closing straight away.
pub(super) fn close_asks_for_choice(
    layout: Option<&pane_layout::PaneLayout>,
    session_id: &str,
    is_chat: bool,
) -> bool {
    !is_chat
        && pane_layout::pane_path_of(layout, session_id)
            .map(|path| !path.is_empty())
            .unwrap_or(false)
}

/// The project whose tabs the unified strip shows.
///
/// The selected project wins; otherwise the project of the active chat, then
/// of the active terminal. Without this fallback a project opened from the
/// sidebar before its layout settles rendered an empty strip.
pub(super) fn project_scope_id(
    sessions: &[Session],
    selected_project: Option<&str>,
    active_chat: Option<&str>,
    active_session: Option<&str>,
) -> Option<String> {
    if let Some(project) = selected_project {
        return Some(project.to_string());
    }
    for id in [active_chat, active_session].into_iter().flatten() {
        if let Some(session) = sessions.iter().find(|session| session.id == id) {
            return Some(session.project_id.clone());
        }
    }
    None
}

/// Pure, borrowed read-only projection over shell sessions, hydrated chat slots and layout.
pub(super) struct SessionRegistry<'a> {
    pub sessions: &'a [Session],
    pub chat_slots: &'a [(String, String)],
    pub selected_project: Option<&'a str>,
    pub active_chat: Option<&'a str>,
    pub active_session: Option<&'a str>,
    pub chat_placeholder_id: Option<&'a str>,
    pub layout: Option<&'a pane_layout::PaneLayout>,
    pub chat_surface_visible: bool,
}

impl<'a> SessionRegistry<'a> {
    /// Hidden startup placeholder, unless the Chat surface currently shows it.
    fn placeholder_is_visible(&self, session_id: &str) -> bool {
        self.chat_surface_visible && self.chat_placeholder_id == Some(session_id) && self.active_chat == Some(session_id)
    }

    /// Active project scope for the title bar; while Chat is visible its active chat wins.
    pub(super) fn scope_project_id(&self) -> Option<String> {
        let active_chat_project = self.chat_surface_visible.then(|| self.active_chat.and_then(|id| self.sessions.iter().find(|s| s.id == id)).map(|s| s.project_id.clone())).flatten();
        active_chat_project.or_else(|| project_scope_id(self.sessions, self.selected_project, self.active_chat, self.active_session))
    }

    /// Look up one session entry by id across persisted sessions and unmerged
    /// hydrated chat slots.
    pub(super) fn find_entry(&self, session_id: &str) -> Option<SessionEntry> {
        if let Some(session) = self.sessions.iter().find(|s| s.id == session_id) {
            return Some(Self::entry_from_session(session));
        }
        if self.chat_placeholder_id == Some(session_id) && !self.placeholder_is_visible(session_id) {
            return None;
        }
        let (_, title) = self.chat_slots.iter().find(|(id, _)| id == session_id)?;
        Some(SessionEntry {
            id: session_id.to_string(),
            project_id: self.scope_project_id().unwrap_or_default(),
            title: title.clone(),
            cwd: String::new(),
            is_chat: true,
            has_chat_face: false,
            command: None,
            conversation_id: None,
            merged: false,
        })
    }

    /// Single source of truth for every visible session of `project_id`.
    ///
    /// * Persisted sessions belonging to `project_id` come first (deduplicated
    ///   by id while preserving order).
    /// * Unmerged hydrated chat slots (present in `ChatWorkspace`, absent from
    ///   ALL projects in `self.sessions`, and not the untouched startup
    ///   placeholder) are appended ONLY when `project_id` is the scoped project,
    ///   so a `+`-created chat appears immediately in both title bar and sidebar
    ///   and can never leak into a sibling project's strip.
    pub(super) fn project_sessions(&self, project_id: &str) -> Vec<SessionEntry> {
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for session in self.sessions {
            if session.project_id != project_id {
                continue;
            }
            if !seen.insert(session.id.as_str()) {
                continue;
            }
            entries.push(Self::entry_from_session(session));
        }

        let is_scoped_project = self.scope_project_id().as_deref() == Some(project_id);
        if is_scoped_project {
            for (tab_id, title) in self.chat_slots {
                if self.chat_placeholder_id == Some(tab_id.as_str()) && !self.placeholder_is_visible(tab_id) { continue; }
                // Never duplicate a session already owned by this or another project.
                if self.sessions.iter().any(|s| s.id == *tab_id) {
                    continue;
                }
                if !seen.insert(tab_id.as_str()) {
                    continue;
                }
                entries.push(SessionEntry {
                    id: tab_id.clone(),
                    project_id: project_id.to_string(),
                    title: title.clone(),
                    cwd: String::new(),
                    is_chat: true,
                    has_chat_face: false,
                    command: None,
                    conversation_id: None,
                    merged: false,
                });
            }
        }
        entries
    }

    /// Chips for the unified window title-bar strip.
    pub(super) fn titlebar_entries(&self) -> Vec<SessionEntry> {
        let Some(project_id) = self.scope_project_id() else {
            return Vec::new();
        };
        self.project_sessions(&project_id)
    }

    /// Rows for one project in the sidebar (exact same projection as title bar).
    pub(super) fn sidebar_entries(&self, project_id: &str) -> Vec<SessionEntry> {
        self.project_sessions(project_id)
    }

    /// Session badge count shown on one sidebar project header.
    #[cfg(test)]
    pub(super) fn project_session_count(&self, project_id: &str) -> usize {
        self.project_sessions(project_id).len()
    }

    /// Plan what clicking a title-bar chip or sidebar row should do.
    pub(super) fn plan_activate(&self, session_id: &str) -> SessionActivatePlan {
        let Some(entry) = self.find_entry(session_id) else {
            return SessionActivatePlan::NotFound;
        };
        if entry.is_chat {
            SessionActivatePlan::HydrateAndShowChat {
                project_id: entry.project_id,
                session_id: entry.id,
            }
        } else {
            SessionActivatePlan::ShowTerminal {
                session_id: entry.id,
            }
        }
    }

    /// Plan what `×` or middle-click on a session chip/row should do.
    pub(super) fn plan_close(&self, session_id: &str) -> SessionClosePlan {
        let Some(entry) = self.find_entry(session_id) else {
            return SessionClosePlan::NotFound;
        };
        if entry.is_chat {
            SessionClosePlan::CloseChat {
                session_id: entry.id,
            }
        } else if close_asks_for_choice(self.layout, &entry.id, false) {
            SessionClosePlan::AskSplitChoice {
                session_id: entry.id,
            }
        } else {
            SessionClosePlan::CloseTerminal {
                session_id: entry.id,
            }
        }
    }

    /// Plan toggling a terminal session's per-tab Chat face.
    pub(super) fn plan_toggle_terminal_chat_face(
        &self,
        session_id: &str,
        face_active: bool,
    ) -> SurfaceSwitchPlan {
        let Some(session) = self.sessions.iter().find(|s| s.id == session_id) else {
            return SurfaceSwitchPlan::Unavailable("Terminal not found");
        };
        if !session_has_chat_face(session) {
            return SurfaceSwitchPlan::Unavailable("Chat is unavailable for this terminal");
        }
        if face_active {
            SurfaceSwitchPlan::ShowTerminal {
                session_id: session.id.clone(),
            }
        } else {
            SurfaceSwitchPlan::OpenTerminalChatFace {
                session_id: session.id.clone(),
                project_id: session.project_id.clone(),
            }
        }
    }

    /// Plan switching a Chat tab (either a terminal-follow face or a standalone
    /// chat tab) back to a Terminal tab.
    pub(super) fn plan_switch_chat_to_terminal(
        &self,
        session_id: &str,
        following_terminal: bool,
    ) -> SurfaceSwitchPlan {
        if following_terminal
            && self
                .sessions
                .iter()
                .any(|s| s.id == session_id && !is_chat_surface(s))
        {
            return SurfaceSwitchPlan::ShowTerminal {
                session_id: session_id.to_string(),
            };
        }
        let Some(session) = self
            .sessions
            .iter()
            .find(|s| s.id == session_id && is_chat_surface(s))
        else {
            return SurfaceSwitchPlan::Unavailable("Chat session not found");
        };
        SurfaceSwitchPlan::DetachChatToTerminal {
            session_id: session.id.clone(),
            project_id: session.project_id.clone(),
            title: session.title.clone(),
        }
    }

    fn entry_from_session(session: &Session) -> SessionEntry {
        SessionEntry {
            id: session.id.clone(),
            project_id: session.project_id.clone(),
            title: session.title.clone(),
            cwd: session.cwd.clone(),
            is_chat: is_chat_surface(session),
            has_chat_face: session_has_chat_face(session),
            command: session.command.clone(),
            conversation_id: session.conversation_id.clone(),
            merged: true,
        }
    }
}

/// Convenience wrapper kept for callers/tests querying one project's strip
/// without constructing `SessionRegistry`.
#[cfg(test)]
pub(super) fn project_strip_entries(
    sessions: &[Session],
    project_id: Option<&str>,
    chat_slots: &[(String, String)],
) -> Vec<SessionEntry> {
    let Some(project_id) = project_id else {
        return Vec::new();
    };
    let registry = SessionRegistry {
        sessions,
        chat_slots,
        selected_project: Some(project_id),
        active_chat: None,
        active_session: None,
        chat_placeholder_id: None,
        layout: None,
        chat_surface_visible: false,
    };
    registry.project_sessions(project_id)
}

/// Whether an exported chat record is the untouched blank placeholder created at
/// startup before the user ever interacts with Chat.
pub(super) fn is_pristine_chat_placeholder(record: &PersistedChatSession) -> bool {
    let draft_empty = record
        .chat_draft
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty();
    let drafts_empty = record
        .chat_drafts
        .as_ref()
        .map(|list| list.iter().all(|s| s.trim().is_empty()))
        .unwrap_or(true);
    record
        .conversation_id
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
        && draft_empty
        && drafts_empty
        && record.chat_delivery_ledger.is_none()
        && record.side != Some(true)
}

/// Convert one `PersistedChatSession` record into a shell `Session`.
pub(super) fn session_from_chat_record(record: PersistedChatSession, project_id: String) -> Session {
    let agent = record.agent.trim().to_string();
    Session {
        id: record.id,
        project_id,
        cwd: record.cwd,
        title: record.title,
        shell: None,
        command: (!agent.is_empty()).then_some(agent),
        conversation_id: record.conversation_id,
        handoff_doc: None,
        surface: Some("chat".to_string()),
        chat_permission: record.chat_permission,
        chat_model: record.chat_model,
        chat_draft: record.chat_draft,
        chat_drafts: record.chat_drafts,
        chat_draft_index: record.chat_draft_index,
        title_auto: record.title_auto,
        unread: None,
        chat_provider: record.chat_provider,
        chat_effort: record.chat_effort,
        chat_thinking: record.chat_thinking,
        chat_delivery_ledger: record.chat_delivery_ledger,
        side: record.side,
        side_ordinal: record.side_ordinal,
    }
}

/// Convert one shell `Session` back into a `PersistedChatSession` if it is a
/// standalone Chat session.
pub(super) fn chat_record_from_session(session: &Session) -> Option<PersistedChatSession> {
    if !is_chat_surface(session) {
        return None;
    }
    Some(PersistedChatSession {
        id: session.id.clone(),
        cwd: session.cwd.clone(),
        agent: session.command.clone().unwrap_or_default(),
        title: session.title.clone(),
        title_auto: session.title_auto,
        conversation_id: session.conversation_id.clone(),
        surface: session.surface.clone(),
        chat_model: session.chat_model.clone(),
        chat_permission: session.chat_permission.clone(),
        chat_draft: session.chat_draft.clone(),
        chat_drafts: session.chat_drafts.clone(),
        chat_draft_index: session.chat_draft_index,
        chat_provider: session.chat_provider.clone(),
        chat_effort: session.chat_effort.clone(),
        chat_thinking: session.chat_thinking.clone(),
        chat_delivery_ledger: session.chat_delivery_ledger.clone(),
        side: session.side,
        side_ordinal: session.side_ordinal,
    })
}

fn is_pristine_placeholder_session(session: &Session, placeholder_id: Option<&str>) -> bool {
    placeholder_id == Some(session.id.as_str())
        && chat_record_from_session(session)
            .is_some_and(|record| is_pristine_chat_placeholder(&record))
}

pub(super) fn drop_pristine_placeholder_sessions(
    sessions: &mut Vec<Session>,
    placeholder_id: Option<&str>,
) {
    sessions.retain(|session| !is_pristine_placeholder_session(session, placeholder_id));
}

/// Merge the chat workspace's exported records into the shell's session list.
///
/// `existing_sessions` chat rows keep their original order: rows present in
/// `records` are replaced in place, deferred rows (not yet hydrated) stay in
/// place, and hydrated rows absent from `records` (closed chats) are removed.
/// Only newly appearing records are appended in export order. The single
/// untouched startup placeholder is skipped; every other exported chat —
/// including an empty `Chat N` just created by `+` — becomes a session mapped
/// to its project through `resolve_project_id_for_cwd` and deduplicated by id.
pub(super) fn merge_chat_sessions(
    projects: &[ProjectRecord],
    existing_sessions: &[Session],
    records: Vec<PersistedChatSession>,
    fallback_project_id: &str,
    placeholder_id: &mut Option<String>,
    hydrated_ids: &mut HashSet<String>,
    mut live_unread: impl FnMut(&str) -> bool,
) -> Vec<Session> {
    let previous: HashMap<String, Session> = existing_sessions.iter().filter(|s| is_chat_surface(s)).map(|s| (s.id.clone(), s.clone())).collect();
    let mut latest: HashMap<String, Session> = HashMap::new();
    let mut record_order = Vec::new();
    for record in records {
        if placeholder_id.as_deref() == Some(record.id.as_str()) {
            if is_pristine_chat_placeholder(&record) { continue; }
            *placeholder_id = None;
        }
        if latest.contains_key(&record.id) { continue; }
        hydrated_ids.insert(record.id.clone());
        let prev = previous.get(&record.id);
        let project_id = resolve_project_id_for_cwd(projects, prev.map(|s| s.project_id.as_str()), &record.cwd, fallback_project_id);
        let mut session = session_from_chat_record(record, project_id);
        let has_live_unread = live_unread(&session.id);
        if let Some(prev) = prev {
            session.shell = prev.shell.clone();
            session.handoff_doc = prev.handoff_doc.clone();
            session.unread = if has_live_unread { Some(true) } else { prev.unread };
        } else if has_live_unread {
            session.unread = Some(true);
        }
        record_order.push(session.id.clone());
        latest.insert(session.id.clone(), session);
    }
    let (mut merged, mut emitted_ids) = (Vec::new(), HashSet::new());
    for session in existing_sessions.iter().filter(|s| is_chat_surface(s)) {
        if is_pristine_placeholder_session(session, placeholder_id.as_deref()) || !emitted_ids.insert(session.id.clone()) { continue; }
        if let Some(record) = latest.remove(&session.id) { merged.push(record); }
        else if !hydrated_ids.contains(&session.id) { merged.push(session.clone()); }
    }
    for id in record_order {
        if let Some(record) = latest.remove(&id) { merged.push(record); }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_workspace_model::layout::{PaneDir, PaneLayout};

    fn project(id: &str, path: &str) -> ProjectRecord {
        ProjectRecord {
            id: id.into(),
            name: id.into(),
            path: path.into(),
            collapsed: false,
            workspace_id: None,
        }
    }

    fn session(id: &str, project_id: &str, surface: Option<&str>, cmd: Option<&str>) -> Session {
        Session {
            id: id.into(),
            project_id: project_id.into(),
            cwd: "C:/work".into(),
            title: format!("Title {id}"),
            shell: None,
            command: cmd.map(str::to_string),
            conversation_id: None,
            handoff_doc: None,
            surface: surface.map(str::to_string),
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
        }
    }

    #[test]
    fn titlebar_and_sidebar_project_identical_entries_and_prevent_cross_project_slot_leak() {
        let sessions = vec![
            session("c1", "p1", Some("chat"), Some("pi")),
            session("c1", "p1", Some("chat"), Some("pi")), // duplicate id
            session("t1", "p1", None, Some("claude")),
            session("t2", "p2", None, None),
        ];
        // `c1` is already owned by p1, `gpui_new` is unmerged (just created via `+` on p2),
        // `gpui_placeholder` is the untouched startup placeholder.
        let chat_slots = vec![
            ("c1".into(), "Chat 1".into()),
            ("gpui_new".into(), "Chat 2".into()),
            ("gpui_new".into(), "Chat 2 dup".into()),
            ("gpui_placeholder".into(), "Chat 1".into()),
        ];
        let registry = SessionRegistry {
            sessions: &sessions,
            chat_slots: &chat_slots,
            selected_project: Some("p2"),
            active_chat: None,
            active_session: Some("t2"),
            chat_placeholder_id: Some("gpui_placeholder"),
            layout: None,
            chat_surface_visible: false,
        };

        // Active project p2 gets t2 + unmerged gpui_new, never c1 (owned by p1) or placeholder.
        let titlebar = registry.titlebar_entries();
        let sidebar_p2 = registry.sidebar_entries("p2");
        assert_eq!(titlebar, sidebar_p2);
        let p2_ids: Vec<&str> = titlebar.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(p2_ids, vec!["t2", "gpui_new"]);
        assert_eq!(registry.project_session_count("p2"), 2);

        // Non-scoped project p1 gets deduplicated [c1, t1], never p2's unmerged slot.
        let sidebar_p1 = registry.sidebar_entries("p1");
        let p1_ids: Vec<&str> = sidebar_p1.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(p1_ids, vec!["c1", "t1"]);
        assert_eq!(registry.project_session_count("p1"), 2);
    }

    #[test]
    fn windows_path_normalization_matches_case_and_separators() {
        let projects = vec![
            project("p1", "C:\\Users\\alice\\projects\\MultiTerminals\\"),
            project("p2", "c:/Users/Dev/App"),
        ];
        assert_eq!(
            resolve_project_id_for_cwd(&projects, None, "c:/users/alice/projects/multiterminals", "p2"),
            "p1"
        );
        assert_eq!(
            resolve_project_id_for_cwd(&projects, None, "C:\\USERS\\DEV\\APP\\", "p1"),
            "p2"
        );
        assert_eq!(
            resolve_project_id_for_cwd(&projects, Some("p2"), "c:/users/alice/projects/multiterminals", "p1"),
            "p2",
            "valid previous project id wins over cwd"
        );
        assert_eq!(
            resolve_project_id_for_cwd(&projects, Some("deleted"), "c:/users/alice/projects/multiterminals", "p2"),
            "p1",
            "stale previous project id falls through to cwd match"
        );
    }

    #[test]
    fn activate_close_and_surface_switch_plans_cover_merged_unmerged_and_split_tabs() {
        let sessions = vec![
            session("t_agent", "p1", None, Some("pi")),
            session("t_shell", "p1", None, None),
            session("c1", "p1", Some("chat"), Some("claude")),
        ];
        let slots = vec![("gpui_fresh".into(), "Chat 3".into())];
        let split = PaneLayout::Split {
            dir: PaneDir::Row,
            ratio: 0.5,
            a: Box::new(PaneLayout::Leaf {
                tabs: vec!["t_agent".into()],
                active: "t_agent".into(),
            }),
            b: Box::new(PaneLayout::Leaf {
                tabs: vec!["t_shell".into()],
                active: "t_shell".into(),
            }),
        };
        let registry = SessionRegistry {
            sessions: &sessions,
            chat_slots: &slots,
            selected_project: Some("p1"),
            active_chat: Some("gpui_fresh"),
            active_session: Some("t_agent"),
            chat_placeholder_id: None,
            layout: Some(&split),
            chat_surface_visible: true,
        };

        // Unmerged chat slot activates as chat and closes as chat.
        assert_eq!(
            registry.plan_activate("gpui_fresh"),
            SessionActivatePlan::HydrateAndShowChat {
                project_id: "p1".into(),
                session_id: "gpui_fresh".into(),
            }
        );
        assert_eq!(
            registry.plan_close("gpui_fresh"),
            SessionClosePlan::CloseChat {
                session_id: "gpui_fresh".into()
            }
        );
        // Split terminal asks before closing; merged chat closes directly.
        assert_eq!(
            registry.plan_close("t_agent"),
            SessionClosePlan::AskSplitChoice {
                session_id: "t_agent".into()
            }
        );
        assert_eq!(
            registry.plan_close("c1"),
            SessionClosePlan::CloseChat {
                session_id: "c1".into()
            }
        );
        assert_eq!(registry.plan_close("missing"), SessionClosePlan::NotFound);

        // Terminal <-> Chat switch plans.
        assert_eq!(
            registry.plan_toggle_terminal_chat_face("t_agent", false),
            SurfaceSwitchPlan::OpenTerminalChatFace {
                session_id: "t_agent".into(),
                project_id: "p1".into(),
            }
        );
        assert_eq!(
            registry.plan_toggle_terminal_chat_face("t_agent", true),
            SurfaceSwitchPlan::ShowTerminal {
                session_id: "t_agent".into(),
            }
        );
        assert!(matches!(
            registry.plan_toggle_terminal_chat_face("t_shell", false),
            SurfaceSwitchPlan::Unavailable(_)
        ));
        assert_eq!(
            registry.plan_switch_chat_to_terminal("t_agent", true),
            SurfaceSwitchPlan::ShowTerminal {
                session_id: "t_agent".into()
            }
        );
        assert_eq!(
            registry.plan_switch_chat_to_terminal("c1", false),
            SurfaceSwitchPlan::DetachChatToTerminal {
                session_id: "c1".into(),
                project_id: "p1".into(),
                title: "Title c1".into(),
            }
        );
    }

    fn chat_visible_registry<'a>(
        sessions: &'a [Session],
        chat_slots: &'a [(String, String)],
        selected_project: Option<&'a str>,
        active_chat: Option<&'a str>,
        active_session: Option<&'a str>,
        chat_surface_visible: bool,
    ) -> SessionRegistry<'a> {
        SessionRegistry {
            sessions,
            chat_slots,
            selected_project,
            active_chat,
            active_session,
            chat_placeholder_id: None,
            layout: None,
            chat_surface_visible,
        }
    }

    #[test]
    fn single_and_multiple_chat_tabs_render_complete_with_consistent_selection() {
        let slots = vec![
            ("c1".into(), "VS 编译失败原因".into()),
            ("c2".into(), "Latency audit".into()),
        ];
        let single = vec![session("c1", "p1", Some("chat"), Some("claude"))];
        let registry = chat_visible_registry(&single, &slots[..1], Some("p1"), Some("c1"), None, true);
        let entries = registry.titlebar_entries();
        assert_eq!(entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), vec!["c1"]);
        assert_eq!(registry.sidebar_entries("p1"), entries);
        assert!(is_session_selected(&entries[0], crate::app::MainTab::Chat, true, None, Some("c1"), false));

        let multiple = vec![
            session("c1", "p1", Some("chat"), Some("claude")),
            session("c2", "p1", Some("chat"), Some("pi")),
        ];
        let registry = chat_visible_registry(&multiple, &slots, Some("p1"), Some("c2"), None, true);
        let entries = registry.titlebar_entries();
        assert_eq!(
            entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["c1", "c2"],
            "every chat tab of the project must render"
        );
        assert_eq!(registry.sidebar_entries("p1"), entries);
        for entry in &entries {
            let selected = is_session_selected(
                entry,
                crate::app::MainTab::Chat,
                true,
                None,
                Some("c2"),
                false,
            );
            assert_eq!(selected, entry.id == "c2", "only the active chat is highlighted");
        }
    }

    #[test]
    fn sidebar_chat_click_targets_its_project_and_repairs_titlebar_scope() {
        let sessions = vec![session("c_engine", "p_engine", Some("chat"), Some("claude"))];
        let slots = vec![("c_engine".into(), "VS 编译失败原因".into())];
        // Stale selected project with no sessions, while the Chat surface shows c_engine.
        let registry = chat_visible_registry(
            &sessions,
            &slots,
            Some("p_empty"),
            Some("c_engine"),
            None,
            true,
        );
        assert_eq!(registry.scope_project_id().as_deref(), Some("p_engine"));
        let entries = registry.titlebar_entries();
        assert_eq!(entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), vec!["c_engine"]);
        assert_eq!(registry.sidebar_entries("p_engine"), entries);
        assert!(registry.sidebar_entries("p_empty").is_empty());
        assert_eq!(
            registry.plan_activate("c_engine"),
            SessionActivatePlan::HydrateAndShowChat {
                project_id: "p_engine".into(),
                session_id: "c_engine".into(),
            },
            "clicking a sidebar chat must switch the window to its owning project"
        );
    }

    #[test]
    fn mixed_terminal_and_chat_tabs_render_complete_with_per_tab_selection() {
        let sessions = vec![
            session("t_agent", "p1", None, Some("pi")),
            session("t_shell", "p1", None, None),
            session("c1", "p1", Some("chat"), Some("claude")),
            session("c2", "p1", Some("chat"), Some("pi")),
        ];
        let slots = vec![
            ("c1".into(), "Chat 1".into()),
            ("c2".into(), "Chat 2".into()),
        ];
        let mut registry = chat_visible_registry(
            &sessions,
            &slots,
            Some("p1"),
            Some("c1"),
            Some("t_agent"),
            false,
        );
        let entries = registry.titlebar_entries();
        assert_eq!(
            entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["t_agent", "t_shell", "c1", "c2"]
        );
        let selected: Vec<(&str, bool)> = entries
            .iter()
            .map(|entry| {
                (
                    entry.id.as_str(),
                    is_session_selected(
                        entry,
                        crate::app::MainTab::Terminal,
                        false,
                        Some("t_agent"),
                        Some("c1"),
                        false,
                    ),
                )
            })
            .collect();
        assert_eq!(
            selected,
            vec![("t_agent", true), ("t_shell", false), ("c1", false), ("c2", false)]
        );

        registry.chat_surface_visible = true;
        registry.active_chat = Some("c2");
        registry.selected_project = Some("p2");
        let entries = registry.titlebar_entries();
        assert_eq!(
            entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["t_agent", "t_shell", "c1", "c2"],
            "active chat project still wins over a stale selected project"
        );
        let selected: Vec<(&str, bool)> = entries
            .iter()
            .map(|entry| {
                (
                    entry.id.as_str(),
                    is_session_selected(
                        entry,
                        crate::app::MainTab::Chat,
                        true,
                        Some("t_agent"),
                        Some("c2"),
                        false,
                    ),
                )
            })
            .collect();
        assert_eq!(
            selected,
            vec![("t_agent", false), ("t_shell", false), ("c1", false), ("c2", true)]
        );

        // Terminal-follow chat face keeps its terminal chip highlighted on the Chat surface.
        registry.active_chat = Some("t_agent");
        let entries = registry.titlebar_entries();
        let selected: Vec<(&str, bool)> = entries
            .iter()
            .map(|entry| {
                (
                    entry.id.as_str(),
                    is_session_selected(
                        entry,
                        crate::app::MainTab::Chat,
                        true,
                        Some("t_agent"),
                        Some("t_agent"),
                        entry.id == "t_agent",
                    ),
                )
            })
            .collect();
        assert_eq!(
            selected,
            vec![("t_agent", true), ("t_shell", false), ("c1", false), ("c2", false)]
        );
    }

    #[test]
    fn bot_chat_does_not_leak_into_project_strip_and_return_selects_project_chat() {
        let sessions = vec![
            session("t1", "p1", None, Some("claude")),
            session("c1", "p1", Some("chat"), Some("claude")),
        ];
        let slots = vec![("c1".into(), "VS 编译失败原因".into())];
        let mut registry = chat_visible_registry(
            &sessions,
            &slots,
            Some("p1"),
            Some("bsess_bot_thread"),
            Some("t1"),
            false,
        );
        let entries = registry.titlebar_entries();
        assert_eq!(entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), vec!["t1", "c1"]);
        assert!(entries.iter().all(|entry| entry.id != "bsess_bot_thread"));

        registry.active_chat = Some("c1");
        registry.chat_surface_visible = true;
        let entries = registry.titlebar_entries();
        assert_eq!(entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), vec!["t1", "c1"]);
        assert!(is_session_selected(&entries[1], crate::app::MainTab::Chat, true, Some("t1"), Some("c1"), false));
        assert!(!is_session_selected(&entries[0], crate::app::MainTab::Chat, true, Some("t1"), Some("c1"), false));
    }

    #[test]
    fn visible_chat_placeholder_shows_chip_only_while_chat_surface_is_on_screen() {
        let sessions: Vec<Session> = Vec::new();
        let slots = vec![("gpui_1".into(), "Release readiness review".into())];
        let mut registry = chat_visible_registry(
            &sessions,
            &slots,
            Some("p_atlas"),
            Some("gpui_1"),
            None,
            true,
        );
        registry.chat_placeholder_id = Some("gpui_1");
        let entries = registry.titlebar_entries();
        assert_eq!(entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), vec!["gpui_1"]);
        assert_eq!(registry.sidebar_entries("p_atlas"), entries);
        assert!(is_session_selected(&entries[0], crate::app::MainTab::Chat, true, None, Some("gpui_1"), false));
        assert_eq!(
            registry.plan_activate("gpui_1"),
            SessionActivatePlan::HydrateAndShowChat {
                project_id: "p_atlas".into(),
                session_id: "gpui_1".into(),
            }
        );
        assert_eq!(
            registry.plan_close("gpui_1"),
            SessionClosePlan::CloseChat { session_id: "gpui_1".into() }
        );

        registry.chat_surface_visible = false;
        assert!(registry.titlebar_entries().is_empty());
        assert_eq!(registry.plan_activate("gpui_1"), SessionActivatePlan::NotFound);
    }

    fn sync_order_for_test(
        projects: &[ProjectRecord],
        existing: &mut Vec<Session>,
        records: Vec<PersistedChatSession>,
        placeholder_id: &mut Option<String>,
        hydrated_ids: &mut HashSet<String>,
    ) -> Vec<String> {
        let merged = merge_chat_sessions(projects, existing, records, "p1", placeholder_id, hydrated_ids, |_| false);
        existing.retain(|s| !is_chat_surface(s));
        existing.extend(merged);
        existing.iter().map(|s| s.id.clone()).collect()
    }

    #[test]
    fn merge_chat_sessions_keeps_order_across_hydration_new_chat_and_close() {
        let projects = vec![project("p1", "C:/work")];
        let mut existing = vec![
            session("c1", "p1", Some("chat"), Some("claude")),
            session("c2", "p1", Some("chat"), Some("claude")),
            session("c3", "p1", Some("chat"), Some("claude")),
        ];
        let mut placeholder_id: Option<String> = None;
        let mut hydrated = HashSet::new();
        let mut records = Vec::new();
        assert_eq!(
            sync_order_for_test(&projects, &mut existing, records.clone(), &mut placeholder_id, &mut hydrated),
            vec!["c1", "c2", "c3"]
        );
        for id in ["c1", "c3", "c2"] {
            let mut record = chat_record_from_session(&session(id, "p1", Some("chat"), Some("claude"))).unwrap();
            record.title = format!("Updated {id}");
            records.push(record);
            hydrated.insert(id.to_string());
            assert_eq!(
                sync_order_for_test(&projects, &mut existing, records.clone(), &mut placeholder_id, &mut hydrated),
                vec!["c1", "c2", "c3"],
                "hydrating {id} must not move its row"
            );
        }
        assert_eq!(
            existing.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(),
            vec!["Updated c1", "Updated c2", "Updated c3"],
            "hydrated rows are replaced in place with the latest record"
        );

        let mut c4 = chat_record_from_session(&session("c4", "p1", Some("chat"), Some("claude"))).unwrap();
        c4.title = "Updated c4".into();
        records.push(c4);
        hydrated.insert("c4".into());
        assert_eq!(
            sync_order_for_test(&projects, &mut existing, records.clone(), &mut placeholder_id, &mut hydrated),
            vec!["c1", "c2", "c3", "c4"],
            "a newly created chat appends at the end"
        );

        records.retain(|record| record.id != "c2");
        assert_eq!(
            sync_order_for_test(&projects, &mut existing, records.clone(), &mut placeholder_id, &mut hydrated),
            vec!["c1", "c3", "c4"],
            "closing hydrated c2 removes it without moving other rows"
        );
        assert_eq!(placeholder_id, None);
    }

    #[test]
    fn restored_live_workspace_does_not_leak_startup_placeholder() {
        let projects = vec![project("engine", "F:\\G66\\G66Engine\\NeoX\\engine")];
        let cwd = "F:\\G66\\G66Engine\\NeoX\\engine";
        let mut placeholder = session("gpui_1", "engine", Some("chat"), Some("pi"));
        placeholder.title = "Chat 1".into();
        placeholder.cwd = cwd.into();
        let mut hist = session("s_hist", "engine", Some("chat"), Some("claude"));
        hist.title = "明日之后 shader 编译日志".into();
        hist.conversation_id = Some("conv-1".into());
        let mut placeholder_id = Some("gpui_1".to_string());
        let mut hydrated = HashSet::new();
        let merged = merge_chat_sessions(
            &projects,
            &[placeholder.clone()],
            vec![
                chat_record_from_session(&placeholder).unwrap(),
                chat_record_from_session(&hist).unwrap(),
            ],
            "engine",
            &mut placeholder_id,
            &mut hydrated,
            |_| false,
        );
        assert_eq!(
            merged.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["s_hist"]
        );
        assert_eq!(placeholder_id.as_deref(), Some("gpui_1"));

        let mut empty_chat = session("gpui_2", "engine", Some("chat"), Some("pi"));
        empty_chat.title = "Chat 2".into();
        let mut sessions = vec![placeholder, empty_chat, hist];
        drop_pristine_placeholder_sessions(&mut sessions, Some("gpui_1"));
        let ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["gpui_2", "s_hist"]);

        let mut touched = session("gpui_1", "engine", Some("chat"), Some("pi"));
        touched.conversation_id = Some("real-conversation".into());
        let mut sessions = vec![touched];
        drop_pristine_placeholder_sessions(&mut sessions, Some("gpui_1"));
        assert_eq!(sessions.len(), 1, "a touched session is never dropped");
    }
}
