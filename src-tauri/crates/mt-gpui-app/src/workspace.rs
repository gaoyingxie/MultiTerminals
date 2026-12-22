//! Reading `workspace.json`, shaping it for the sidebar, and the pure CRUD
//! transitions the sidebar performs.
//!
//! Loading goes through `mt_core::state_file::load_state_from`, which already
//! handles a missing file, a BOM, per-field validation, legacy files without
//! workspaces, and moves a corrupt file aside instead of letting the next save
//! overwrite it. Grouping is the same pure rule the TypeScript sidebar used:
//! `mt_workspace_model::workspaces::group_projects` stamps orphans into the
//! first workspace and keeps projects ordered by workspace.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use mt_core::state_file::load_state_from;
use mt_core::types::{
    PersistedState, ProjectRecord, Session, WorkspaceRecord as CoreWorkspace,
};
use mt_workspace_model::workspaces::{
    group_projects, move_project_to, next_workspace_name, remove_workspace_from,
    ProjectRecord as ModelProject, WorkspaceRecord as ModelWorkspace,
};

use crate::git_meta::{cwd_for_project_path, project_meta_line, GitMeta};

/// Result of one read of `workspace.json`.
#[derive(Debug, Clone)]
pub struct LoadedWorkspace {
    pub path: PathBuf,
    pub state: PersistedState,
    /// Why the file could not be used, or `None` when it was read fine.
    pub problem: Option<String>,
    /// Where a corrupt file was moved to, if it existed.
    pub kept_as: Option<PathBuf>,
}

/// Read `path` through `mt-core`, never writing the file.
pub fn load_workspace(path: &Path) -> LoadedWorkspace {
    let outcome = load_state_from(path);
    LoadedWorkspace {
        path: path.to_path_buf(),
        state: outcome.state,
        problem: outcome.problem,
        kept_as: outcome.kept_as,
    }
}

/// Read the app's real state file (`mt_core::paths::state_path()`).
pub fn load_default_workspace() -> LoadedWorkspace {
    load_workspace(&mt_core::paths::state_path())
}

/// One workspace header plus its projects, ready to draw top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarGroup {
    pub workspace: ModelWorkspace,
    pub projects: Vec<ModelProject>,
}

fn model_workspaces(state: &PersistedState) -> Vec<ModelWorkspace> {
    state
        .workspaces
        .iter()
        .map(|w| ModelWorkspace {
            id: w.id.clone(),
            name: w.name.clone(),
            collapsed: w.collapsed,
        })
        .collect()
}

fn model_projects(state: &PersistedState) -> Vec<ModelProject> {
    state
        .projects
        .iter()
        .map(|p| ModelProject {
            id: p.id.clone(),
            name: p.name.clone(),
            path: p.path.clone(),
            collapsed: p.collapsed,
            workspace_id: p.workspace_id.clone(),
        })
        .collect()
}

/// Group the flat project list into the sidebar's workspace buckets using the
/// shared pure `group_projects` implementation.
pub fn sidebar_groups(state: &PersistedState) -> Vec<SidebarGroup> {
    let workspaces = model_workspaces(state);
    let projects = model_projects(state);
    let grouped = group_projects(&projects, &workspaces);
    workspaces
        .iter()
        .map(|workspace| SidebarGroup {
            workspace: workspace.clone(),
            projects: grouped
                .iter()
                .filter(|p| p.workspace_id.as_deref() == Some(workspace.id.as_str()))
                .cloned()
                .collect(),
        })
        .collect()
}

/// The project to highlight on startup: the persisted active project if it is
/// still present, otherwise the first project, otherwise nothing.
pub fn default_selection(groups: &[SidebarGroup], active_project_id: Option<&str>) -> Option<String> {
    if let Some(id) = active_project_id {
        if groups
            .iter()
            .any(|group| group.projects.iter().any(|p| p.id == id))
        {
            return Some(id.to_string());
        }
    }
    groups
        .iter()
        .flat_map(|group| group.projects.iter())
        .next()
        .map(|p| p.id.clone())
}

