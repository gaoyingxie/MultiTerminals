//! Per-project pane layouts and terminal session transitions.
//!
//! Pure port of the state-shaping half of `app.ts`: reading/remembering each
//! project's arrangement (`state.layouts[projectId] = { tree, focus }`),
//! migrating the legacy single `state.layout` tree, restoring a project's panes
//! when it is selected, closing tabs with the same heir/neighbour rules, and
//! creating/splitting terminals. The GPUI shell calls these and only renders
//! the resulting `PaneLayout`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Map, Value};

use mt_core::types::{PersistedState, Session};
use mt_workspace_model::layout::{
    self, PaneLayout, PaneSide, SplitSide,
};

/// One project's remembered arrangement.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedProjectLayout {
    pub tree: PaneLayout,
    pub focus: String,
}

/// Outcome of switching the window to another project.
#[derive(Debug, Clone, PartialEq)]
pub struct SwitchOutcome {
    pub layout: Option<PaneLayout>,
    pub focus: Option<String>,
    /// Active terminal of every pane, in reading order — what the shell spawns
    /// (or re-attaches) after the switch.
    pub sessions_to_open: Vec<String>,
}

/// What the boot path restores.
#[derive(Debug, Clone, PartialEq)]
pub struct StartupOutcome {
    pub layout: Option<PaneLayout>,
    pub focus: Option<String>,
    pub sessions_to_open: Vec<String>,
}

/// A freshly created terminal tab.
#[derive(Debug, Clone, PartialEq)]
pub struct NewTerminalOutcome {
    pub session: Session,
    pub layout: Option<PaneLayout>,
    pub focus: String,
}

/// Options for creating a terminal tab.
#[derive(Debug, Clone, Default)]
pub struct NewTerminalOptions {
    /// Project the tab belongs to; `None` derives it from the target pane or the
    /// active project.
    pub project_id: Option<String>,
    /// Working directory; defaults to the project folder.
    pub cwd: Option<String>,
    /// Any tab of the pane the tab should land in (a pane's own `+`).
    pub pane_anchor: Option<String>,
    /// Allowlisted bare agent command (`claude` / `codex` / `pi`).
    pub command: Option<String>,
    /// Per-tab shell path.
    pub shell: Option<String>,
    /// Title base; defaults to the folder name.
    pub title_base: Option<String>,
    /// Deterministic id for tests.
    pub session_id: Option<String>,
    /// Handoff document the new session opens on.
    pub handoff_doc: Option<String>,
    /// Conversation id to resume when the terminal starts (chat → terminal).
    pub conversation_id: Option<String>,
}

/// Result of closing one tab.
#[derive(Debug, Clone, PartialEq)]
pub struct CloseSessionOutcome {
    pub removed: Option<Session>,
    pub layout: Option<PaneLayout>,
    pub next_focus: Option<String>,
}

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

fn base36(mut value: u128) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".to_string();
    }
    let mut out = Vec::new();
    while value > 0 {
        out.push(DIGITS[(value % 36) as usize]);
        value /= 36;
    }
    out.iter().rev().map(|b| *b as char).collect()
}

/// Mint a session id shaped like 0.9.9's `s_<random><time36>`.
pub fn new_session_id(now_nanos: u128, seq: u64) -> String {
    format!("s_{}{}", base36(now_nanos), base36(u128::from(seq)))
}

/// Mint a unique session id against the current session list.
pub fn mint_session_id(existing: &HashSet<String>) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for _ in 0..32 {
        let seq = SESSION_SEQ.fetch_add(1, Ordering::SeqCst);
        let candidate = new_session_id(now, seq);
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
    new_session_id(now, SESSION_SEQ.fetch_add(1, Ordering::SeqCst))
}

fn owner_map(state: &PersistedState) -> HashMap<String, String> {
    state
        .sessions
        .iter()
        .map(|s| (s.id.clone(), s.project_id.clone()))
        .collect()
}

/// Owners of terminal (non-chat) sessions only. Used when normalizing terminal
/// split trees so 0.9.91 layouts that mixed Chat + Terminal tabs strip chat
/// leaves gracefully instead of discarding the whole project split tree.
fn terminal_owner_map(state: &PersistedState) -> HashMap<String, String> {
    state
        .sessions
        .iter()
        .filter(|s| s.surface.as_deref() != Some("chat"))
        .map(|s| (s.id.clone(), s.project_id.clone()))
        .collect()
}

fn normalize_entry(
    entry: &Value,
    project_id: &str,
    owners: &HashMap<String, String>,
) -> Option<SavedProjectLayout> {
    let tree_value = entry.get("tree")?;
    let tree = layout::normalize(tree_value, |id| {
        owners.get(id).map(String::as_str) == Some(project_id)
    })?;
    let focus = entry
        .get("focus")
        .and_then(Value::as_str)
        .filter(|id| layout::contains_session(Some(&tree), id))
        .map(str::to_string)
        .or_else(|| layout::first_visible(Some(&tree)));
    focus.map(|focus| SavedProjectLayout { tree, focus })
}

/// Read every project's arrangement, migrating the legacy single tree.
///
/// Mirrors `readLayouts` in 0.9.9: per-project entries are normalized against
/// the sessions that own them; when none survive, the legacy `state.layout`
/// tree is projected onto every project that owns tabs in it.
pub fn read_layouts(state: &PersistedState) -> HashMap<String, SavedProjectLayout> {
    let owners = terminal_owner_map(state);
    let mut out = HashMap::new();
    for (project_id, entry) in &state.layouts {
        if let Some(saved) = normalize_entry(entry, project_id, &owners) {
            out.insert(project_id.clone(), saved);
        }
    }
    if !out.is_empty() {
        return out;
    }
    let Some(legacy_value) = &state.layout else {
        return out;
    };
    let legacy = layout::normalize(legacy_value, |id| owners.contains_key(id));
    let Some(legacy) = legacy else {
        return out;
    };
    let mut project_ids: Vec<String> = Vec::new();
    for id in layout::all_tabs(Some(&legacy)) {
        if let Some(owner) = owners.get(&id) {
            if !owner.is_empty() && !project_ids.contains(owner) {
                project_ids.push(owner.clone());
            }
        }
    }
    for project_id in project_ids {
        let mine: HashSet<String> = state
            .sessions
            .iter()
            .filter(|s| s.project_id == project_id)
            .map(|s| s.id.clone())
            .collect();
        if let Some(tree) = layout::project_layout(Some(&legacy), &mine) {
            if let Some(focus) = layout::first_visible(Some(&tree)) {
                out.insert(project_id, SavedProjectLayout { tree, focus });
            }
        }
    }
    out
}

/// Serialize a project's saved layout into the JSON shape `workspace.json` holds.
pub fn layout_value(tree: &PaneLayout, focus: Option<&str>) -> Value {
    json!({ "tree": tree, "focus": focus })
}

