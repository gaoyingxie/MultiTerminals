//! Real git metadata for sidebar project rows.
//!
//! The 0.9.9 sidebar row shows the branch of the worktree a new terminal would
//! open in, plus a dirty marker. `mt_core::git::read_project_git_structure` owns
//! the worktree list (the same call the Tauri shell made); this module turns it
//! into a cached, testable row summary. Probes run off the UI thread; the cache
//! stores what each project last answered so a repaint never blocks on git.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use mt_core::git::read_project_git_structure;
use mt_core::types::{GitError, Worktree};

/// How long the dirty probe may wait for `git status` before giving up.
const STATUS_TIMEOUT: Duration = Duration::from_millis(2500);

/// What one project's git probe found, ready for the sidebar.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GitMeta {
    /// The project folder exists on disk.
    pub exists: bool,
    pub git_ok: bool,
    pub error: Option<GitError>,
    pub worktrees: Vec<Worktree>,
    /// `Some(true)` when the working tree has local changes, `Some(false)` when
    /// clean, `None` when git could not answer (non-repo, timeout, missing git).
    pub dirty: Option<bool>,
}

/// Case- and separator-insensitive path compare, for ids that came from git.
pub fn same_path(a: &str, b: &str) -> bool {
    fn norm(p: &str) -> String {
        p.replace('/', "\\").trim_end_matches('\\').to_lowercase()
    }
    norm(a) == norm(b)
}

/// The directory a new terminal in this project should open in.
///
/// Mirrors 0.9.9's `cwdForProject`: the exact worktree the project lives in when
/// git reports it, otherwise the primary worktree, otherwise `project_path`.
pub fn cwd_for_project_path(project_path: &str, meta: Option<&GitMeta>) -> String {
    let Some(meta) = meta else {
        return project_path.to_string();
    };
    if let Some(self_wt) = meta
        .worktrees
        .iter()
        .find(|w| same_path(&w.path, project_path))
    {
        return self_wt.path.clone();
    }
    if let Some(primary) = meta.worktrees.iter().find(|w| w.is_primary) {
        return primary.path.clone();
    }
    if let Some(first) = meta.worktrees.first() {
        return first.path.clone();
    }
    project_path.to_string()
}

/// The branch to print on a project row, or `None` when there is nothing honest
/// to say (pending, not a repo, failed probe, bare repo).
pub fn branch_for(project_path: &str, meta: Option<&GitMeta>) -> Option<String> {
    let meta = meta?;
    if !meta.git_ok {
        return None;
    }
    let cwd = cwd_for_project_path(project_path, Some(meta));
    if let Some(wt) = meta.worktrees.iter().find(|w| same_path(&w.path, &cwd)) {
        return branch_or_none(&wt.branch);
    }
    let primary = meta
        .worktrees
        .iter()
        .find(|w| w.is_primary)
        .or_else(|| meta.worktrees.first());
    primary.and_then(|w| branch_or_none(&w.branch))
}

fn branch_or_none(branch: &str) -> Option<String> {
    let trimmed = branch.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// The worktree label when the project lives in a non-primary worktree.
pub fn worktree_for(project_path: &str, meta: &GitMeta) -> Option<String> {
    if meta.worktrees.len() < 2 {
        return None;
    }
    let cwd = cwd_for_project_path(project_path, Some(meta));
    let primary = meta.worktrees.iter().find(|w| w.is_primary);
    if let Some(primary) = primary {
        if same_path(&primary.path, &cwd) {
            return None;
        }
    }
    Path::new(&cwd)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
}

/// The third line of a sidebar project row: branch / worktree / dirty state.
pub fn project_meta_line(project_path: &str, meta: Option<&GitMeta>) -> String {
    let Some(meta) = meta else {
        return "git: loading".to_string();
    };
    if !meta.exists {
        return "folder missing".to_string();
    }
    if !meta.git_ok {
        return match meta.error {
            Some(GitError::NoRepo) => "not a git repository".to_string(),
            Some(GitError::Failed) | None => "git unavailable".to_string(),
        };
    }
    let mut parts: Vec<String> = Vec::new();
    match branch_for(project_path, Some(meta)) {
        Some(branch) => parts.push(branch),
        None if meta.worktrees.is_empty() => parts.push("bare repository".to_string()),
        None => parts.push("(detached)".to_string()),
    }
    if let Some(worktree) = worktree_for(project_path, meta) {
        parts.push(format!("worktree {worktree}"));
    }
    if meta.dirty == Some(true) {
        parts.push("modified".to_string());
    }
    parts.join(" · ")
}

/// Pure mapping from a `git status --porcelain` body to the dirty flag.
pub fn parse_status_dirty(output: &str) -> bool {
    output.lines().any(|line| !line.trim().is_empty())
}

/// Build `GitMeta` from the worktree probe plus an optional dirty answer.
pub fn meta_from_probe(
    exists: bool,
    git_ok: bool,
    error: Option<GitError>,
    worktrees: Vec<Worktree>,
    dirty: Option<bool>,
) -> GitMeta {
    GitMeta {
        exists,
        git_ok,
        error,
        worktrees,
        dirty,
    }
}

/// Run `git status --porcelain --untracked-files=no` in `cwd` with a hard timeout.
/// Returns `None` when git is missing, fails, or runs over the deadline.
pub fn probe_dirty(cwd: &str) -> Option<bool> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(cwd)
        .args(["status", "--porcelain", "--untracked-files=no"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + STATUS_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut out = String::new();
                if let Some(mut stdout) = child.stdout.take() {
                    let _ = stdout.read_to_string(&mut out);
                }
                return Some(parse_status_dirty(&out));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                return None;
            }
        }
    }
}