/// Name of the selected project, if the id still names one.
pub fn selected_project_name(groups: &[SidebarGroup], selected: Option<&str>) -> Option<String> {
    let id = selected?;
    groups
        .iter()
        .flat_map(|group| group.projects.iter())
        .find(|p| p.id == id)
        .map(|p| p.name.clone())
}

/// The third line of a sidebar project row: real git metadata (branch,
/// worktree, dirty marker) plus the persisted collapsed state.
pub fn project_meta(project: &ModelProject, meta: Option<&GitMeta>) -> String {
    let state = if project.collapsed { "collapsed" } else { "idle" };
    format!("{} · {state}", project_meta_line(&project.path, meta))
}

/// The directory a new terminal in this project opens in (the matching
/// worktree when git reports one, else the project folder).
pub fn project_terminal_cwd(project: &ModelProject, meta: Option<&GitMeta>) -> String {
    cwd_for_project_path(&project.path, meta)
}

// ---------------------------------------------------------------------------
// ID minting and path helpers
// ---------------------------------------------------------------------------

static ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Mint a record id shaped like 0.9.9's `p_…` / `w_…` ids.
pub fn mint_id(prefix: &str) -> String {
    let seq = ID_SEQ.fetch_add(1, Ordering::SeqCst);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{prefix}_{:x}{:x}", now as u64, seq)
}

fn same_path(a: &str, b: &str) -> bool {
    fn norm(p: &str) -> String {
        p.replace('/', "\\").trim_end_matches('\\').to_lowercase()
    }
    norm(a) == norm(b)
}

fn folder_name(path: &str) -> String {
    let trimmed = path.trim().trim_end_matches(['\\', '/']);
    trimmed
        .rsplit(['\\', '/'])
        .next()
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| trimmed.to_string())
}

fn normalize_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed.trim_end_matches(['\\', '/']).to_string()
}

fn first_workspace_id(state: &PersistedState) -> Option<String> {
    state.workspaces.first().map(|w| w.id.clone())
}

fn core_to_model_workspaces(state: &PersistedState) -> Vec<ModelWorkspace> {
    model_workspaces(state)
}

fn model_to_core_workspaces(workspaces: &[ModelWorkspace]) -> Vec<CoreWorkspace> {
    workspaces
        .iter()
        .map(|w| CoreWorkspace {
            id: w.id.clone(),
            name: w.name.clone(),
            collapsed: w.collapsed,
        })
        .collect()
}

fn regroup_projects(state: &mut PersistedState) {
    let workspaces = core_to_model_workspaces(state);
    let projects = model_projects(state);
    let grouped = group_projects(&projects, &workspaces);
    state.projects = grouped
        .into_iter()
        .map(|p| ProjectRecord {
            id: p.id,
            name: p.name,
            path: p.path,
            collapsed: p.collapsed,
            workspace_id: p.workspace_id,
        })
        .collect();
}

// ---------------------------------------------------------------------------
// Projects
// ---------------------------------------------------------------------------

/// Add a project folder. Duplicate paths are refused; `workspace_id` picks the
/// target group (falling back to the first workspace).
pub fn add_project(
    state: &mut PersistedState,
    path: &str,
    workspace_id: Option<&str>,
) -> Result<ProjectRecord, String> {
    let normalized = normalize_path(path);
    if normalized.is_empty() {
        return Err("Project path is empty".to_string());
    }
    if let Some(existing) = state
        .projects
        .iter()
        .find(|p| same_path(&p.path, &normalized))
    {
        return Err(format!("Already added: {}", existing.name));
    }
    let workspace_id = workspace_id
        .filter(|id| state.workspaces.iter().any(|w| w.id == *id))
        .map(str::to_string)
        .or_else(|| first_workspace_id(state));
    let name = folder_name(&normalized);
    let record = ProjectRecord {
        id: mint_id("p"),
        name: if name.is_empty() {
            normalized.clone()
        } else {
            name
        },
        path: normalized,
        collapsed: false,
        workspace_id,
    };
    state.projects.push(record.clone());
    regroup_projects(state);
    Ok(record)
}