/// Replace `state.layouts` with the normalized/migrated map (called at boot and
/// after every structural migration so saves never resurrect stale entries).
pub fn write_layouts(state: &mut PersistedState, layouts: &HashMap<String, SavedProjectLayout>) {
    let mut map = Map::new();
    for (project_id, saved) in layouts {
        map.insert(
            project_id.clone(),
            layout_value(&saved.tree, Some(saved.focus.as_str())),
        );
    }
    state.layouts = map;
}

/// File the current tree under the active project, but only when every tab in
/// it belongs to that project (a dragged-in guest pane is a temporary overlay).
pub fn remember_active_layout(
    state: &mut PersistedState,
    layout: Option<&PaneLayout>,
    active_project_id: Option<&str>,
    active_session_id: Option<&str>,
) {
    let (Some(project_id), Some(tree)) = (active_project_id, layout) else {
        return;
    };
    let owners = owner_map(state);
    let ids = layout::all_tabs(Some(tree));
    if ids.is_empty() {
        return;
    }
    if ids
        .iter()
        .any(|id| owners.get(id).map(String::as_str) != Some(project_id))
    {
        return;
    }
    let focus = active_session_id.filter(|id| layout::contains_session(Some(tree), id));
    state.layouts.insert(
        project_id.to_string(),
        layout_value(tree, focus),
    );
}

/// The arrangement to put up for a project, rebuilt on top of its live sessions.
pub fn restore_project_layout(
    state: &PersistedState,
    project_id: &str,
    preferred: Option<&str>,
) -> (Option<PaneLayout>, Option<String>) {
    let mine: Vec<&Session> = state
        .sessions
        .iter()
        .filter(|s| s.project_id == project_id && s.surface.as_deref() != Some("chat"))
        .collect();
    if mine.is_empty() {
        return (None, None);
    }
    let know: HashSet<&str> = mine.iter().map(|s| s.id.as_str()).collect();
    let layouts = read_layouts(state);
    let saved = layouts.get(project_id);
    let stored = saved.map(|saved| saved.tree.clone());
    let remembered = saved.map(|saved| saved.focus.clone());

    let Some(mut tree) = stored else {
        let focus = preferred
            .filter(|id| know.contains(id))
            .map(str::to_string)
            .unwrap_or_else(|| mine[0].id.clone());
        let root = layout::leaf(mine.iter().map(|s| s.id.clone()), Some(&focus));
        let root = layout::activate_tab(Some(&root), &focus).unwrap_or(root);
        return (Some(root), Some(focus));
    };

    let pick = |tree: &PaneLayout, candidates: &[Option<&str>]| -> Option<String> {
        candidates.iter().flatten().find_map(|id| {
            if layout::contains_session(Some(tree), id) {
                Some((*id).to_string())
            } else {
                None
            }
        })
    };

    let first_visible = layout::first_visible(Some(&tree));
    let anchor = pick(
        &tree,
        &[preferred, remembered.as_deref(), first_visible.as_deref()],
    );
    if let Some(anchor) = anchor.as_deref() {
        for session in &mine {
            if layout::contains_session(Some(&tree), &session.id) {
                continue;
            }
            if let Some(next) = layout::add_tab(Some(&tree), Some(anchor), &session.id) {
                tree = next;
            }
        }
    }
    let first_visible = layout::first_visible(Some(&tree));
    let focus = pick(
        &tree,
        &[
            preferred,
            remembered.as_deref(),
            anchor.as_deref(),
            first_visible.as_deref(),
        ],
    );
    let tree = match focus.as_deref() {
        Some(focus) => layout::activate_tab(Some(&tree), focus).unwrap_or(tree),
        None => tree,
    };
    (Some(tree), focus)
}

/// Drop dead/foreign tabs from every saved layout, remove entries for unknown
/// projects, and reconcile the active focus/project. Returns the pruned current
/// layout (or `None` when nothing is left on screen).
pub fn prune_layouts(
    state: &mut PersistedState,
    current: Option<PaneLayout>,
) -> Option<PaneLayout> {
    let alive: HashSet<String> = state
        .sessions
        .iter()
        .filter(|s| s.surface.as_deref() != Some("chat"))
        .map(|s| s.id.clone())
        .collect();
    let terminal_owners = terminal_owner_map(state);
    let known: HashSet<String> = state.projects.iter().map(|p| p.id.clone()).collect();

    let mut next_map = Map::new();
    for (project_id, entry) in state.layouts.clone() {
        if !known.contains(&project_id) {
            continue;
        }
        if let Some(saved) = normalize_entry(&entry, &project_id, &terminal_owners) {
            next_map.insert(
                project_id,
                layout_value(&saved.tree, Some(saved.focus.as_str())),
            );
        }
    }
    state.layouts = next_map;

    let normalized = current.and_then(|tree| {
        let value = serde_json::to_value(&tree).ok()?;
        layout::normalize(&value, |id| alive.contains(id))
    });
    let Some(mut tree) = normalized else {
        state.active_session_id = None;
        return None;
    };

    let visible = layout::visible_sessions(Some(&tree));
    let all = layout::all_tabs(Some(&tree));
    match state.active_session_id.clone() {
        Some(active) if layout::contains_session(Some(&tree), &active) => {
            if !visible.contains(&active) {
                tree = layout::activate_tab(Some(&tree), &active).unwrap_or(tree);
            }
        }
        _ => {
            state.active_session_id = visible.first().or_else(|| all.first()).cloned();
        }
    }

    // The window's project follows what is actually on screen when its own tabs
    // are gone (e.g. the last tab of the host project closed while a guest pane
    // stayed up).
    if let Some(host) = state.active_project_id.clone() {
        let on_screen = layout::all_tabs(Some(&tree));
        let host_present = on_screen
            .iter()
            .any(|id| terminal_owners.get(id).map(String::as_str) == Some(host.as_str()));
        if !host_present {
            if let Some(owner) = state
                .active_session_id
                .as_deref()
                .and_then(|id| terminal_owners.get(id))
            {
                state.active_project_id = Some(owner.clone());
            }
        }
    }
    Some(tree)
}

/// Drop removed sessions from saved per-project layouts.
pub fn drop_sessions_from_layouts(state: &mut PersistedState, removed: &HashSet<String>) {
    if removed.is_empty() {
        return;
    }
    let owners = owner_map(state);
    let mut next = Map::new();
    for (project_id, entry) in state.layouts.clone() {
        let Some(tree_value) = entry.get("tree") else {
            continue;
        };
        let tree = layout::normalize(tree_value, |id| {
            !removed.contains(id) && owners.get(id).map(String::as_str) == Some(project_id.as_str())
        });
        if let Some(tree) = tree {
            let focus = entry
                .get("focus")
                .and_then(Value::as_str)
                .filter(|id| layout::contains_session(Some(&tree), id))
                .map(str::to_string)
                .or_else(|| layout::first_visible(Some(&tree)));
            next.insert(project_id, layout_value(&tree, focus.as_deref()));
        }
    }
    state.layouts = next;
}

