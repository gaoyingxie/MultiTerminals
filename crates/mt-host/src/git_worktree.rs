//! Unified git worktree lifecycle helpers, branch normalization, and path safety guards.
//!
//! Shared between `mt-core` (orchestration worker worktrees) and `mt-plugin-workflows`
//! (parallel workflow step worktrees) so both build on one tested foundation.

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};

use serde::{Deserialize, Serialize};

const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

const MAX_WORKTREE_DIR_NAME_LEN: usize = 128;

/// Parameters for creating or reusing an isolated git worktree.
#[derive(Debug, Clone)]
pub struct WorktreeSpec<'a> {
    /// Any directory inside the source git repository.
    pub source_cwd: &'a Path,
    /// Parent directory that holds managed worktrees (e.g. `<data_dir>/worktrees`).
    pub worktrees_root: &'a Path,
    /// Single safe child directory name under `worktrees_root`.
    pub dir_name: &'a str,
    /// Target git branch name to create or reset (must pass [`validate_branch_name`]).
    pub branch: &'a str,
    /// Commit-ish to branch from (defaults to `"HEAD"`).
    pub base_ref: &'a str,
    /// Reuse an existing valid git worktree already checked out at `<worktrees_root>/<dir_name>`.
    pub reuse_existing: bool,
    /// When the target branch already exists, reset it with `worktree add -B` instead of failing.
    pub reset_branch: bool,
}

impl<'a> WorktreeSpec<'a> {
    /// Convenience constructor with `base_ref = "HEAD"`, `reuse_existing = false`,
    /// `reset_branch = false`.
    pub fn new(
        source_cwd: &'a Path,
        worktrees_root: &'a Path,
        dir_name: &'a str,
        branch: &'a str,
    ) -> Self {
        Self {
            source_cwd,
            worktrees_root,
            dir_name,
            branch,
            base_ref: "HEAD",
            reuse_existing: false,
            reset_branch: false,
        }
    }
}

/// Metadata describing a created or reused git worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeInfo {
    pub repo_root: PathBuf,
    pub path: PathBuf,
    pub branch: String,
    pub base_branch: Option<String>,
    pub base_commit: String,
}

/// Parsed entry from `git worktree list --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedWorktree {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub bare: bool,
    pub detached: bool,
    pub prunable: bool,
}

/// Controls how [`remove_worktree`] removes the directory and optionally deletes its branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveOptions {
    /// Pass `--force` to `git worktree remove` and fall back to removing the directory + prune.
    pub force: bool,
    /// Delete the branch after removing the worktree.
    pub delete_branch: bool,
    /// When non-empty, only delete branches starting with one of these prefixes (e.g.
    /// `"mt-wf/"`, `"mt-worker/"`) so user branches can never be touched accidentally.
    pub allowed_branch_prefixes: Vec<String>,
}

impl Default for RemoveOptions {
    fn default() -> Self {
        Self {
            force: true,
            delete_branch: true,
            allowed_branch_prefixes: Vec::new(),
        }
    }
}

/// Strip Windows verbatim path prefixes (`\\?\` and `\\?\UNC\`) for clean git/UI display.
pub fn strip_windows_verbatim_prefix(path: &Path) -> String {
    let raw = path.display().to_string();
    #[cfg(windows)]
    {
        if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{stripped}");
        }
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return stripped.to_string();
        }
    }
    raw
}

/// Normalize a path string into a clean [`PathBuf`] without Windows verbatim prefixes.
pub fn clean_path_buf(path: &Path) -> PathBuf {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    PathBuf::from(strip_windows_verbatim_prefix(&canonical))
}

/// Execute `git -C <cwd> <args...>` without flashing a console window on Windows.
pub fn run_git(cwd: &Path, args: &[&str]) -> Result<Output, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(cwd).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.output().map_err(|err| {
        format!(
            "failed to run git {}: {err}",
            args.first().copied().unwrap_or("")
        )
    })
}