/// Rename a project (trimmed; empty names are ignored).
pub fn rename_project(state: &mut PersistedState, project_id: &str, name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(project) = state.projects.iter_mut().find(|p| p.id == project_id) else {
        return false;
    };
    if project.name == trimmed {
        return false;
    }
    project.name = trimmed.to_string();
    true
}

/// Change a project's folder path (refuses empty/duplicate paths).
pub fn edit_project_path(
    state: &mut PersistedState,
    project_id: &str,
    path: &str,
) -> Result<bool, String> {
    let normalized = normalize_path(path);
    if normalized.is_empty() {
        return Err("Project path is empty".to_string());
    }
    if state
        .projects
        .iter()
        .any(|p| p.id != project_id && same_path(&p.path, &normalized))
    {
        return Err("Another project already uses this folder".to_string());
    }
    let Some(project) = state.projects.iter_mut().find(|p| p.id == project_id) else {
        return Err("Project no longer exists".to_string());
    };
    if project.path == normalized {
        return Ok(false);
    }
    project.path = normalized;
    Ok(true)
}

/// Toggle a project's collapsed state in the sidebar.
pub fn toggle_project_collapsed(state: &mut PersistedState, project_id: &str) -> bool {
    let Some(project) = state.projects.iter_mut().find(|p| p.id == project_id) else {
        return false;
    };
    project.collapsed = !project.collapsed;
    true
}

/// Remove a project and cascade its sessions/layouts, returning the removed
/// session ids (the caller ends their daemon PTYs).
pub fn remove_project(state: &mut PersistedState, project_id: &str) -> Option<Vec<String>> {
    if !state.projects.iter().any(|p| p.id == project_id) {
        return None;
    }
    state.projects.retain(|p| p.id != project_id);
    let orphaned: Vec<String> = state
        .sessions
        .iter()
        .filter(|s| s.project_id == project_id)
        .map(|s| s.id.clone())
        .collect();
    state.sessions.retain(|s| s.project_id != project_id);
    state.layouts.remove(project_id);
    let removed_set: HashSet<String> = orphaned.iter().cloned().collect();
    crate::project_layouts::drop_sessions_from_layouts(state, &removed_set);

    if state.active_project_id.as_deref() == Some(project_id) {
        state.active_project_id = state.projects.first().map(|p| p.id.clone());
    }
    if orphaned
        .iter()
        .any(|id| Some(id.as_str()) == state.active_session_id.as_deref())
    {
        let wanted = state.active_project_id.clone();
        state.active_session_id = state
            .sessions
            .iter()
            .find(|s| Some(s.project_id.as_str()) == wanted.as_deref())
            .map(|s| s.id.clone());
    }
    // Any remaining saved layout that referenced a removed session is normalized.
    crate::project_layouts::drop_sessions_from_layouts(state, &removed_set);
    Some(orphaned)
}

/// Sessions belonging to one project, in state order.
pub fn project_sessions(state: &PersistedState, project_id: &str) -> Vec<Session> {
    state
        .sessions
        .iter()
        .filter(|s| s.project_id == project_id)
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Workspaces
// ---------------------------------------------------------------------------

/// Add a workspace group. `name` defaults to `next_workspace_name`.
pub fn add_workspace(state: &mut PersistedState, name: Option<&str>) -> CoreWorkspace {
    let workspaces = core_to_model_workspaces(state);
    let next_name = name
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| next_workspace_name(&workspaces));
    let record = CoreWorkspace {
        id: mint_id("w"),
        name: next_name,
        collapsed: false,
    };
    state.workspaces.push(record.clone());
    regroup_projects(state);
    record
}