/// Switch the window to a project: file the outgoing arrangement, restore the
/// target's own panes and focus. Returns the sessions whose PTYs must be opened.
pub fn switch_project(
    state: &mut PersistedState,
    current_layout: Option<&PaneLayout>,
    target_project_id: &str,
    preferred_session: Option<&str>,
) -> SwitchOutcome {
    let active_project = state.active_project_id.clone();
    let active_session = state.active_session_id.clone();
    remember_active_layout(
        state,
        current_layout,
        active_project.as_deref(),
        active_session.as_deref(),
    );
    state.active_project_id = Some(target_project_id.to_string());
    let has_sessions = state
        .sessions
        .iter()
        .any(|s| s.project_id == target_project_id);
    if !has_sessions {
        state.active_session_id = None;
        return SwitchOutcome {
            layout: None,
            focus: None,
            sessions_to_open: Vec::new(),
        };
    }
    let (layout, focus) = restore_project_layout(state, target_project_id, preferred_session);
    state.active_session_id = focus.clone();
    let sessions_to_open = layout
        .as_ref()
        .map(|tree| layout::visible_sessions(Some(tree)))
        .unwrap_or_default();
    SwitchOutcome {
        layout,
        focus,
        sessions_to_open,
    }
}

/// Boot-time restoration: migrate layouts, pick the owner project, restore its
/// arrangement and prune dead sessions.
pub fn startup_layout(state: &mut PersistedState) -> StartupOutcome {
    let alive: HashSet<String> = state
        .sessions
        .iter()
        .filter(|s| s.surface.as_deref() != Some("chat"))
        .map(|s| s.id.clone())
        .collect();
    let known: HashSet<String> = state.projects.iter().map(|p| p.id.clone()).collect();
    let restorable = state
        .active_session_id
        .clone()
        .filter(|id| alive.contains(id))
        .and_then(|id| state.sessions.iter().find(|s| s.id == id).cloned());

    let project_id = state
        .active_project_id
        .clone()
        .filter(|id| known.contains(id))
        .or_else(|| {
            restorable
                .as_ref()
                .map(|s| s.project_id.clone())
                .filter(|id| known.contains(id))
        })
        .or_else(|| state.projects.first().map(|p| p.id.clone()));
    state.active_project_id = project_id.clone();

    let layouts = read_layouts(state);
    write_layouts(state, &layouts);

    let preferred = restorable
        .as_ref()
        .filter(|s| Some(&s.project_id) == project_id.as_ref())
        .map(|s| s.id.clone());
    let (layout, focus) = match project_id.as_deref() {
        Some(project_id) => restore_project_layout(state, project_id, preferred.as_deref()),
        None => (None, None),
    };
    state.active_session_id = focus;
    let layout = prune_layouts(state, layout);
    let sessions_to_open = layout
        .as_ref()
        .map(|tree| layout::visible_sessions(Some(tree)))
        .unwrap_or_default();
    StartupOutcome {
        layout,
        focus: state.active_session_id.clone(),
        sessions_to_open,
    }
}

/// The directory name used as the default tab title.
pub fn dir_name(path: &str) -> String {
    let trimmed = path.trim().trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(trimmed)
        .to_string()
}

/// Give each terminal a readable, unique title within its project.
pub fn title_for(sessions: &[Session], project_id: &str, base: &str) -> String {
    let base = if base.trim().is_empty() {
        "Terminal"
    } else {
        base.trim()
    };
    let taken: HashSet<&str> = sessions
        .iter()
        .filter(|s| s.project_id == project_id)
        .map(|s| s.title.as_str())
        .collect();
    if !taken.contains(base) {
        return base.to_string();
    }
    for i in 2..100 {
        let candidate = format!("{base} {i}");
        if !taken.contains(candidate.as_str()) {
            return candidate;
        }
    }
    format!("{base} {}", SESSION_SEQ.fetch_add(1, Ordering::SeqCst))
}

fn project_for_new_terminal(
    state: &PersistedState,
    layout: Option<&PaneLayout>,
    anchor: Option<&str>,
) -> Option<String> {
    let pane_anchor = match anchor {
        Some(anchor) => Some(anchor),
        None => state
            .active_session_id
            .as_deref()
            .filter(|id| layout::contains_session(layout, id)),
    };
    if let Some(pane_anchor) = pane_anchor {
        if let Some(pane) = layout::sibling_pane(layout, pane_anchor) {
            // sibling_pane is the sibling pane, not this one; find this pane's
            // tabs via the active tab below instead.
            let _ = pane;
        }
        if let Some(owner) = state
            .sessions
            .iter()
            .find(|s| s.id == pane_anchor)
            .map(|s| s.project_id.clone())
        {
            if state.projects.iter().any(|p| p.id == owner) {
                return Some(owner);
            }
        }
    }
    state
        .active_project_id
        .clone()
        .filter(|id| state.projects.iter().any(|p| p.id == *id))
}

fn new_session_record(
    state: &PersistedState,
    project_id: &str,
    cwd: &str,
    title_base: Option<&str>,
    command: Option<&str>,
    shell: Option<&str>,
    forced_id: Option<&str>,
) -> Session {
    let existing: HashSet<String> = state.sessions.iter().map(|s| s.id.clone()).collect();
    let id = match forced_id {
        Some(id) if !id.is_empty() && !existing.contains(id) => id.to_string(),
        _ => mint_session_id(&existing),
    };
    let base = title_base
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let dir = dir_name(cwd);
            if dir.is_empty() {
                state
                    .projects
                    .iter()
                    .find(|p| p.id == project_id)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| "Terminal".to_string())
            } else {
                dir
            }
        });
    let title = title_for(&state.sessions, project_id, &base);
    let command = command
        .map(str::trim)
        .filter(|c| mt_core::agents::is_known_agent_command(c))
        .map(str::to_string);
    let shell = shell
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Session {
        id,
        project_id: project_id.to_string(),
        cwd: cwd.to_string(),
        title,
        shell,
        command,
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
    }
}