/// Blocking full probe: folder existence, worktree structure and dirty state.
pub fn probe_git_meta(project_path: &str) -> GitMeta {
    if project_path.trim().is_empty() || !Path::new(project_path).is_dir() {
        return GitMeta {
            exists: !project_path.trim().is_empty() && Path::new(project_path).is_dir(),
            ..GitMeta::default()
        };
    }
    let info = read_project_git_structure(project_path);
    let dirty = if info.git_ok {
        let cwd = cwd_for_project_path(
            project_path,
            Some(&meta_from_probe(
                true,
                info.git_ok,
                info.git_error,
                info.worktrees.clone(),
                None,
            )),
        );
        probe_dirty(&cwd)
    } else {
        None
    };
    GitMeta {
        exists: true,
        git_ok: info.git_ok,
        error: info.git_error,
        worktrees: info.worktrees,
        dirty,
    }
}

/// Per-project cache of the last git answer. Pending projects are simply absent.
#[derive(Debug, Default)]
pub struct GitMetaCache {
    entries: HashMap<String, GitMeta>,
}

impl GitMetaCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, project_id: &str) -> Option<&GitMeta> {
        self.entries.get(project_id)
    }

    pub fn is_pending(&self, project_id: &str) -> bool {
        !self.entries.contains_key(project_id)
    }

    pub fn insert(&mut self, project_id: impl Into<String>, meta: GitMeta) {
        self.entries.insert(project_id.into(), meta);
    }

    pub fn remove(&mut self, project_id: &str) {
        self.entries.remove(project_id);
    }

    /// Drop cached answers for projects that no longer exist.
    pub fn retain_projects(&mut self, project_ids: &HashSet<String>) {
        self.entries.retain(|id, _| project_ids.contains(id));
    }

    /// Probe `path` and store the answer under `project_id`. Blocking: call from
    /// a background task.
    pub fn refresh_blocking(&mut self, project_id: &str, path: &str) {
        let meta = probe_git_meta(path);
        self.insert(project_id.to_string(), meta);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wt(path: &str, branch: &str, primary: bool) -> Worktree {
        Worktree {
            path: path.to_string(),
            branch: branch.to_string(),
            is_primary: primary,
        }
    }

    fn meta(worktrees: Vec<Worktree>, dirty: Option<bool>) -> GitMeta {
        GitMeta {
            exists: true,
            git_ok: true,
            error: None,
            worktrees,
            dirty,
        }
    }

    #[test]
    fn same_path_ignores_case_and_separators() {
        assert!(same_path("C:\\Repo\\", "c:/repo"));
        assert!(same_path("C:/Users/alice/projects/App", "c:\\users\\alice\\projects\\app"));
        assert!(!same_path("C:\\repo", "C:\\repo2"));
    }

    #[test]
    fn cwd_prefers_the_matching_worktree_then_primary_then_project() {
        let m = meta(
            vec![
                wt("G:\\repo", "main", true),
                wt("G:\\repo-wt", "feature/x", false),
            ],
            None,
        );
        assert_eq!(
            cwd_for_project_path("g:/repo-wt", Some(&m)),
            "G:\\repo-wt"
        );
        assert_eq!(cwd_for_project_path("G:\\repo", Some(&m)), "G:\\repo");
        // A project path git doesn't list falls back to the primary worktree.
        assert_eq!(cwd_for_project_path("G:\\other", Some(&m)), "G:\\repo");
        assert_eq!(cwd_for_project_path("G:\\other", None), "G:\\other");
    }

    #[test]
    fn branch_follows_the_worktree_the_terminal_opens_in() {
        let m = meta(
            vec![
                wt("G:\\repo", "main", true),
                wt("G:\\repo-wt", "feature/x", false),
            ],
            None,
        );
        assert_eq!(
            branch_for("G:\\repo-wt", Some(&m)).as_deref(),
            Some("feature/x")
        );
        assert_eq!(branch_for("G:\\repo", Some(&m)).as_deref(), Some("main"));
        assert_eq!(branch_for("G:\\nope", Some(&m)).as_deref(), Some("main"));
    }

    #[test]
    fn non_git_and_pending_projects_have_no_branch() {
        assert_eq!(branch_for("C:\\x", None), None);
        let no_repo = GitMeta {
            exists: true,
            git_ok: false,
            error: Some(GitError::NoRepo),
            worktrees: Vec::new(),
            dirty: None,
        };
        assert_eq!(branch_for("C:\\x", Some(&no_repo)), None);
        assert_eq!(
            project_meta_line("C:\\x", Some(&no_repo)),
            "not a git repository"
        );
        let failed = GitMeta {
            error: Some(GitError::Failed),
            ..no_repo.clone()
        };
        assert_eq!(
            project_meta_line("C:\\x", Some(&failed)),
            "git unavailable"
        );
        let missing = GitMeta {
            exists: false,
            ..no_repo
        };
        assert_eq!(project_meta_line("C:\\x", Some(&missing)), "folder missing");
        assert_eq!(project_meta_line("C:\\x", None), "git: loading");
    }

    #[test]
    fn meta_line_shows_branch_worktree_and_dirty_marker() {
        let m = meta(
            vec![
                wt("G:\\repo", "main", true),
                wt("G:\\repo-wt", "feature/x", false),
            ],
            Some(true),
        );
        let line = project_meta_line("G:\\repo-wt", Some(&m));
        assert!(line.contains("feature/x"));
        assert!(line.contains("worktree repo-wt"));
        assert!(line.contains("modified"));

        let clean_primary = meta(vec![wt("G:\\repo", "main", true)], Some(false));
        let line = project_meta_line("G:\\repo", Some(&clean_primary));
        assert_eq!(line, "main");
        assert!(!line.contains("modified"));
    }

    #[test]
    fn bare_repo_and_detached_worktree_have_honest_labels() {
        let bare = meta(Vec::new(), None);
        assert_eq!(project_meta_line("G:\\bare", Some(&bare)), "bare repository");
        let detached = meta(vec![wt("G:\\repo", "", true)], None);
        assert_eq!(project_meta_line("G:\\repo", Some(&detached)), "(detached)");
    }

    #[test]
    fn status_porcelain_maps_to_dirty_flag() {
        assert!(parse_status_dirty(" M src/app.rs\n"));
        assert!(parse_status_dirty("A  new.txt"));
        assert!(!parse_status_dirty(""));
        assert!(!parse_status_dirty("  \n\n"));
    }

    #[test]
    fn cache_stores_answers_and_tracks_pending_state() {
        let mut cache = GitMetaCache::new();
        assert!(cache.is_pending("p_1"));
        cache.insert("p_1", meta(vec![wt("G:\\repo", "main", true)], None));
        assert!(!cache.is_pending("p_1"));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.get("p_1").unwrap().worktrees.len(), 1);

        let mut keep = HashSet::new();
        keep.insert("p_2".to_string());
        cache.retain_projects(&keep);
        assert!(cache.is_empty());
        cache.insert("p_2", GitMeta::default());
        cache.remove("p_2");
        assert!(cache.is_pending("p_2"));
    }

    #[test]
    fn probe_of_a_missing_folder_is_graceful() {
        let missing = std::env::temp_dir().join(format!(
            "mt-gpui-missing-git-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let meta = probe_git_meta(&missing.to_string_lossy());
        assert!(!meta.exists);
        assert!(!meta.git_ok);
        assert!(meta.worktrees.is_empty());
        assert_eq!(meta.dirty, None);
        assert_eq!(
            project_meta_line(&missing.to_string_lossy(), Some(&meta)),
            "folder missing"
        );
    }
}