/// Rename a workspace group (trimmed; empty names are ignored).
pub fn rename_workspace(state: &mut PersistedState, workspace_id: &str, name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(workspace) = state.workspaces.iter_mut().find(|w| w.id == workspace_id) else {
        return false;
    };
    if workspace.name == trimmed {
        return false;
    }
    workspace.name = trimmed.to_string();
    true
}

/// Toggle a workspace group's collapsed state.
pub fn toggle_workspace_collapsed(state: &mut PersistedState, workspace_id: &str) -> bool {
    let Some(workspace) = state.workspaces.iter_mut().find(|w| w.id == workspace_id) else {
        return false;
    };
    workspace.collapsed = !workspace.collapsed;
    true
}

/// Remove a workspace group, handing its projects to the first remaining one.
/// Refuses to remove the last workspace (the sidebar needs one group).
pub fn remove_workspace(state: &mut PersistedState, workspace_id: &str) -> bool {
    let workspaces = core_to_model_workspaces(state);
    let projects = model_projects(state);
    let Some(removed) = remove_workspace_from(&workspaces, &projects, workspace_id) else {
        return false;
    };
    state.workspaces = model_to_core_workspaces(&removed.workspaces);
    state.projects = removed
        .projects
        .into_iter()
        .map(|p| ProjectRecord {
            id: p.id,
            name: p.name,
            path: p.path,
            collapsed: p.collapsed,
            workspace_id: p.workspace_id,
        })
        .collect();
    true
}

/// Move a project to `index` (as drawn) inside `target_workspace_id`.
pub fn move_project(
    state: &mut PersistedState,
    project_id: &str,
    target_workspace_id: &str,
    index: isize,
) -> bool {
    let workspaces = core_to_model_workspaces(state);
    let projects = model_projects(state);
    let next = move_project_to(&projects, &workspaces, project_id, target_workspace_id, index);
    let changed = next != projects;
    if changed {
        state.projects = next
            .into_iter()
            .map(|p| ProjectRecord {
                id: p.id,
                name: p.name,
                path: p.path,
                collapsed: p.collapsed,
                workspace_id: p.workspace_id,
            })
            .collect();
    }
    changed
}

/// Move a workspace group to an insertion index in the drawn list.
pub fn move_workspace(
    state: &mut PersistedState,
    workspace_id: &str,
    to_index: isize,
) -> bool {
    let workspaces = core_to_model_workspaces(state);
    let Some(from) = workspaces.iter().position(|w| w.id == workspace_id) else {
        return false;
    };
    let next = mt_workspace_model::reorder::reorder(&workspaces, from, to_index);
    if next == workspaces {
        return false;
    }
    state.workspaces = model_to_core_workspaces(&next);
    // Projects are kept grouped in workspace order; regroup preserves the order
    // of each group's own projects.
    regroup_projects(state);
    true
}