/// Create a terminal tab in the active project (or the pane's project) and put
/// it in the layout: as a new tab of `pane_anchor`'s pane or the focused pane,
/// or the whole area when nothing is arranged yet.
pub fn new_terminal(
    state: &mut PersistedState,
    layout: Option<&PaneLayout>,
    options: NewTerminalOptions,
) -> Result<NewTerminalOutcome, String> {
    let project_id = options
        .project_id
        .clone()
        .or_else(|| project_for_new_terminal(state, layout, options.pane_anchor.as_deref()))
        .ok_or_else(|| "Add a project first".to_string())?;
    let project = state
        .projects
        .iter()
        .find(|p| p.id == project_id)
        .cloned()
        .ok_or_else(|| "Project no longer exists".to_string())?;
    let cwd = options
        .cwd
        .clone()
        .filter(|c| !c.trim().is_empty())
        .unwrap_or_else(|| project.path.clone());
    let mut session = new_session_record(
        state,
        &project.id,
        &cwd,
        options.title_base.as_deref(),
        options.command.as_deref(),
        options.shell.as_deref(),
        options.session_id.as_deref(),
    );
    session.handoff_doc = options.handoff_doc.clone().filter(|doc| !doc.trim().is_empty());
    session.conversation_id = options
        .conversation_id
        .clone()
        .filter(|id| !id.trim().is_empty());
    let id = session.id.clone();
    let prev_focus = state.active_session_id.clone();
    let target = options
        .pane_anchor
        .as_deref()
        .filter(|anchor| {
            *anchor != id.as_str() && layout::contains_session(layout, anchor)
        })
        .map(str::to_string)
        .or_else(|| {
            prev_focus
                .clone()
                .filter(|focus| layout::contains_session(layout, focus))
        });
    let next_layout = layout::ensure_tab(layout, &id, target.as_deref());
    state.sessions.push(session.clone());
    state.active_session_id = Some(id.clone());
    Ok(NewTerminalOutcome {
        session,
        layout: next_layout,
        focus: id,
    })
}

/// Split the pane holding `anchor_session_id` and start a fresh terminal in the
/// new half, mirroring `splitTerminal` in 0.9.9.
pub fn split_terminal(
    state: &mut PersistedState,
    layout: Option<&PaneLayout>,
    anchor_session_id: &str,
    side: SplitSide,
) -> Result<NewTerminalOutcome, String> {
    let anchor = state
        .sessions
        .iter()
        .find(|s| s.id == anchor_session_id)
        .cloned()
        .ok_or_else(|| "Terminal no longer exists".to_string())?;
    if !layout::contains_session(layout, anchor_session_id) {
        return Err("Terminal is not on screen".to_string());
    }
    let project = state
        .projects
        .iter()
        .find(|p| p.id == anchor.project_id)
        .cloned()
        .ok_or_else(|| "Project no longer exists".to_string())?;
    let cwd = if anchor.cwd.trim().is_empty() {
        project.path.clone()
    } else {
        anchor.cwd.clone()
    };
    let session = new_session_record(
        state,
        &project.id,
        &cwd,
        None,
        None,
        None,
        None,
    );
    let id = session.id.clone();
    let next_layout = layout::split_with_tab(layout, anchor_session_id, side, &id);
    state.sessions.push(session.clone());
    state.active_session_id = Some(id.clone());
    Ok(NewTerminalOutcome {
        session,
        layout: next_layout,
        focus: id,
    })
}

/// Move a dragged tab into another pane (as a tab) or reorder it in its own bar.
pub fn drop_tab_in_pane(
    layout: Option<&PaneLayout>,
    session_id: &str,
    target_pane_anchor: &str,
    side: PaneSide,
    insertion_index: Option<usize>,
) -> Option<PaneLayout> {
    let root = layout?;
    let source_pane = layout::pane_path_of(Some(root), session_id)?;
    let target_pane = layout::pane_path_of(Some(root), target_pane_anchor)?;
    match side {
        PaneSide::Center => {
            if source_pane == target_pane {
                let index = insertion_index?;
                layout::reorder_tab(Some(root), session_id, index as isize)
            } else {
                layout::move_tab(Some(root), session_id, target_pane_anchor)
            }
        }
        other => {
            let split_side = other.split_side()?;
            // A pane holding only the dragged tab cannot split itself away.
            if source_pane == target_pane {
                let pane = layout::sibling_pane(Some(root), target_pane_anchor);
                let _ = pane;
            }
            layout::split_with_tab(Some(root), target_pane_anchor, split_side, session_id)
        }
    }
}

/// Make a session the visible tab of its pane (or add it to the focused pane).
pub fn focus_session(
    state: &mut PersistedState,
    layout: Option<&PaneLayout>,
    session_id: &str,
    pane_anchor: Option<&str>,
) -> Option<PaneLayout> {
    if !state.sessions.iter().any(|s| s.id == session_id) {
        return layout.cloned();
    }
    let prev_focus = state.active_session_id.clone();
    let target = pane_anchor
        .filter(|anchor| {
            *anchor != session_id && layout::contains_session(layout, anchor)
        })
        .map(str::to_string)
        .or(prev_focus.filter(|focus| layout::contains_session(layout, focus)));
    let next = layout::ensure_tab(layout, session_id, target.as_deref());
    state.active_session_id = Some(session_id.to_string());
    next
}