/// Execute `git -C <cwd> <args...>` and return UTF-8 stdout when exit status is 0.
pub fn git_stdout(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = run_git(cwd, args)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(if detail.is_empty() {
            format!(
                "git {} failed with status {:?}",
                args.join(" "),
                out.status.code()
            )
        } else {
            detail
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Resolve the top-level repository root containing `cwd`.
pub fn repo_root(cwd: &Path) -> Result<PathBuf, String> {
    let raw = git_stdout(cwd, &["rev-parse", "--show-toplevel"])
        .map_err(|_| format!("directory is not inside a git repository: {}", cwd.display()))?;
    Ok(clean_path_buf(Path::new(raw.trim())))
}

/// Resolve the current `HEAD` commit hash in `repo`.
pub fn head_commit(repo: &Path) -> Result<String, String> {
    git_stdout(repo, &["rev-parse", "HEAD"])
        .map(|s| s.trim().to_string())
        .map_err(|_| "git repository has no commits yet".to_string())
}

/// Resolve the checked-out branch name in `repo` (`None` when detached at `HEAD`).
pub fn current_branch(repo: &Path) -> Option<String> {
    git_stdout(repo, &["rev-parse", "--abbrev-ref", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "HEAD")
}

/// True when `refs/heads/<branch>` exists in `repo`.
pub fn branch_exists(repo: &Path, branch: &str) -> bool {
    let full = format!("refs/heads/{branch}");
    run_git(repo, &["show-ref", "--verify", "--quiet", &full])
        .is_ok_and(|out| out.status.success())
}

/// Sanitize an arbitrary string into a single safe git branch path segment.
///
/// Replaces unsafe characters with `-`, collapses repeated `-`, trims leading/trailing
/// `-` and `.`, truncates to `max_len`, and falls back to `fallback` if empty.
pub fn normalize_branch_segment(raw: &str, fallback: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let allowed = ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.';
        if allowed {
            if ch == '-' {
                if !prev_dash && !out.is_empty() {
                    out.push('-');
                    prev_dash = true;
                }
            } else {
                out.push(ch);
                prev_dash = false;
            }
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }

    // Remove consecutive dots so `..` can never survive inside a segment.
    let mut collapsed = String::with_capacity(out.len());
    let mut prev_dot = false;
    for ch in out.chars() {
        if ch == '.' {
            if !prev_dot {
                collapsed.push(ch);
                prev_dot = true;
            }
        } else {
            collapsed.push(ch);
            prev_dot = false;
        }
    }

    let trimmed = collapsed
        .trim_matches(|c| c == '-' || c == '.' || c == '/')
        .trim_end_matches(".lock")
        .trim_matches(|c| c == '-' || c == '.');

    let mut bounded: String = trimmed.chars().take(max_len).collect();
    while bounded.ends_with(['-', '.']) {
        bounded.pop();
    }

    if bounded.is_empty() {
        fallback.to_string()
    } else {
        bounded
    }
}

/// Assemble a multi-segment git branch name (e.g. `normalize_branch_name("mt-wf", &[run, step])`)
/// and verify it passes [`validate_branch_name`].
pub fn normalize_branch_name(prefix: &str, segments: &[&str]) -> Result<String, String> {
    let mut parts: Vec<String> = Vec::new();
    let clean_prefix = prefix.trim().trim_matches('/');
    if !clean_prefix.is_empty() {
        for piece in clean_prefix.split('/') {
            let norm = normalize_branch_segment(piece, "", 48);
            if !norm.is_empty() {
                parts.push(norm);
            }
        }
    }
    for (idx, seg) in segments.iter().enumerate() {
        let fallback = format!("s{idx}");
        let norm = normalize_branch_segment(seg, &fallback, 48);
        parts.push(norm);
    }
    let branch = parts.join("/");
    validate_branch_name(&branch)?;
    Ok(branch)
}

/// Validate a git branch name against `git-check-ref-format` safety rules and reject
/// leading `-` (which could be misinterpreted as a CLI option).
pub fn validate_branch_name(branch: &str) -> Result<(), String> {
    if branch.is_empty() {
        return Err("branch name cannot be empty".to_string());
    }
    if branch.starts_with('-') {
        return Err(format!(
            "branch name '{branch}' must not start with '-'"
        ));
    }
    if branch.starts_with('/') || branch.ends_with('/') || branch.ends_with('.') {
        return Err(format!(
            "branch name '{branch}' has invalid leading or trailing separator"
        ));
    }
    if branch == "@" || branch.contains("..") || branch.contains("@{") || branch.contains("//") {
        return Err(format!(
            "branch name '{branch}' contains forbidden git ref sequence"
        ));
    }
    for ch in branch.chars() {
        if ch.is_ascii_control()
            || ch.is_ascii_whitespace()
            || matches!(ch, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        {
            return Err(format!(
                "branch name '{branch}' contains forbidden character '{ch}'"
            ));
        }
    }
    for segment in branch.split('/') {
        if segment.is_empty()
            || segment.starts_with('.')
            || segment.ends_with('.')
            || segment.ends_with(".lock")
        {
            return Err(format!(
                "branch name '{branch}' has invalid path segment '{segment}'"
            ));
        }
    }
    Ok(())
}

/// Validate that `name` is a single safe directory entry under `worktrees_root` without
/// traversal, path separators, control characters, or reserved Windows device names.
pub fn validate_worktree_dir(worktrees_root: &Path, name: &str) -> Result<PathBuf, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_WORKTREE_DIR_NAME_LEN {
        return Err(format!(
            "worktree directory name must be 1-{MAX_WORKTREE_DIR_NAME_LEN} characters"
        ));
    }
    if trimmed != name {
        return Err(format!(
            "worktree directory name '{name}' must not have leading or trailing whitespace"
        ));
    }
    if trimmed.contains(['/', '\\', '\0']) || trimmed.chars().any(|c| c.is_control()) {
        return Err(format!(
            "worktree directory name '{name}' must be a single path segment"
        ));
    }
    if trimmed == "." || trimmed == ".." || trimmed.ends_with('.') || trimmed.ends_with(' ') {
        return Err(format!(
            "worktree directory name '{name}' is not a safe directory name"
        ));
    }

    let mut comps = Path::new(trimmed).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => {
            return Err(format!(
                "worktree directory name '{name}' must be a single normal path component"
            ));
        }
    }

    let stem = Path::new(trimmed)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if RESERVED_WINDOWS_NAMES.contains(&stem.as_str()) {
        return Err(format!(
            "worktree directory name '{name}' uses a reserved Windows device name"
        ));
    }

    let candidate = worktrees_root.join(trimmed);
    if !is_path_within(worktrees_root, &candidate) {
        return Err(format!(
            "worktree path '{}' escapes root '{}'",
            candidate.display(),
            worktrees_root.display()
        ));
    }
    Ok(candidate)
}

/// True when `candidate` lies strictly inside (or equal to) `root`.
///
/// Uses canonical paths when both exist, falling back to normalized lexical components
/// when the candidate directory has not been created yet.
pub fn is_path_within(root: &Path, candidate: &Path) -> bool {
    let root_norm = normalize_for_containment(root);
    let cand_norm = normalize_for_containment(candidate);
    !root_norm.is_empty()
        && cand_norm.len() >= root_norm.len()
        && cand_norm[..root_norm.len()] == root_norm[..]
}

fn normalize_for_containment(path: &Path) -> Vec<String> {
    let resolved = if path.exists() {
        clean_path_buf(path)
    } else if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        if parent.exists() {
            clean_path_buf(parent).join(name)
        } else {
            PathBuf::from(strip_windows_verbatim_prefix(path))
        }
    } else {
        PathBuf::from(strip_windows_verbatim_prefix(path))
    };

    let mut parts: Vec<String> = Vec::new();
    for comp in resolved.components() {
        match comp {
            Component::Prefix(p) => {
                let s = p.as_os_str().to_string_lossy();
                parts.push(if cfg!(windows) {
                    s.to_ascii_lowercase()
                } else {
                    s.into_owned()
                });
            }
            Component::RootDir => parts.push("/".to_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !parts.is_empty() {
                    parts.pop();
                } else {
                    return Vec::new();
                }
            }
            Component::Normal(s) => {
                let text = s.to_string_lossy();
                parts.push(if cfg!(windows) {
                    text.to_ascii_lowercase()
                } else {
                    text.into_owned()
                });
            }
        }
    }
    parts
}

/// Create (or reuse) an isolated git worktree according to `spec`.
pub fn create_worktree(spec: &WorktreeSpec<'_>) -> Result<WorktreeInfo, String> {
    validate_branch_name(spec.branch)?;
    if spec.base_ref.trim().is_empty() || spec.base_ref.starts_with('-') {
        return Err(format!("invalid base_ref '{}'", spec.base_ref));
    }

    let root = repo_root(spec.source_cwd)?;
    let commit = head_commit(&root)?;
    let base_branch = current_branch(&root);

    fs::create_dir_all(spec.worktrees_root).map_err(|err| {
        format!(
            "failed to create worktrees directory {}: {err}",
            spec.worktrees_root.display()
        )
    })?;

    let wt_path = validate_worktree_dir(spec.worktrees_root, spec.dir_name)?;
    let wt_str = strip_windows_verbatim_prefix(&wt_path);

    if wt_path.exists() {
        if spec.reuse_existing
            && git_stdout(&wt_path, &["rev-parse", "--is-inside-work-tree"]).is_ok()
        {
            return Ok(WorktreeInfo {
                repo_root: root,
                path: clean_path_buf(&wt_path),
                branch: spec.branch.to_string(),
                base_branch,
                base_commit: commit,
            });
        }
        let _ = fs::remove_dir_all(&wt_path);
        let _ = prune_worktrees(&root);
    }

    let flag = if spec.reset_branch && branch_exists(&root, spec.branch) {
        "-B"
    } else {
        "-b"
    };

    git_stdout(&root, &["worktree", "add", flag, spec.branch, &wt_str, spec.base_ref])
        .map_err(|err| format!("git worktree add failed: {err}"))?;

    Ok(WorktreeInfo {
        repo_root: root,
        path: clean_path_buf(&wt_path),
        branch: spec.branch.to_string(),
        base_branch,
        base_commit: commit,
    })
}

/// List all worktrees registered with `repo_root` via `git worktree list --porcelain`.
pub fn list_worktrees(repo: &Path) -> Result<Vec<ListedWorktree>, String> {
    let stdout = git_stdout(repo, &["worktree", "list", "--porcelain"])?;
    Ok(parse_worktree_list_porcelain(&stdout))
}

/// Pure parser for `git worktree list --porcelain` stdout.
pub fn parse_worktree_list_porcelain(output: &str) -> Vec<ListedWorktree> {
    let mut entries = Vec::new();
    let mut current: Option<ListedWorktree> = None;

    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            current = Some(ListedWorktree {
                path: PathBuf::from(path.trim()),
                head: None,
                branch: None,
                bare: false,
                detached: false,
                prunable: false,
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        if let Some(head) = line.strip_prefix("HEAD ") {
            entry.head = Some(head.trim().to_string());
        } else if let Some(branch) = line.strip_prefix("branch ") {
            let trimmed = branch.trim();
            entry.branch = Some(
                trimmed
                    .strip_prefix("refs/heads/")
                    .unwrap_or(trimmed)
                    .to_string(),
            );
        } else if line == "bare" {
            entry.bare = true;
        } else if line == "detached" {
            entry.detached = true;
        } else if line == "prunable" || line.starts_with("prunable ") {
            entry.prunable = true;
        }
    }

    if let Some(entry) = current {
        entries.push(entry);
    }
    entries
}

/// Validate that `worktree_path` is a safe removal target strictly inside `worktrees_root`
/// (never equal to `worktrees_root` or `repo_root`, absolute, with no `..` components).
///
/// Pure filesystem/path check with no mutation; safe to call even when the directory
/// no longer exists on disk. Returns the resolved canonical path on success.
pub fn verify_worktree_removal_target(
    worktrees_root: &Path,
    repo_root: &Path,
    worktree_path: &Path,
) -> Result<PathBuf, String> {
    if worktree_path.as_os_str().is_empty() || !worktree_path.is_absolute() {
        return Err(format!(
            "worktree path '{}' must be an absolute non-empty path",
            worktree_path.display()
        ));
    }
    if worktree_path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!(
            "worktree path '{}' contains parent-directory components",
            worktree_path.display()
        ));
    }
    let root = canonical_or_resolve(worktrees_root);
    let repo = canonical_or_resolve(repo_root);
    let target = canonical_or_resolve(worktree_path);
    let (root_key, repo_key, target_key) = (
        normalized_path_key(&root),
        normalized_path_key(&repo),
        normalized_path_key(&target),
    );
    if target_key.is_empty() || root_key.is_empty() || target_key == root_key {
        return Err(format!(
            "worktree path '{}' must not be the worktrees root '{}'",
            target.display(),
            root.display()
        ));
    }
    if target_key == repo_key {
        return Err(format!(
            "refusing to remove main repository directory '{}'",
            repo.display()
        ));
    }
    if !is_path_within(&root, &target) {
        return Err(format!(
            "worktree path '{}' is outside allowed worktrees directory '{}'",
            target.display(),
            root.display()
        ));
    }
    Ok(target)
}

fn canonical_or_resolve(path: &Path) -> PathBuf {
    if path.exists() {
        return clean_path_buf(path);
    }
    let mut missing = Vec::new();
    let mut cur = path;
    loop {
        if cur.exists() {
            let mut base = clean_path_buf(cur);
            for comp in missing.iter().rev() {
                base.push(comp);
            }
            return base;
        }
        match (cur.file_name(), cur.parent()) {
            (Some(name), Some(parent)) => {
                missing.push(name.to_os_string());
                cur = parent;
            }
            _ => return clean_path_buf(path),
        }
    }
}

/// Remove a git worktree and optionally delete its branch according to `opts`.
pub fn remove_worktree(
    repo: &Path,
    worktree_path: &Path,
    branch: Option<&str>,
    opts: &RemoveOptions,
) -> Result<(), String> {
    if normalized_path_key(&canonical_or_resolve(worktree_path))
        == normalized_path_key(&canonical_or_resolve(repo))
    {
        return Err(format!(
            "refusing to remove main repository working directory '{}'",
            worktree_path.display()
        ));
    }
    let wt_str = strip_windows_verbatim_prefix(worktree_path);
    if worktree_path.exists() {
        let args: Vec<&str> = if opts.force {
            vec!["worktree", "remove", "--force", &wt_str]
        } else {
            vec!["worktree", "remove", &wt_str]
        };
        let remove = run_git(repo, &args)?;
        if !remove.status.success() {
            if opts.force {
                fs::remove_dir_all(worktree_path).map_err(|err| {
                    format!(
                        "git worktree remove failed and fallback removal of directory '{}' failed: {err}; branch was not deleted",
                        worktree_path.display()
                    )
                })?;
                let _ = prune_worktrees(repo);
            } else {
                let stderr = String::from_utf8_lossy(&remove.stderr).trim().to_string();
                return Err(if stderr.is_empty() {
                    format!("git worktree remove failed for {}", worktree_path.display())
                } else {
                    stderr
                });
            }
        }
    } else {
        let _ = prune_worktrees(repo);
    }

    if worktree_path.exists() {
        return Err(format!(
            "worktree directory '{}' still exists after removal; branch was not deleted",
            worktree_path.display()
        ));
    }

    if opts.delete_branch {
        if let Some(br) = branch.map(str::trim).filter(|s| !s.is_empty()) {
            let prefix_ok = opts.allowed_branch_prefixes.is_empty()
                || opts
                    .allowed_branch_prefixes
                    .iter()
                    .any(|prefix| br.starts_with(prefix.as_str()));
            if prefix_ok && validate_branch_name(br).is_ok() && branch_exists(repo, br) {
                let flag = if opts.force { "-D" } else { "-d" };
                let del = run_git(repo, &["branch", flag, br])?;
                if !del.status.success() {
                    let stderr = String::from_utf8_lossy(&del.stderr).trim().to_string();
                    return Err(format!(
                        "worktree directory removed, but deleting branch '{br}' failed: {stderr}"
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Run `git worktree prune` in `repo`.
pub fn prune_worktrees(repo: &Path) -> Result<(), String> {
    git_stdout(repo, &["worktree", "prune"]).map(|_| ())
}

/// Remove unmanaged/orphan worktree directories sitting directly under `worktrees_root`
/// whose paths are not listed in `keep_paths`.
///
/// Only deletes branches matching `allowed_branch_prefixes` so user branches can never
/// be removed. Returns the number of directories cleaned up.
pub fn cleanup_orphan_worktrees(
    repo: &Path,
    worktrees_root: &Path,
    keep_paths: &[PathBuf],
    allowed_branch_prefixes: &[&str],
) -> usize {
    if !worktrees_root.exists() {
        return 0;
    }

    let keep_norm: HashSet<String> = keep_paths
        .iter()
        .map(|p| normalized_path_key(&clean_path_buf(p)))
        .collect();

    let Ok(entries) = fs::read_dir(worktrees_root) else {
        return 0;
    };

    let opts = RemoveOptions {
        force: true,
        delete_branch: !allowed_branch_prefixes.is_empty(),
        allowed_branch_prefixes: allowed_branch_prefixes
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    };

    let mut cleaned = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() || !is_path_within(worktrees_root, &path) {
            continue;
        }
        let key = normalized_path_key(&clean_path_buf(&path));
        if keep_norm.contains(&key) {
            continue;
        }
        let branch = current_branch(&path);
        if remove_worktree(repo, &path, branch.as_deref(), &opts).is_ok() {
            cleaned += 1;
        }
    }
    cleaned
}

fn normalized_path_key(path: &Path) -> String {
    let text = strip_windows_verbatim_prefix(path).replace('\\', "/");
    if cfg!(windows) {
        text.to_ascii_lowercase()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-git-worktree-test-{}-{tag}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn init_git_repo(tag: &str) -> PathBuf {
        let dir = temp_dir(tag);
        git_stdout(&dir, &["init"]).unwrap();
        git_stdout(&dir, &["config", "user.name", "MT Test"]).unwrap();
        git_stdout(&dir, &["config", "user.email", "test@multiterminals.local"]).unwrap();
        fs::write(dir.join("README.md"), b"hello\n").unwrap();
        git_stdout(&dir, &["add", "README.md"]).unwrap();
        git_stdout(&dir, &["commit", "-m", "initial"]).unwrap();
        dir
    }

    #[test]
    fn branch_normalization_and_validation_reject_unsafe_refs() {
        assert_eq!(normalize_branch_segment("  Feature / 123  ", "run", 32), "Feature-123");
        assert_eq!(normalize_branch_segment("..foo..bar.lock", "run", 32), "foo.bar");
        assert_eq!(normalize_branch_segment("///", "fallback", 16), "fallback");

        let branch = normalize_branch_name("mt-wf", &["run_01", "step A"]).unwrap();
        assert_eq!(branch, "mt-wf/run_01/step-A");

        for valid in ["mt-worker/w1", "mt-wf/r1/step-2", "feat/v1.0_rc1"] {
            assert!(validate_branch_name(valid).is_ok(), "should accept {valid}");
        }
        for bad in [
            "",
            "-evil-flag",
            "/leading",
            "trailing/",
            "trailing.",
            "a..b",
            "a@{0}",
            "a//b",
            "has space",
            "bad~1",
            "bad^2",
            "bad:ref",
            "bad?glob",
            "bad*glob",
            "bad[0]",
            r"bad\slash",
            "mt-wf/.hidden",
            "mt-wf/foo.lock",
            "@",
        ] {
            assert!(validate_branch_name(bad).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn worktree_dir_validation_blocks_traversal_and_reserved_names() {
        let root = temp_dir("dir-validate");
        let ok = validate_worktree_dir(&root, "worker_01-a").unwrap();
        assert_eq!(ok, root.join("worker_01-a"));
        assert!(is_path_within(&root, &ok));

        for bad in [
            "",
            " ",
            " lead",
            "trail ",
            ".",
            "..",
            "../escape",
            "a/b",
            r"a\b",
            "CON",
            "nul.txt",
            "com1",
            "name.",
            "has\0null",
        ] {
            assert!(
                validate_worktree_dir(&root, bad).is_err(),
                "should reject dir name {bad:?}"
            );
        }

        assert!(!is_path_within(&root, &root.join("..").join("outside")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn porcelain_parser_reads_multiple_worktree_states() {
        let sample = "\
worktree /repo/main
HEAD 1111111111111111111111111111111111111111
branch refs/heads/main

worktree /repo/wt-detached
HEAD 2222222222222222222222222222222222222222
detached

worktree /repo/wt-stale
HEAD 3333333333333333333333333333333333333333
branch refs/heads/mt-worker/old
prunable gitdir file points to non-existent location
";
        let list = parse_worktree_list_porcelain(sample);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].branch.as_deref(), Some("main"));
        assert!(!list[0].detached);
        assert!(list[1].detached);
        assert_eq!(list[1].branch, None);
        assert!(list[2].prunable);
        assert_eq!(list[2].branch.as_deref(), Some("mt-worker/old"));
    }

    #[test]
    fn worktree_lifecycle_create_list_reuse_remove_and_orphan_cleanup() {
        let repo = init_git_repo("lifecycle-repo");
        let wt_root = temp_dir("lifecycle-wts");

        let spec = WorktreeSpec {
            source_cwd: &repo,
            worktrees_root: &wt_root,
            dir_name: "step-1",
            branch: "mt-wf/run1/step-1",
            base_ref: "HEAD",
            reuse_existing: true,
            reset_branch: true,
        };
        let created = create_worktree(&spec).unwrap();
        assert!(created.path.exists());
        assert_eq!(created.branch, "mt-wf/run1/step-1");
        assert!(branch_exists(&created.repo_root, "mt-wf/run1/step-1"));

        // Listed worktrees include both main repo and the created worktree.
        let listed = list_worktrees(&created.repo_root).unwrap();
        assert!(listed.len() >= 2);
        assert!(listed
            .iter()
            .any(|w| w.branch.as_deref() == Some("mt-wf/run1/step-1")));

        // Reusing an existing valid worktree returns cleanly.
        let reused = create_worktree(&spec).unwrap();
        assert_eq!(reused.path, created.path);

        // Create a second worktree on a non-managed branch prefix to verify branch protection.
        let protected_spec = WorktreeSpec::new(&repo, &wt_root, "user-wt", "feature/keep-me");
        let protected = create_worktree(&protected_spec).unwrap();

        // Remove `protected` with prefix guard `mt-wf/` -> directory removed, user branch preserved!
        remove_worktree(
            &protected.repo_root,
            &protected.path,
            Some(&protected.branch),
            &RemoveOptions {
                force: true,
                delete_branch: true,
                allowed_branch_prefixes: vec!["mt-wf/".into()],
            },
        )
        .unwrap();
        assert!(!protected.path.exists());
        assert!(
            branch_exists(&protected.repo_root, "feature/keep-me"),
            "branch outside allowed prefix must not be deleted"
        );

        // Orphan cleanup keeps nothing and cleans `step-1` plus its `mt-wf/` branch.
        let cleaned = cleanup_orphan_worktrees(
            &created.repo_root,
            &wt_root,
            &[],
            &["mt-wf/"],
        );
        assert_eq!(cleaned, 1);
        assert!(!created.path.exists());
        assert!(!branch_exists(&created.repo_root, "mt-wf/run1/step-1"));

        prune_worktrees(&created.repo_root).unwrap();

        let _ = fs::remove_dir_all(&wt_root);
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn verify_removal_target_rejects_outside_root_and_main_repo() {
        let wt_root = temp_dir("verify-wt-root");
        let other_root = temp_dir("verify-other-root");
        fs::create_dir_all(&wt_root).unwrap();
        let inside = wt_root.join("wrk-1");
        fs::create_dir_all(&inside).unwrap();
        let outside = other_root.join("important");
        fs::create_dir_all(&outside).unwrap();

        assert!(verify_worktree_removal_target(&wt_root, &other_root, &inside).is_ok());
        assert!(verify_worktree_removal_target(&wt_root, &outside, &outside).is_err());
        assert!(verify_worktree_removal_target(&wt_root, &wt_root, &wt_root).is_err());
        assert!(verify_worktree_removal_target(&wt_root, &inside, &wt_root).is_err());
        assert!(verify_worktree_removal_target(&wt_root, &outside, Path::new("relative")).is_err());
        assert!(verify_worktree_removal_target(
            &wt_root,
            &outside,
            &wt_root.join("..").join("outside"),
        )
        .is_err());
        // Non-existent child directly under worktrees_root is fine for stale cleanup.
        assert!(verify_worktree_removal_target(&wt_root, &outside, &wt_root.join("wrk-gone")).is_ok());

        let _ = fs::remove_dir_all(&wt_root);
        let _ = fs::remove_dir_all(&other_root);
    }

    #[cfg(windows)]
    #[test]
    fn remove_worktree_fallback_failure_keeps_branch_and_reports_err() {
        let repo = init_git_repo("remove-fail-repo");
        let wt_root = temp_dir("remove-fail-wts");
        let spec = WorktreeSpec {
            source_cwd: &repo,
            worktrees_root: &wt_root,
            dir_name: "locked-step",
            branch: "mt-worker/locked-step",
            base_ref: "HEAD",
            reuse_existing: true,
            reset_branch: true,
        };
        let created = create_worktree(&spec).unwrap();

        // A process whose current directory is inside the worktree blocks both
        // `git worktree remove` and `remove_dir_all` on Windows.
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 30 127.0.0.1 >NUL"])
            .current_dir(&created.path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));

        let opts = RemoveOptions {
            force: true,
            delete_branch: true,
            allowed_branch_prefixes: vec!["mt-worker/".into()],
        };
        let res = remove_worktree(&repo, &created.path, Some(&created.branch), &opts);
        let branch_survived = branch_exists(&repo, &created.branch);

        let _ = child.kill();
        let _ = child.wait();

        assert!(res.is_err(), "removal must report Err when directory cannot be removed: {res:?}");
        assert!(branch_survived, "branch must not be deleted while worktree dir still exists");

        let _ = fs::remove_dir_all(&wt_root);
        let _ = fs::remove_dir_all(&repo);
    }
}