/// The workspace id a project belongs to (stamped to the first workspace when
/// its named id is missing).
pub fn workspace_of_project(state: &PersistedState, project_id: &str) -> Option<String> {
    let project = state.projects.iter().find(|p| p.id == project_id)?;
    if let Some(id) = &project.workspace_id {
        if state.workspaces.iter().any(|w| &w.id == id) {
            return Some(id.clone());
        }
    }
    first_workspace_id(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "mt-gpui-app-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn state_from(mut json: serde_json::Value) -> PersistedState {
        // Fill fields the fixtures omit (settings, window, active ids, ...) from
        // a real default state so each test only spells out what it exercises.
        let defaults = serde_json::to_value(PersistedState::default()).unwrap();
        if let (Some(obj), Some(default_obj)) = (json.as_object_mut(), defaults.as_object()) {
            for (key, value) in default_obj {
                obj.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
        serde_json::from_value(json).expect("valid PersistedState fixture")
    }

    fn state_with_projects() -> PersistedState {
        let mut state = PersistedState::default();
        state.projects.push(ProjectRecord {
            id: "p_a".into(),
            name: "Alpha".into(),
            path: "G:\\alpha".into(),
            collapsed: false,
            workspace_id: Some("w_default".into()),
        });
        state.projects.push(ProjectRecord {
            id: "p_b".into(),
            name: "Beta".into(),
            path: "G:\\beta".into(),
            collapsed: false,
            workspace_id: Some("w_default".into()),
        });
        state
    }

    #[test]
    fn missing_file_falls_back_to_empty_defaults_without_writing() {
        let dir = temp_dir("missing");
        let file = dir.join("workspace.json");
        let loaded = load_workspace(&file);
        assert!(loaded.problem.is_none());
        assert!(loaded.kept_as.is_none());
        assert_eq!(loaded.state.projects.len(), 0);
        assert_eq!(loaded.state.workspaces.len(), 1);
        assert_eq!(loaded.state.workspaces[0].id, "w_default");
        assert!(
            !file.exists(),
            "loading must never create or overwrite workspace.json"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_falls_back_to_defaults_and_reports_a_problem() {
        let dir = temp_dir("corrupt");
        // `load_state_from` moves a bad file aside through `log`, which resolves
        // its directory from MT_USER_DATA_DIR.
        std::env::set_var("MT_USER_DATA_DIR", &dir);
        let file = dir.join("workspace.json");
        fs::write(&file, "{ this is not json").unwrap();

        let loaded = load_workspace(&file);
        assert!(loaded.problem.is_some());
        assert_eq!(loaded.state.projects.len(), 0);
        assert_eq!(loaded.state.workspaces.len(), 1);
        let on_disk = fs::read_to_string(&file).unwrap_or_default();
        assert!(
            !on_disk.contains("w_default"),
            "the corrupt file must never be replaced by the default state"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn valid_file_keeps_projects_and_settings() {
        let dir = temp_dir("valid");
        let file = dir.join("workspace.json");
        fs::write(
            &file,
            r#"{
                "version": 1,
                "workspaces": [{"id": "w_a", "name": "Alpha", "collapsed": false}],
                "projects": [{"id": "p_1", "name": "Demo", "path": "C:\\demo", "collapsed": true, "workspaceId": "w_a"}],
                "sessions": [],
                "activeProjectId": "p_1",
                "settings": {"fontSize": 15}
            }"#,
        )
        .unwrap();
        let loaded = load_workspace(&file);
        assert!(loaded.problem.is_none());
        assert_eq!(loaded.state.projects.len(), 1);
        assert_eq!(loaded.state.projects[0].name, "Demo");
        assert_eq!(loaded.state.projects[0].path, "C:\\demo");
        assert_eq!(loaded.state.active_project_id.as_deref(), Some("p_1"));
        assert_eq!(loaded.state.settings.font_size, 15.0);
        let groups = sidebar_groups(&loaded.state);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].workspace.name, "Alpha");
        assert_eq!(groups[0].projects[0].id, "p_1");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn groups_follow_workspace_order_and_fold_orphans_into_the_first() {
        let state = state_from(serde_json::json!({
            "version": 1,
            "workspaces": [
                {"id": "w_a", "name": "A", "collapsed": false},
                {"id": "w_b", "name": "B", "collapsed": false}
            ],
            "projects": [
                {"id": "p_b", "name": "In B", "path": "C:\\b", "collapsed": false, "workspaceId": "w_b"},
                {"id": "p_orphan", "name": "Orphan", "path": "C:\\o", "collapsed": false},
                {"id": "p_a", "name": "In A", "path": "C:\\a", "collapsed": false, "workspaceId": "w_a"}
            ],
            "sessions": [],
            "layouts": {}
        }));
        let groups = sidebar_groups(&state);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].workspace.id, "w_a");
        assert_eq!(
            groups[0]
                .projects
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            ["p_orphan", "p_a"]
        );
        assert_eq!(groups[1].workspace.id, "w_b");
        assert_eq!(
            groups[1]
                .projects
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            ["p_b"]
        );
        // The orphan was stamped with the first workspace, not dropped.
        assert_eq!(groups[0].projects[0].workspace_id.as_deref(), Some("w_a"));
    }

    #[test]
    fn default_selection_prefers_the_active_project_then_the_first() {
        let state = state_from(serde_json::json!({
            "version": 1,
            "workspaces": [{"id": "w_a", "name": "A", "collapsed": false}],
            "projects": [
                {"id": "p_1", "name": "One", "path": "C:\\1", "collapsed": false, "workspaceId": "w_a"},
                {"id": "p_2", "name": "Two", "path": "C:\\2", "collapsed": false, "workspaceId": "w_a"}
            ],
            "sessions": [],
            "layouts": {},
            "activeProjectId": "p_2"
        }));
        let groups = sidebar_groups(&state);
        assert_eq!(
            default_selection(&groups, state.active_project_id.as_deref()).as_deref(),
            Some("p_2")
        );
        assert_eq!(
            default_selection(&groups, Some("p_gone")).as_deref(),
            Some("p_1")
        );
        assert_eq!(default_selection(&groups[..0], None), None);
        assert_eq!(
            selected_project_name(&groups, Some("p_2")).as_deref(),
            Some("Two")
        );
        assert_eq!(selected_project_name(&groups, Some("p_gone")), None);
        assert_eq!(selected_project_name(&groups, None), None);
    }

    #[test]
    fn project_meta_uses_real_git_branch_and_collapse_state() {
        let open = ModelProject {
            id: "p".into(),
            name: "P".into(),
            path: "G:\\p".into(),
            collapsed: false,
            workspace_id: None,
        };
        // Pending (no probe yet) says so rather than a fake branch.
        let pending = project_meta(&open, None);
        assert!(pending.contains("git: loading"));
        assert!(pending.contains("idle"));
        assert!(!pending.contains("pending"));

        let meta = GitMeta {
            exists: true,
            git_ok: true,
            error: None,
            worktrees: vec![mt_core::types::Worktree {
                path: "G:\\p".into(),
                branch: "main".into(),
                is_primary: true,
            }],
            dirty: Some(true),
        };
        let line = project_meta(&open, Some(&meta));
        assert!(line.contains("main"));
        assert!(line.contains("modified"));
        assert!(line.contains("idle"));
        let collapsed = ModelProject {
            collapsed: true,
            ..open.clone()
        };
        assert!(project_meta(&collapsed, Some(&meta)).contains("collapsed"));
        assert_eq!(project_terminal_cwd(&open, Some(&meta)), "G:\\p");
    }

    #[test]
    fn add_project_dedupes_and_assigns_a_workspace() {
        let mut state = PersistedState::default();
        let added = add_project(&mut state, "G:\\work\\alpha\\", None).unwrap();
        assert_eq!(added.name, "alpha");
        assert_eq!(added.path, "G:\\work\\alpha");
        assert_eq!(added.workspace_id.as_deref(), Some("w_default"));
        assert!(added.id.starts_with("p_"));
        assert_eq!(state.projects.len(), 1);

        // Duplicate path (different case/separators) is refused.
        assert!(add_project(&mut state, "g:/work/alpha", None).is_err());
        assert_eq!(state.projects.len(), 1);

        assert!(add_project(&mut state, "   ", None).is_err());

        // Second workspace choice is honoured.
        let ws = add_workspace(&mut state, Some("Work"));
        let added = add_project(&mut state, "G:\\work\\beta", Some(&ws.id)).unwrap();
        assert_eq!(added.workspace_id.as_deref(), Some(ws.id.as_str()));
    }

    #[test]
    fn rename_project_ignores_empty_and_updates_trimmed_name() {
        let mut state = state_with_projects();
        assert!(!rename_project(&mut state, "p_a", "   "));
        assert_eq!(state.projects[0].name, "Alpha");
        assert!(rename_project(&mut state, "p_a", "  Renamed  "));
        assert_eq!(state.projects[0].name, "Renamed");
        assert!(!rename_project(&mut state, "p_a", "Renamed"));
        assert!(!rename_project(&mut state, "p_missing", "X"));
    }

    #[test]
    fn edit_project_path_validates_and_updates() {
        let mut state = state_with_projects();
        assert!(edit_project_path(&mut state, "p_a", "").is_err());
        assert!(edit_project_path(&mut state, "p_a", "G:\\beta").is_err());
        assert!(edit_project_path(&mut state, "p_gone", "G:\\x").is_err());
        assert!(edit_project_path(&mut state, "p_a", "G:\\alpha2\\").unwrap());
        assert_eq!(state.projects[0].path, "G:\\alpha2");
        assert!(!edit_project_path(&mut state, "p_a", "G:\\alpha2").unwrap());
    }

    #[test]
    fn toggle_project_collapsed_flips_flag() {
        let mut state = state_with_projects();
        assert!(toggle_project_collapsed(&mut state, "p_a"));
        assert!(state.projects[0].collapsed);
        assert!(toggle_project_collapsed(&mut state, "p_a"));
        assert!(!state.projects[0].collapsed);
        assert!(!toggle_project_collapsed(&mut state, "p_gone"));
    }

    #[test]
    fn remove_project_cascades_sessions_layouts_and_active_ids() {
        let mut state = state_with_projects();
        let mut session = Session {
            id: "s_a1".into(),
            project_id: "p_a".into(),
            cwd: "G:\\alpha".into(),
            title: "alpha".into(),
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
        };
        state.sessions.push(session.clone());
        session.id = "s_a2".into();
        state.sessions.push(session);
        state.sessions.push(Session {
            id: "s_b1".into(),
            project_id: "p_b".into(),
            ..state.sessions[0].clone()
        });
        state.active_project_id = Some("p_a".into());
        state.active_session_id = Some("s_a1".into());
        state.layouts.insert(
            "p_a".into(),
            serde_json::json!({"tree": {"kind": "leaf", "tabs": ["s_a1", "s_a2"], "active": "s_a1"}, "focus": "s_a1"}),
        );
        state.layouts.insert(
            "p_b".into(),
            serde_json::json!({"tree": {"kind": "leaf", "tabs": ["s_b1"], "active": "s_b1"}, "focus": "s_b1"}),
        );

        let removed = remove_project(&mut state, "p_a").unwrap();
        assert_eq!(removed.len(), 2);
        assert!(state.projects.iter().all(|p| p.id != "p_a"));
        assert!(state.sessions.iter().all(|s| s.project_id != "p_a"));
        assert_eq!(state.sessions.len(), 1);
        assert!(!state.layouts.contains_key("p_a"));
        assert!(state.layouts.contains_key("p_b"));
        assert_eq!(state.active_project_id.as_deref(), Some("p_b"));
        // Active session was an orphan, so it follows the surviving project.
        assert_eq!(state.active_session_id.as_deref(), Some("s_b1"));
        assert!(remove_project(&mut state, "p_gone").is_none());
    }

    #[test]
    fn add_workspace_uses_next_free_numbered_name() {
        let mut state = PersistedState::default();
        let w2 = add_workspace(&mut state, None);
        assert_eq!(w2.name, "workspace 2");
        assert!(w2.id.starts_with("w_"));
        let w3 = add_workspace(&mut state, None);
        assert_eq!(w3.name, "workspace 3");
        let named = add_workspace(&mut state, Some("  Custom  "));
        assert_eq!(named.name, "Custom");
        assert_eq!(state.workspaces.len(), 4);
    }

    #[test]
    fn rename_and_toggle_workspace() {
        let mut state = state_with_projects();
        assert!(!rename_workspace(&mut state, "w_default", "  "));
        assert!(rename_workspace(&mut state, "w_default", "Main"));
        assert_eq!(state.workspaces[0].name, "Main");
        assert!(!rename_workspace(&mut state, "w_gone", "X"));
        assert!(toggle_workspace_collapsed(&mut state, "w_default"));
        assert!(state.workspaces[0].collapsed);
        assert!(!toggle_workspace_collapsed(&mut state, "w_gone"));
    }

    #[test]
    fn remove_workspace_moves_projects_and_refuses_the_last_one() {
        let mut state = state_with_projects();
        assert!(!remove_workspace(&mut state, "w_default"));
        let ws_b = add_workspace(&mut state, Some("B"));
        assert!(move_project(&mut state, "p_b", &ws_b.id, 0));
        assert_eq!(
            state.projects.iter().find(|p| p.id == "p_b").unwrap().workspace_id.as_deref(),
            Some(ws_b.id.as_str())
        );
        assert!(remove_workspace(&mut state, &ws_b.id));
        assert_eq!(state.workspaces.len(), 1);
        let b = state.projects.iter().find(|p| p.id == "p_b").unwrap();
        assert_eq!(b.workspace_id.as_deref(), Some("w_default"));
        // Sessions/layouts untouched by workspace removal.
        assert!(state.projects.iter().all(|p| p.workspace_id.as_deref() == Some("w_default")));
    }

    #[test]
    fn move_project_reorders_within_and_across_workspaces() {
        let mut state = state_with_projects();
        // Move p_b before p_a within the same workspace (index 0 as drawn).
        assert!(move_project(&mut state, "p_b", "w_default", 0));
        assert_eq!(
            state.projects.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["p_b", "p_a"]
        );
        // No-op move returns false.
        assert!(!move_project(&mut state, "p_b", "w_default", 0));
        assert!(!move_project(&mut state, "p_gone", "w_default", 0));
        assert!(!move_project(&mut state, "p_b", "w_gone", 0));

        let ws_b = add_workspace(&mut state, Some("B"));
        assert!(move_project(&mut state, "p_a", &ws_b.id, 0));
        assert_eq!(
            state.projects.iter().find(|p| p.id == "p_a").unwrap().workspace_id.as_deref(),
            Some(ws_b.id.as_str())
        );
        // Projects stay grouped in workspace order: w_default's p_b first, then p_a.
        assert_eq!(
            state.projects.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["p_b", "p_a"]
        );
        assert_eq!(workspace_of_project(&state, "p_a").as_deref(), Some(ws_b.id.as_str()));
        assert_eq!(workspace_of_project(&state, "p_gone"), None);
    }

    #[test]
    fn move_workspace_reorders_groups_and_keeps_projects_grouped() {
        let mut state = state_with_projects();
        let ws_b = add_workspace(&mut state, Some("B"));
        move_project(&mut state, "p_b", &ws_b.id, 0);
        assert!(move_workspace(&mut state, &ws_b.id, 0));
        assert_eq!(state.workspaces[0].id, ws_b.id);
        assert_eq!(state.workspaces[1].id, "w_default");
        // Projects follow workspace order.
        assert_eq!(
            state.projects.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["p_b", "p_a"]
        );
        assert!(!move_workspace(&mut state, "w_gone", 0));
        // Moving to the same spot is a no-op.
        assert!(!move_workspace(&mut state, &ws_b.id, 0));
    }

    #[test]
    fn project_sessions_filters_by_project() {
        let mut state = state_with_projects();
        let session = Session {
            id: "s_1".into(),
            project_id: "p_b".into(),
            cwd: "G:\\beta".into(),
            title: "beta".into(),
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
        };
        state.sessions.push(session);
        assert_eq!(project_sessions(&state, "p_b").len(), 1);
        assert!(project_sessions(&state, "p_a").is_empty());
    }

    #[test]
    fn mint_id_is_unique_with_prefix() {
        let a = mint_id("p");
        let b = mint_id("p");
        let w = mint_id("w");
        assert!(a.starts_with("p_"));
        assert!(w.starts_with("w_"));
        assert_ne!(a, b);
    }
}