/// Close one terminal tab: take it out of the layout first, terminate the
/// session record, hand focus to the inherited/neighbouring tab, and prune.
pub fn close_session(
    state: &mut PersistedState,
    layout: Option<PaneLayout>,
    session_id: &str,
) -> CloseSessionOutcome {
    let Some(session) = state
        .sessions
        .iter()
        .find(|s| s.id == session_id)
        .cloned()
    else {
        return CloseSessionOutcome {
            removed: None,
            layout,
            next_focus: state.active_session_id.clone(),
        };
    };
    let was_focused = state.active_session_id.as_deref() == Some(session_id);
    let close = layout::close_tab(layout.as_ref(), session_id);
    let mut next_layout = close.root;
    let heir = close.heir;

    let siblings: Vec<String> = state
        .sessions
        .iter()
        .filter(|s| s.project_id == session.project_id)
        .map(|s| s.id.clone())
        .collect();
    let index = siblings.iter().position(|id| id == session_id);

    state.sessions.retain(|s| s.id != session_id);

    if was_focused {
        let remaining: Vec<String> = siblings
            .into_iter()
            .filter(|id| id != session_id)
            .collect();
        let neighbour = if remaining.is_empty() {
            None
        } else {
            let at = index.unwrap_or(0).min(remaining.len() - 1);
            remaining.get(at).cloned()
        };
        let next = heir
            .filter(|id| state.sessions.iter().any(|s| &s.id == id))
            .or(neighbour);
        match next {
            Some(next) => {
                state.active_session_id = Some(next.clone());
                if next_layout.is_some() {
                    next_layout = layout::ensure_tab(next_layout.as_ref(), &next, None);
                } else {
                    next_layout = Some(layout::leaf([next.as_str()], Some(next.as_str())));
                }
            }
            None => state.active_session_id = None,
        }
    }

    let final_layout = prune_layouts(state, next_layout);
    CloseSessionOutcome {
        removed: Some(session),
        layout: final_layout,
        next_focus: state.active_session_id.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::types::{ProjectRecord, WorkspaceRecord};
    use mt_workspace_model::layout::{PaneDir, SplitSide};
    use serde_json::json;

    fn project(id: &str, path: &str) -> ProjectRecord {
        ProjectRecord {
            id: id.to_string(),
            name: id.to_string(),
            path: path.to_string(),
            collapsed: false,
            workspace_id: Some("w_default".to_string()),
        }
    }

    fn session(id: &str, project_id: &str) -> Session {
        Session {
            id: id.to_string(),
            project_id: project_id.to_string(),
            cwd: "C:\\work".to_string(),
            title: id.to_string(),
            shell: None,
            command: None,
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
        }
    }

    fn base_state() -> PersistedState {
        PersistedState {
            workspaces: vec![WorkspaceRecord {
                id: "w_default".into(),
                name: "default".into(),
                collapsed: false,
            }],
            projects: vec![project("p_a", "C:\\a"), project("p_b", "C:\\b")],
            sessions: vec![
                session("s_a1", "p_a"),
                session("s_a2", "p_a"),
                session("s_b1", "p_b"),
            ],
            active_project_id: Some("p_a".into()),
            ..PersistedState::default()
        }
    }

    fn leaf(tabs: &[&str], active: &str) -> PaneLayout {
        layout::leaf(tabs.iter().map(|t| t.to_string()), Some(active))
    }

    #[test]
    fn new_session_ids_are_unique_and_prefixed() {
        let a = new_session_id(123456, 1);
        let b = new_session_id(123456, 2);
        assert!(a.starts_with("s_"));
        assert_ne!(a, b);
        let mut existing = HashSet::new();
        existing.insert(a.clone());
        let minted = mint_session_id(&existing);
        assert!(minted.starts_with("s_"));
        assert_ne!(minted, a);
    }

    #[test]
    fn read_layouts_migrates_the_legacy_single_tree() {
        let mut state = base_state();
        state.layouts.clear();
        state.layout = Some(json!({
            "kind": "split", "dir": "row", "ratio": 0.5,
            "a": {"kind": "leaf", "tabs": ["s_a1", "s_b1"], "active": "s_a1"},
            "b": {"kind": "leaf", "tabs": ["s_a2"], "active": "s_a2"}
        }));
        let layouts = read_layouts(&state);
        assert_eq!(layouts.len(), 2);
        let a = layouts.get("p_a").unwrap();
        assert_eq!(layout::all_tabs(Some(&a.tree)).len(), 2);
        assert!(!layout::contains_session(Some(&a.tree), "s_b1"));
        let b = layouts.get("p_b").unwrap();
        assert_eq!(layout::all_tabs(Some(&b.tree)), vec!["s_b1"]);
    }

    #[test]
    fn read_layouts_prefers_per_project_entries_and_drops_dead_tabs() {
        let mut state = base_state();
        state.layouts.insert(
            "p_a".into(),
            json!({"tree": {"kind": "leaf", "tabs": ["s_a1", "s_b1", "s_dead"], "active": "s_b1"}, "focus": "s_b1"}),
        );
        let layouts = read_layouts(&state);
        let a = layouts.get("p_a").unwrap();
        assert_eq!(layout::all_tabs(Some(&a.tree)), vec!["s_a1"]);
        assert_eq!(a.focus, "s_a1");
        assert!(!layouts.contains_key("p_b"));
    }

    #[test]
    fn read_layouts_handles_legacy_leaf_session_id_shape() {
        let mut state = base_state();
        state.layouts.insert(
            "p_a".into(),
            json!({"tree": {"kind": "leaf", "sessionId": "s_a2"}, "focus": "s_a2"}),
        );
        let layouts = read_layouts(&state);
        let a = layouts.get("p_a").unwrap();
        assert_eq!(layout::all_tabs(Some(&a.tree)), vec!["s_a2"]);
    }

    #[test]
    fn remember_active_layout_ignores_guest_panes_and_empty_trees() {
        let mut state = base_state();
        let guest = leaf(&["s_a1", "s_b1"], "s_a1");
        remember_active_layout(
            &mut state,
            Some(&guest),
            Some("p_a"),
            Some("s_a1"),
        );
        assert!(!state.layouts.contains_key("p_a"));

        let clean = leaf(&["s_a1", "s_a2"], "s_a2");
        remember_active_layout(&mut state, Some(&clean), Some("p_a"), Some("s_a2"));
        let saved = state.layouts.get("p_a").unwrap();
        assert_eq!(saved["focus"], "s_a2");
        assert_eq!(saved["tree"]["kind"], "leaf");

        let empty = PaneLayout::Leaf {
            tabs: Vec::new(),
            active: String::new(),
        };
        remember_active_layout(&mut state, Some(&empty), Some("p_a"), None);
        // The previous valid arrangement is still stored.
        assert_eq!(state.layouts["p_a"]["focus"], "s_a2");
    }

    #[test]
    fn restore_project_layout_rebuilds_from_saved_tree_and_appends_unknowns() {
        let mut state = base_state();
        let split = layout::split_with_tab(
            Some(&leaf(&["s_a1"], "s_a1")),
            "s_a1",
            SplitSide::Right,
            "s_a2",
        )
        .unwrap();
        state
            .layouts
            .insert("p_a".into(), layout_value(&split, Some("s_a2")));
        // A live session added outside the saved memory must be appended.
        state.sessions.push(session("s_a3", "p_a"));
        let (tree, focus) = restore_project_layout(&state, "p_a", None);
        let tree = tree.unwrap();
        assert!(tree.is_split());
        assert_eq!(layout::all_tabs(Some(&tree)).len(), 3);
        assert!(layout::contains_session(Some(&tree), "s_a3"));
        assert_eq!(focus.as_deref(), Some("s_a2"));
    }

    #[test]
    fn restore_project_layout_without_memory_puts_every_session_in_one_pane() {
        let state = base_state();
        let (tree, focus) = restore_project_layout(&state, "p_a", Some("s_a2"));
        let tree = tree.unwrap();
        assert_eq!(tree, leaf(&["s_a1", "s_a2"], "s_a2"));
        assert_eq!(focus.as_deref(), Some("s_a2"));
        let (none, focus) = restore_project_layout(&state, "p_missing", None);
        assert!(none.is_none());
        assert!(focus.is_none());
    }

    #[test]
    fn restore_project_layout_preferred_falls_back_when_unknown() {
        let state = base_state();
        let (_, focus) = restore_project_layout(&state, "p_a", Some("s_gone"));
        assert_eq!(focus.as_deref(), Some("s_a1"));
    }

    #[test]
    fn switch_project_remembers_outgoing_layout_and_restores_target() {
        let mut state = base_state();
        let current = leaf(&["s_a1", "s_a2"], "s_a2");
        let out = switch_project(&mut state, Some(&current), "p_b", None);
        assert_eq!(out.layout, Some(leaf(&["s_b1"], "s_b1")));
        assert_eq!(out.focus.as_deref(), Some("s_b1"));
        assert_eq!(out.sessions_to_open, vec!["s_b1"]);
        assert_eq!(state.active_project_id.as_deref(), Some("p_b"));
        assert!(state.layouts.contains_key("p_a"));

        // Switching to a project with no terminals clears the layout.
        state.projects.push(project("p_empty", "C:\\empty"));
        let out = switch_project(&mut state, out.layout.as_ref(), "p_empty", None);
        assert!(out.layout.is_none());
        assert!(out.focus.is_none());
        assert_eq!(state.active_project_id.as_deref(), Some("p_empty"));
        assert_eq!(state.active_session_id, None);
    }

    #[test]
    fn switch_project_prefers_the_requested_session() {
        let mut state = base_state();
        state
            .layouts
            .insert("p_a".into(), layout_value(&leaf(&["s_a1", "s_a2"], "s_a1"), Some("s_a1")));
        let out = switch_project(&mut state, None, "p_a", Some("s_a2"));
        assert_eq!(out.focus.as_deref(), Some("s_a2"));
        assert_eq!(layout::visible_sessions(out.layout.as_ref()), vec!["s_a2"]);
    }

    #[test]
    fn startup_layout_prefers_active_project_then_session_owner_then_first() {
        let mut state = base_state();
        state.active_project_id = Some("p_gone".into());
        state.active_session_id = Some("s_b1".into());
        let out = startup_layout(&mut state);
        assert_eq!(state.active_project_id.as_deref(), Some("p_b"));
        assert_eq!(out.focus.as_deref(), Some("s_b1"));
        assert_eq!(out.sessions_to_open, vec!["s_b1"]);

        let mut state = base_state();
        state.active_project_id = Some("p_gone".into());
        state.active_session_id = Some("s_dead".into());
        let out = startup_layout(&mut state);
        assert_eq!(state.active_project_id.as_deref(), Some("p_a"));
        assert_eq!(out.focus.as_deref(), Some("s_a1"));
        assert_eq!(out.sessions_to_open, vec!["s_a1"]);
    }

    #[test]
    fn startup_layout_migrates_legacy_layout_into_state_layouts() {
        let mut state = base_state();
        state.layout = Some(json!({
            "kind": "leaf", "tabs": ["s_a1", "s_a2"], "active": "s_a1"
        }));
        let out = startup_layout(&mut state);
        assert_eq!(out.focus.as_deref(), Some("s_a1"));
        assert!(state.layouts.contains_key("p_a"));
        assert_eq!(
            state.layouts["p_a"]["tree"]["kind"],
            "leaf"
        );
    }

    #[test]
    fn prune_layouts_drops_dead_tabs_and_fixes_active_focus() {
        let mut state = base_state();
        state.active_session_id = Some("s_a2".into());
        let tree = leaf(&["s_a1", "s_a2", "s_dead"], "s_a1");
        let pruned = prune_layouts(&mut state, Some(tree)).unwrap();
        assert_eq!(layout::all_tabs(Some(&pruned)), vec!["s_a1", "s_a2"]);
        // Active tab is still in the pane but not visible: it is re-activated.
        assert_eq!(layout::visible_sessions(Some(&pruned)), vec!["s_a2"]);
    }

    #[test]
    fn prune_layouts_clears_focus_when_nothing_is_left() {
        let mut state = base_state();
        state.active_session_id = Some("s_a1".into());
        let only_dead = leaf(&["s_dead"], "s_dead");
        assert!(prune_layouts(&mut state, Some(only_dead)).is_none());
        assert_eq!(state.active_session_id, None);
    }

    #[test]
    fn prune_layouts_follows_on_screen_owner_when_host_project_is_gone() {
        let mut state = base_state();
        state.active_project_id = Some("p_a".into());
        state.active_session_id = Some("s_b1".into());
        let guest = leaf(&["s_b1"], "s_b1");
        let pruned = prune_layouts(&mut state, Some(guest)).unwrap();
        assert_eq!(layout::all_tabs(Some(&pruned)), vec!["s_b1"]);
        assert_eq!(state.active_project_id.as_deref(), Some("p_b"));
    }

    #[test]
    fn prune_layouts_removes_unknown_projects_from_layouts_map() {
        let mut state = base_state();
        state
            .layouts
            .insert("p_ghost".into(), layout_value(&leaf(&["s_a1"], "s_a1"), Some("s_a1")));
        state.project_only_for_test();
        let _ = prune_layouts(&mut state, None);
        assert!(!state.layouts.contains_key("p_ghost"));
    }

    #[test]
    fn drop_sessions_from_layouts_cleans_other_projects() {
        let mut state = base_state();
        state
            .layouts
            .insert("p_a".into(), layout_value(&leaf(&["s_a1", "s_a2"], "s_a1"), Some("s_a1")));
        let mut removed = HashSet::new();
        removed.insert("s_a2".to_string());
        drop_sessions_from_layouts(&mut state, &removed);
        let tree = layout::normalize(&state.layouts["p_a"]["tree"], |_| true).unwrap();
        assert_eq!(layout::all_tabs(Some(&tree)), vec!["s_a1"]);
        assert_eq!(state.layouts["p_a"]["focus"], "s_a1");
    }

    #[test]
    fn new_terminal_creates_a_session_and_layout_tab() {
        let mut state = base_state();
        state.active_session_id = Some("s_a1".into());
        let current = leaf(&["s_a1"], "s_a1");
        let out = new_terminal(
            &mut state,
            Some(&current),
            NewTerminalOptions {
                session_id: Some("s_new".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.session.id, "s_new");
        assert_eq!(out.session.project_id, "p_a");
        assert_eq!(out.session.title, "a");
        assert_eq!(out.focus, "s_new");
        assert_eq!(state.active_session_id.as_deref(), Some("s_new"));
        assert_eq!(state.sessions.len(), 4);
        let tree = out.layout.unwrap();
        assert_eq!(layout::all_tabs(Some(&tree)), vec!["s_a1", "s_new"]);
        assert_eq!(layout::visible_sessions(Some(&tree)), vec!["s_new"]);
    }

    #[test]
    fn new_terminal_without_projects_is_an_error() {
        let mut state = PersistedState::default();
        state.projects.clear();
        let err = new_terminal(&mut state, None, NewTerminalOptions::default()).unwrap_err();
        assert!(err.contains("Add a project"));
    }

    #[test]
    fn new_terminal_lands_in_the_requested_pane_even_when_another_is_focused() {
        let mut state = base_state();
        // Two panes: left holds s_a1, right holds s_a2; focus is in left.
        let tree = layout::split_with_tab(
            Some(&leaf(&["s_a1"], "s_a1")),
            "s_a1",
            SplitSide::Right,
            "s_a2",
        )
        .unwrap();
        state.active_session_id = Some("s_a1".into());
        let out = new_terminal(
            &mut state,
            Some(&tree),
            NewTerminalOptions {
                pane_anchor: Some("s_a2".into()),
                session_id: Some("s_right".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let tree = out.layout.unwrap();
        assert_eq!(
            layout::pane_path_of(Some(&tree), "s_right"),
            layout::pane_path_of(Some(&tree), "s_a2")
        );
        assert_eq!(state.active_session_id.as_deref(), Some("s_right"));
        // Window project stays the host project.
        assert_eq!(state.active_project_id.as_deref(), Some("p_a"));
    }

    #[test]
    fn new_terminal_filters_unknown_agent_commands_and_keeps_allowlisted() {
        let mut state = base_state();
        let out = new_terminal(
            &mut state,
            None,
            NewTerminalOptions {
                command: Some("rm -rf /".into()),
                session_id: Some("s_bad".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(out.session.command.is_none());

        let out = new_terminal(
            &mut state,
            None,
            NewTerminalOptions {
                command: Some("claude".into()),
                title_base: Some("Claude".into()),
                session_id: Some("s_ok".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.session.command.as_deref(), Some("claude"));
        assert_eq!(out.session.title, "Claude");
    }

    #[test]
    fn new_terminal_carries_conversation_id_for_chat_handoff() {
        let mut state = base_state();
        let out = new_terminal(
            &mut state,
            None,
            NewTerminalOptions {
                command: Some("claude".into()),
                conversation_id: Some("11111111-1111-4111-8111-111111111111".into()),
                session_id: Some("s_resume".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            out.session.conversation_id.as_deref(),
            Some("11111111-1111-4111-8111-111111111111")
        );
        assert_eq!(out.session.command.as_deref(), Some("claude"));
    }

    #[test]
    fn new_terminal_for_guest_pane_takes_the_panes_project() {
        let mut state = base_state();
        state.active_project_id = Some("p_a".into());
        let guest_tree = leaf(&["s_b1"], "s_b1");
        let out = new_terminal(
            &mut state,
            Some(&guest_tree),
            NewTerminalOptions {
                pane_anchor: Some("s_b1".into()),
                session_id: Some("s_b2".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.session.project_id, "p_b");
        assert_eq!(state.active_project_id.as_deref(), Some("p_a"));
    }

    #[test]
    fn split_terminal_puts_new_session_in_the_new_half() {
        let mut state = base_state();
        let initial = leaf(&["s_a1"], "s_a1");
        state.active_session_id = Some("s_a1".into());
        let out = split_terminal(&mut state, Some(&initial), "s_a1", SplitSide::Right).unwrap();
        let tree = out.layout.unwrap();
        match &tree {
            PaneLayout::Split { dir, ratio, a, b } => {
                assert_eq!(*dir, PaneDir::Row);
                assert_eq!(*ratio, 0.5);
                assert_eq!(layout::all_tabs(Some(a)), vec!["s_a1"]);
                assert_eq!(layout::all_tabs(Some(b)), vec![out.session.id.as_str()]);
            }
            _ => panic!("expected split"),
        }
        assert_eq!(state.active_session_id.as_deref(), Some(out.session.id.as_str()));
        assert_eq!(out.session.project_id, "p_a");
    }

    #[test]
    fn split_down_makes_a_column_split() {
        let mut state = base_state();
        let initial = leaf(&["s_a1"], "s_a1");
        let out = split_terminal(&mut state, Some(&initial), "s_a1", SplitSide::Bottom).unwrap();
        match out.layout.unwrap() {
            PaneLayout::Split { dir, .. } => assert_eq!(dir, PaneDir::Col),
            _ => panic!("expected split"),
        }
    }

    #[test]
    fn split_terminal_rejects_missing_or_offscreen_anchor() {
        let mut state = base_state();
        assert!(split_terminal(&mut state, None, "s_a1", SplitSide::Right).is_err());
        let other_project = leaf(&["s_b1"], "s_b1");
        assert!(split_terminal(&mut state, Some(&other_project), "s_a1", SplitSide::Right).is_err());
        assert!(split_terminal(&mut state, Some(&other_project), "s_gone", SplitSide::Right).is_err());
    }

    #[test]
    fn close_last_tab_of_a_split_returns_to_one_pane_and_kills_session() {
        let mut state = base_state();
        let split = layout::split_with_tab(
            Some(&leaf(&["s_a1"], "s_a1")),
            "s_a1",
            SplitSide::Right,
            "s_a2",
        )
        .unwrap();
        state.active_session_id = Some("s_a2".into());
        let out = close_session(&mut state, Some(split), "s_a2");
        assert_eq!(out.removed.as_ref().unwrap().id, "s_a2");
        assert_eq!(out.layout, Some(leaf(&["s_a1"], "s_a1")));
        assert_eq!(out.next_focus.as_deref(), Some("s_a1"));
        assert_eq!(state.active_session_id.as_deref(), Some("s_a1"));
        assert_eq!(state.sessions.len(), 2);
    }

    #[test]
    fn close_tab_hands_focus_to_the_heir_in_the_same_pane() {
        let mut state = base_state();
        let pane = leaf(&["s_a1", "s_a2"], "s_a2");
        state.active_session_id = Some("s_a2".into());
        let out = close_session(&mut state, Some(pane), "s_a2");
        assert_eq!(out.layout, Some(leaf(&["s_a1"], "s_a1")));
        assert_eq!(out.next_focus.as_deref(), Some("s_a1"));
    }

    #[test]
    fn close_background_tab_keeps_the_current_focus() {
        let mut state = base_state();
        let pane = leaf(&["s_a1", "s_a2"], "s_a1");
        state.active_session_id = Some("s_a1".into());
        let out = close_session(&mut state, Some(pane), "s_a2");
        assert_eq!(out.layout, Some(leaf(&["s_a1"], "s_a1")));
        assert_eq!(out.next_focus.as_deref(), Some("s_a1"));
    }

    #[test]
    fn close_the_only_tab_clears_layout_and_focus() {
        let mut state = base_state();
        state.sessions.retain(|s| s.id != "s_a2");
        let pane = leaf(&["s_a1"], "s_a1");
        state.active_session_id = Some("s_a1".into());
        let out = close_session(&mut state, Some(pane), "s_a1");
        assert!(out.layout.is_none());
        assert_eq!(out.next_focus, None);
        assert_eq!(state.active_session_id, None);
    }

    #[test]
    fn closing_a_missing_session_is_a_noop() {
        let mut state = base_state();
        let pane = leaf(&["s_a1"], "s_a1");
        let out = close_session(&mut state, Some(pane.clone()), "s_gone");
        assert!(out.removed.is_none());
        assert_eq!(out.layout, Some(pane));
    }

    #[test]
    fn closing_a_tab_of_another_project_cleans_its_saved_layout() {
        let mut state = base_state();
        let pane = leaf(&["s_a1"], "s_a1");
        state.active_session_id = Some("s_a1".into());
        state.layouts.insert(
            "p_b".into(),
            layout_value(&leaf(&["s_b1"], "s_b1"), Some("s_b1")),
        );
        let out = close_session(&mut state, Some(pane), "s_b1");
        assert_eq!(out.layout, Some(leaf(&["s_a1"], "s_a1")));
        assert!(!state.layouts.contains_key("p_b"));
    }

    #[test]
    fn focus_session_activates_or_adds_tab() {
        let mut state = base_state();
        let pane = leaf(&["s_a1", "s_a2"], "s_a1");
        let next = focus_session(&mut state, Some(&pane), "s_a2", None).unwrap();
        assert_eq!(layout::visible_sessions(Some(&next)), vec!["s_a2"]);
        assert_eq!(state.active_session_id.as_deref(), Some("s_a2"));

        let next = focus_session(&mut state, Some(&pane), "s_b1", Some("s_a2")).unwrap();
        assert!(layout::contains_session(Some(&next), "s_b1"));
        assert_eq!(
            layout::pane_path_of(Some(&next), "s_b1"),
            layout::pane_path_of(Some(&next), "s_a2")
        );
    }

    #[test]
    fn focus_session_ignores_unknown_session() {
        let mut state = base_state();
        state.active_session_id = Some("s_a1".into());
        let pane = leaf(&["s_a1"], "s_a1");
        let next = focus_session(&mut state, Some(&pane), "s_gone", None).unwrap();
        assert_eq!(next, pane);
        assert_eq!(state.active_session_id.as_deref(), Some("s_a1"));
    }

    #[test]
    fn drop_tab_reorders_within_a_pane() {
        let tree = leaf(&["s_a1", "s_a2", "s_a3"], "s_a1");
        let next = drop_tab_in_pane(Some(&tree), "s_a3", "s_a1", PaneSide::Center, Some(0)).unwrap();
        assert_eq!(layout::all_tabs(Some(&next)), vec!["s_a3", "s_a1", "s_a2"]);
    }

    #[test]
    fn drop_tab_moves_across_panes() {
        let tree = layout::split_with_tab(
            Some(&leaf(&["s_a1", "s_a2"], "s_a1")),
            "s_a1",
            SplitSide::Right,
            "s_a9",
        )
        .unwrap();
        // Move s_a2 into the right pane (anchored by its active tab s_a9).
        let next = drop_tab_in_pane(Some(&tree), "s_a2", "s_a9", PaneSide::Center, None).unwrap();
        assert_eq!(
            layout::pane_path_of(Some(&next), "s_a2"),
            layout::pane_path_of(Some(&next), "s_a9")
        );
        assert!(!layout::contains_session(
            Some(&tree),
            "s_a2"
        ) || layout::all_tabs(Some(&next)).contains(&"s_a2".to_string()));
    }

    #[test]
    fn drop_tab_on_edge_splits_the_target_pane() {
        let mut tree = leaf(&["s_a1", "s_a2"], "s_a1");
        tree = layout::split_with_tab(Some(&tree), "s_a1", SplitSide::Right, "s_a3").unwrap();
        let next = drop_tab_in_pane(Some(&tree), "s_a2", "s_a3", PaneSide::Bottom, None).unwrap();
        let pane_after = layout::pane_path_of(Some(&next), "s_a2").unwrap();
        let target_pane = layout::pane_path_of(Some(&next), "s_a3").unwrap();
        assert_ne!(pane_after, target_pane);
    }

    #[test]
    fn dir_name_and_unique_titles() {
        assert_eq!(dir_name("C:\\work\\app\\"), "app");
        assert_eq!(dir_name("G:/repo/sub"), "sub");
        let mut state = base_state();
        let first = title_for(&state.sessions, "p_a", "work");
        assert_eq!(first, "work");
        state.sessions[0].title = "work".into();
        let second = title_for(&state.sessions, "p_a", "work");
        assert_eq!(second, "work 2");
        state.sessions[1].title = "work 2".into();
        assert_eq!(title_for(&state.sessions, "p_a", "work"), "work 3");
    }

    #[test]
    fn startup_layout_preserves_terminal_splits_when_legacy_layout_also_contained_chat() {
        // P0-3 regression: 0.9.91 layouts mixed Chat and Terminal leaves in the
        // same split tree. Stripping chat leaves must keep the terminal split
        // tree and ratios intact instead of discarding the whole project layout.
        let mut state = base_state();
        let mut chat = state.sessions[0].clone();
        chat.id = "s_chat".into();
        chat.surface = Some("chat".into());
        chat.command = Some("claude".into());
        state.sessions.push(chat);

        let mixed = serde_json::json!({
            "tree": {
                "kind": "split",
                "dir": "row",
                "ratio": 0.35,
                "a": { "kind": "leaf", "tabs": ["s_a1", "s_chat"], "active": "s_a1" },
                "b": { "kind": "leaf", "tabs": ["s_a2"], "active": "s_a2" }
            },
            "focus": "s_a1"
        });
        state.layouts.insert("p_a".into(), mixed);
        state.active_project_id = Some("p_a".into());
        state.active_session_id = Some("s_a1".into());

        let outcome = startup_layout(&mut state);
        let tree = outcome.layout.expect("terminal split tree must survive");
        match &tree {
            PaneLayout::Split { ratio, .. } => {
                assert!((ratio - 0.35).abs() < 1e-6, "split ratio preserved: {ratio}");
            }
            other => panic!("expected split layout to survive, got {other:?}"),
        }
        let tabs = layout::all_tabs(Some(&tree));
        assert!(tabs.contains(&"s_a1".to_string()));
        assert!(tabs.contains(&"s_a2".to_string()));
        assert!(!tabs.contains(&"s_chat".to_string()));
        // Chat session record remains persisted in state.sessions.
        assert!(state.sessions.iter().any(|s| s.id == "s_chat"));
    }

    #[test]
    fn split_terminal_inherits_source_worktree_cwd() {
        // P1-12 regression: split_terminal must keep anchor.cwd (e.g. git worktree)
        // instead of resetting back to project.path.
        let mut state = base_state();
        state.sessions[0].cwd = "C:\\work\\a\\.worktrees\\feat".into();
        let tree = leaf(&["s_a1"], "s_a1");
        let outcome = split_terminal(&mut state, Some(&tree), "s_a1", SplitSide::Right)
            .expect("split succeeds");
        assert_eq!(outcome.session.cwd, "C:\\work\\a\\.worktrees\\feat");
    }

    // Small helper to keep the test above readable; tests live here so the
    // state type stays a plain mt-core struct.
    trait ProjectOnlyForTest {
        fn project_only_for_test(&mut self);
    }
    impl ProjectOnlyForTest for PersistedState {
        fn project_only_for_test(&mut self) {}
    }
}
