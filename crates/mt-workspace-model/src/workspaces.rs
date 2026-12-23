//! Workspace rules that are arithmetic over the project list.
//!
//! Pure port of `src/renderer/workspaces.ts`. `state.projects` is one flat array
//! and a workspace only partitions it; the list is kept GROUPED by workspace, in
//! `workspaces` order.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRecord {
    pub id: String,
    pub name: String,
    pub collapsed: bool,
}

/// Durable project record; `workspaceId` is optional in `workspace.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRecord {
    pub id: String,
    pub name: String,
    pub path: String,
    pub collapsed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

/// What the workspace rules need from a project record. Implement this for a
/// richer record (with probed git fields) to keep every field across a move,
/// exactly as the TypeScript generic `<T extends ProjectRecord>` does.
pub trait ProjectLike: Clone {
    fn id(&self) -> &str;
    fn workspace_id(&self) -> Option<&str>;
    fn set_workspace_id(&mut self, workspace_id: Option<String>);

    fn with_workspace_id(&self, workspace_id: String) -> Self {
        let mut copy = self.clone();
        copy.set_workspace_id(Some(workspace_id));
        copy
    }
}

impl ProjectLike for ProjectRecord {
    fn id(&self) -> &str {
        &self.id
    }

    fn workspace_id(&self) -> Option<&str> {
        self.workspace_id.as_deref()
    }

    fn set_workspace_id(&mut self, workspace_id: Option<String>) {
        self.workspace_id = workspace_id;
    }
}

/// Re-emit the project list grouped by workspace, in `workspaces` order.
///
/// Stable within a group. A project naming a workspace that is not in the list
/// is folded into the FIRST one rather than dropped, and its field is STAMPED
/// with that workspace's id.
pub fn group_projects<T: ProjectLike>(projects: &[T], workspaces: &[WorkspaceRecord]) -> Vec<T> {
    let Some(first) = workspaces.first() else {
        return projects.to_vec();
    };

    let known: HashSet<&str> = workspaces.iter().map(|w| w.id.as_str()).collect();
    // Later duplicates override earlier ones, like `new Map(workspaces.map(...))`.
    let mut slots: HashMap<&str, usize> = HashMap::new();
    for (i, w) in workspaces.iter().enumerate() {
        slots.insert(w.id.as_str(), i);
    }
    let mut buckets: Vec<Vec<T>> = vec![Vec::new(); workspaces.len()];

    for project in projects {
        let named = project
            .workspace_id()
            .filter(|id| known.contains(*id))
            .map(str::to_string);
        let id = named.as_deref().unwrap_or(first.id.as_str());
        if let Some(&slot) = slots.get(id) {
            if named.is_some() {
                buckets[slot].push(project.clone());
            } else {
                buckets[slot].push(project.with_workspace_id(id.to_string()));
            }
        }
    }

    let mut out = Vec::new();
    for w in workspaces {
        if let Some(&slot) = slots.get(w.id.as_str()) {
            out.extend(buckets[slot].iter().cloned());
        }
    }
    out
}

/// Move a project into a workspace, at a position among that workspace's projects.
///
/// `index` is the insertion index AS DRAWN — measured against the target group's
/// project list with the dragged project still in it when it is already there.
/// A move that changes nothing returns a sequence equal to the one given; an
/// unknown `project_id` or `workspace_id` is a no-op rather than an error.
pub fn move_project_to<T: ProjectLike>(
    projects: &[T],
    workspaces: &[WorkspaceRecord],
    project_id: &str,
    workspace_id: &str,
    index: isize,
) -> Vec<T> {
    let Some(target) = workspaces.iter().find(|w| w.id == workspace_id) else {
        return projects.to_vec();
    };
    let Some(moving) = projects.iter().find(|p| p.id() == project_id) else {
        return projects.to_vec();
    };
    let Some(first) = workspaces.first() else {
        return projects.to_vec();
    };

    let known: HashSet<&str> = workspaces.iter().map(|w| w.id.as_str()).collect();
    let group_of = |p: &T| -> String {
        match p.workspace_id() {
            Some(wid) if known.contains(wid) => wid.to_string(),
            _ => first.id.clone(),
        }
    };

    let drawn: Vec<&T> = projects
        .iter()
        .filter(|p| group_of(p) == target.id)
        .collect();
    let from = drawn.iter().position(|p| p.id() == project_id);

    let mut slots: HashMap<&str, usize> = HashMap::new();
    for (i, w) in workspaces.iter().enumerate() {
        slots.insert(w.id.as_str(), i);
    }
    let mut buckets: Vec<Vec<T>> = vec![Vec::new(); workspaces.len()];
    for project in projects {
        if project.id() == project_id {
            continue;
        }
        let group = group_of(project);
        if let Some(&slot) = slots.get(group.as_str()) {
            buckets[slot].push(project.clone());
        }
    }
    let target_slot = slots[target.id.as_str()];
    let rest = &mut buckets[target_slot];

    let max_to = drawn.len() as isize;
    let to = index.max(0).min(max_to);
    // Lifting the project out first moves every later index down by one.
    let at = match from {
        Some(from) if to > from as isize => to - 1,
        _ => to,
    };
    let insert_at = at.max(0).min(rest.len() as isize) as usize;
    rest.insert(insert_at, moving.with_workspace_id(target.id.clone()));

    let flattened: Vec<T> = workspaces
        .iter()
        .flat_map(|w| {
            let slot = slots[w.id.as_str()];
            buckets[slot].iter().cloned()
        })
        .collect();
    group_projects(&flattened, workspaces)
}

#[derive(Debug, Clone, PartialEq)]
pub struct RemovedWorkspace<T> {
    pub workspaces: Vec<WorkspaceRecord>,
    pub projects: Vec<T>,
}

/// Remove a workspace, handing its projects to the first remaining one.
///
/// `None` when this would leave zero workspaces, or when `id` is unknown. The
/// projects MOVE (stable regroup); nothing else happens.
pub fn remove_workspace_from<T: ProjectLike>(
    workspaces: &[WorkspaceRecord],
    projects: &[T],
    id: &str,
) -> Option<RemovedWorkspace<T>> {
    if workspaces.len() <= 1 {
        return None;
    }
    let next: Vec<WorkspaceRecord> = workspaces.iter().filter(|w| w.id != id).cloned().collect();
    if next.len() == workspaces.len() {
        return None;
    }
    let first = &next[0];
    let mapped: Vec<T> = projects
        .iter()
        .map(|p| {
            if p.workspace_id() == Some(id) {
                p.with_workspace_id(first.id.clone())
            } else {
                p.clone()
            }
        })
        .collect();
    Some(RemovedWorkspace {
        projects: group_projects(&mapped, &next),
        workspaces: next,
    })
}

/// A name for the next workspace the user makes: the smallest free number >= 2.
pub fn next_workspace_name(workspaces: &[WorkspaceRecord]) -> String {
    let taken: HashSet<&str> = workspaces.iter().map(|w| w.name.as_str()).collect();
    let mut n = 2u64;
    loop {
        let candidate = format!("workspace {n}");
        if !taken.contains(candidate.as_str()) {
            return candidate;
        }
        n += 1;
    }
}

/// Whether adding a project has anything to ask: a second workspace makes the
/// choice real.
pub fn needs_workspace_picker(workspaces: &[WorkspaceRecord]) -> bool {
    workspaces.len() > 1
}
