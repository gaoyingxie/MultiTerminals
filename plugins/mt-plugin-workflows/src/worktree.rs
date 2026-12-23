//! Isolated git worktree management for parallel workflow steps (M2).
//!
//! Delegates core git worktree lifecycle, branch safety validation, and orphan
//! cleanup to [`mt_host::git_worktree`], adding workflow-specific diff inspection
//! and safe `--no-ff` merge with automatic conflict abort.

use std::fs;
use std::path::{Path, PathBuf};

use mt_host::git_worktree::{self, RemoveOptions, WorktreeSpec};

use crate::types::{WorkflowStepWorktree, WorkflowWorktreeDiff, WorkflowWorktreeMergeResult};

const MAX_WORKTREE_DIFF_BYTES: usize = 128 * 1024;
const WORKTREE_BRANCH_PREFIX: &str = "mt-wf/";

fn git_rev_count(cwd: &Path, range: &str) -> usize {
    git_worktree::git_stdout(cwd, &["rev-list", "--count", range])
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// Create (or reuse) an isolated git worktree for a workflow step under
/// `<worktrees_dir>/<step_id>` on branch `mt-wf/<run_slug>/<step_id>`.
pub fn create_step_worktree(
    source_cwd: &str,
    worktrees_dir: &Path,
    run_id: &str,
    step_id: &str,
) -> Result<WorkflowStepWorktree, String> {
    let run_slug = git_worktree::normalize_branch_segment(
        run_id.strip_prefix("wfr_").unwrap_or(run_id),
        "run",
        24,
    );
    let branch = git_worktree::normalize_branch_name("mt-wf", &[&run_slug, step_id])?;
    let mut spec = WorktreeSpec::new(Path::new(source_cwd), worktrees_dir, step_id, &branch);
    spec.reuse_existing = true;
    spec.reset_branch = true;
    let info = git_worktree::create_worktree(&spec)?;
    Ok(WorkflowStepWorktree {
        repo_root: git_worktree::strip_windows_verbatim_prefix(&info.repo_root),
        path: git_worktree::strip_windows_verbatim_prefix(&info.path),
        branch: info.branch,
        base_branch: info.base_branch,
        base_commit: info.base_commit,
        merged: false,
        cleaned: false,
    })
}

/// Produce a non-destructive diff snapshot (committed + uncommitted + untracked)
/// for a step's isolated git worktree against its base commit.
pub fn diff_step_worktree(
    run_id: &str,
    step_id: &str,
    wt: &WorkflowStepWorktree,
) -> Result<WorkflowWorktreeDiff, String> {
    let wt_path = Path::new(&wt.path);
    if !wt_path.exists() {
        return Err(format!("worktree directory no longer exists: {}", wt.path));
    }

    let has_uncommitted = !git_worktree::git_stdout(wt_path, &["status", "--porcelain"])?.trim().is_empty();
    let commit_count = git_rev_count(wt_path, &format!("{}..HEAD", wt.base_commit));

    let mut changed_files: Vec<String> = Vec::new();
    let mut push_unique = |path: &str| {
        let p = path.trim();
        if !p.is_empty() && !changed_files.iter().any(|e| e == p) {
            changed_files.push(p.to_string());
        }
    };
    if let Ok(names) = git_worktree::git_stdout(wt_path, &["diff", "--name-only", &wt.base_commit]) {
        names.lines().for_each(&mut push_unique);
    }

    let mut untracked = Vec::new();
    if let Ok(out) = git_worktree::git_stdout(wt_path, &["ls-files", "--others", "--exclude-standard"]) {
        for line in out.lines().map(str::trim).filter(|s| !s.is_empty()) {
            push_unique(line);
            untracked.push(line.to_string());
        }
    }

    let mut stat = git_worktree::git_stdout(wt_path, &["diff", "--stat", &wt.base_commit])
        .unwrap_or_default()
        .trim_end()
        .to_string();
    if !untracked.is_empty() {
        if !stat.is_empty() { stat.push('\n'); }
        stat.push_str(&format!("Untracked files ({}): {}", untracked.len(), untracked.join(", ")));
    }

    let mut diff = git_worktree::git_stdout(wt_path, &["diff", &wt.base_commit]).unwrap_or_default();
    for file in &untracked {
        if diff.len() >= MAX_WORKTREE_DIFF_BYTES { break; }
        if let Ok(bytes) = fs::read(wt_path.join(file)) {
            diff.push_str(&format!("\ndiff --git a/{file} b/{file}\nnew file\n--- /dev/null\n+++ b/{file}\n"));
            for line in String::from_utf8_lossy(&bytes).lines().take(200) {
                diff.push('+');
                diff.push_str(line);
                diff.push('\n');
            }
        }
    }

    let truncated = diff.len() > MAX_WORKTREE_DIFF_BYTES;
    if truncated {
        let mut end = MAX_WORKTREE_DIFF_BYTES;
        while end > 0 && !diff.is_char_boundary(end) { end -= 1; }
        diff.truncate(end);
        diff.push_str("\n… [diff truncated at 128 KB]");
    }

    Ok(WorkflowWorktreeDiff {
        run_id: run_id.to_string(),
        step_id: step_id.to_string(),
        branch: wt.branch.clone(),
        worktree_path: wt.path.clone(),
        repo_root: wt.repo_root.clone(),
        base_commit: wt.base_commit.clone(),
        changed_files,
        stat,
        diff,
        truncated,
        has_uncommitted,
        commit_count,
        merged: wt.merged,
        cleaned: wt.cleaned,
    })
}

/// Merge a step's isolated worktree branch into the main repository's current branch
/// using `--no-ff`. Refuses if the main repository is dirty, auto-commits uncommitted
/// worktree edits onto the temporary branch, and aborts on any conflict.
pub fn merge_step_worktree(
    run_id: &str,
    step_id: &str,
    step_title: &str,
    wt: &WorkflowStepWorktree,
) -> Result<WorkflowWorktreeMergeResult, String> {
    let (wt_path, repo_root) = (Path::new(&wt.path), Path::new(&wt.repo_root));
    if !wt_path.exists() {
        return Err(format!("worktree directory no longer exists: {}", wt.path));
    }
    let outcome = |merged, strategy: &str, message: String, conflicts: Vec<String>| {
        Ok(WorkflowWorktreeMergeResult {
            run_id: run_id.to_string(),
            step_id: step_id.to_string(),
            branch: wt.branch.clone(),
            merged,
            strategy: strategy.to_string(),
            message,
            conflicts,
        })
    };

    if !git_worktree::git_stdout(repo_root, &["status", "--porcelain"])?.trim().is_empty() {
        return outcome(
            false,
            "dirty-repo",
            "Main repository has uncommitted changes; commit or stash them before merging this workflow branch.".into(),
            Vec::new(),
        );
    }

    if !git_worktree::git_stdout(wt_path, &["status", "--porcelain"])?.trim().is_empty() {
        git_worktree::git_stdout(wt_path, &["add", "-A"])
            .map_err(|e| format!("failed to stage workflow step changes: {e}"))?;
        let commit_msg = format!("chore(workflow): {step_title} ({run_id}/{step_id})");
        git_worktree::git_stdout(
            wt_path,
            &["-c", "user.name=MultiTerminals Workflow", "-c", "user.email=workflow@multiterminals.local", "commit", "-m", &commit_msg],
        )
        .map_err(|e| format!("failed to commit workflow step changes before merge: {e}"))?;
    }

    let ahead = git_rev_count(repo_root, &format!("HEAD..{}", wt.branch));
    if ahead == 0 {
        return outcome(
            true,
            "nothing-to-merge",
            format!("Branch {} has no new commits ahead of HEAD.", wt.branch),
            Vec::new(),
        );
    }

    let merge_out = git_worktree::run_git(repo_root, &["merge", "--no-ff", "--no-edit", &wt.branch])?;
    if merge_out.status.success() {
        return outcome(
            true,
            "merge-no-ff",
            format!("Merged {} ({ahead} commit(s)) into current branch.", wt.branch),
            Vec::new(),
        );
    }

    let conflicts: Vec<String> = git_worktree::git_stdout(repo_root, &["diff", "--name-only", "--diff-filter=U"])
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    let _ = git_worktree::run_git(repo_root, &["merge", "--abort"]);

    let stderr = String::from_utf8_lossy(&merge_out.stderr).trim().to_string();
    let message = if !conflicts.is_empty() {
        format!("Merge conflicted on {} file(s) and was aborted to keep the main repo clean.", conflicts.len())
    } else if !stderr.is_empty() {
        format!("Merge failed and was aborted: {stderr}")
    } else {
        "Merge failed and was aborted to keep the main repo clean.".to_string()
    };
    outcome(false, "conflict-aborted", message, conflicts)
}

/// Remove a step's git worktree directory and delete its temporary `mt-wf/...` branch.
pub fn cleanup_step_worktree(wt: &WorkflowStepWorktree) -> Result<(), String> {
    let opts = RemoveOptions {
        force: true,
        delete_branch: true,
        allowed_branch_prefixes: vec![WORKTREE_BRANCH_PREFIX.to_string()],
    };
    git_worktree::remove_worktree(Path::new(&wt.repo_root), Path::new(&wt.path), Some(&wt.branch), &opts)
}

/// Clean up any untracked/orphan git worktrees under `<run_dir>/worktrees/` not in `keep_paths`.
pub fn cleanup_orphan_worktrees(repo_root: &Path, worktrees_root: &Path, keep_paths: &[String]) -> usize {
    let keep: Vec<PathBuf> = keep_paths.iter().map(PathBuf::from).collect();
    git_worktree::cleanup_orphan_worktrees(repo_root, worktrees_root, &keep, &[WORKTREE_BRANCH_PREFIX])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_temp_git_repo(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mt-wf-wt-test-{tag}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        git_worktree::git_stdout(&dir, &["init"]).unwrap();
        git_worktree::git_stdout(&dir, &["config", "user.name", "Test User"]).unwrap();
        git_worktree::git_stdout(&dir, &["config", "user.email", "test@example.com"]).unwrap();
        fs::write(dir.join("README.md"), "# Demo\n").unwrap();
        git_worktree::git_stdout(&dir, &["add", "."]).unwrap();
        git_worktree::git_stdout(&dir, &["commit", "-m", "initial"]).unwrap();
        dir
    }

    #[test]
    fn create_diff_merge_and_clean_worktree_end_to_end() {
        let repo = init_temp_git_repo("e2e");
        let wts_dir = repo.parent().unwrap().join(format!(
            "mt-wf-wts-{}",
            repo.file_name().unwrap().to_string_lossy()
        ));

        let wt = create_step_worktree(
            &repo.display().to_string(),
            &wts_dir,
            "wfr_demo1",
            "backend",
        )
        .expect("create worktree");
        assert!(Path::new(&wt.path).exists());
        assert_eq!(wt.branch, "mt-wf/demo1/backend");

        // Edit tracked file + create untracked file in isolated worktree
        fs::write(Path::new(&wt.path).join("README.md"), "# Demo\nBackend change\n").unwrap();
        fs::write(Path::new(&wt.path).join("api.txt"), "GET /health\n").unwrap();

        let snap = diff_step_worktree("wfr_demo1", "backend", &wt).expect("diff");
        assert!(snap.has_uncommitted);
        assert!(snap.changed_files.contains(&"README.md".to_string()));
        assert!(snap.changed_files.contains(&"api.txt".to_string()));
        assert!(snap.diff.contains("+Backend change"));
        assert!(snap.diff.contains("+GET /health"));

        // Merge into main repo
        let merged = merge_step_worktree("wfr_demo1", "backend", "Backend Agent", &wt)
            .expect("merge");
        assert!(merged.merged, "expected clean merge: {:?}", merged);
        assert_eq!(merged.strategy, "merge-no-ff");
        assert!(repo.join("api.txt").exists());
        assert!(fs::read_to_string(repo.join("README.md"))
            .unwrap()
            .contains("Backend change"));

        // Clean up worktree + branch
        cleanup_step_worktree(&wt).expect("cleanup");
        assert!(!Path::new(&wt.path).exists());

        let _ = fs::remove_dir_all(&wts_dir);
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn merge_aborts_cleanly_on_conflict_and_dirty_repo() {
        let repo = init_temp_git_repo("conflict");
        let wts_dir = repo.parent().unwrap().join(format!(
            "mt-wf-wts-{}",
            repo.file_name().unwrap().to_string_lossy()
        ));

        let wt = create_step_worktree(
            &repo.display().to_string(),
            &wts_dir,
            "wfr_demo2",
            "frontend",
        )
        .expect("create worktree");

        // Modify README.md in worktree
        fs::write(Path::new(&wt.path).join("README.md"), "# Frontend version\n").unwrap();

        // Make main repo dirty first -> must refuse without touching anything
        fs::write(repo.join("dirty.tmp"), "wip").unwrap();
        let dirty_res = merge_step_worktree("wfr_demo2", "frontend", "Frontend Agent", &wt)
            .expect("dirty check");
        assert!(!dirty_res.merged);
        assert_eq!(dirty_res.strategy, "dirty-repo");
        fs::remove_file(repo.join("dirty.tmp")).unwrap();

        // Commit conflicting change on main repo -> merge must abort cleanly
        fs::write(repo.join("README.md"), "# Main version\n").unwrap();
        git_worktree::git_stdout(&repo, &["add", "README.md"]).unwrap();
        git_worktree::git_stdout(&repo, &["commit", "-m", "main edit"]).unwrap();

        let conflict_res = merge_step_worktree("wfr_demo2", "frontend", "Frontend Agent", &wt)
            .expect("conflict check");
        assert!(!conflict_res.merged);
        assert_eq!(conflict_res.strategy, "conflict-aborted");
        assert!(conflict_res.conflicts.contains(&"README.md".to_string()));

        // Main repo must remain completely clean after abort
        let status = git_worktree::git_stdout(&repo, &["status", "--porcelain"]).unwrap();
        assert!(status.trim().is_empty());

        cleanup_step_worktree(&wt).expect("cleanup");
        let _ = fs::remove_dir_all(&wts_dir);
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn cleanup_orphan_worktrees_removes_untracked_and_preserves_kept() {
        let repo = init_temp_git_repo("orphan");
        let wts_dir = repo.parent().unwrap().join(format!(
            "mt-wf-wts-{}",
            repo.file_name().unwrap().to_string_lossy()
        ));

        let tracked = create_step_worktree(
            &repo.display().to_string(),
            &wts_dir,
            "wfr_demo3",
            "backend",
        )
        .expect("create tracked worktree");
        let orphan = create_step_worktree(
            &repo.display().to_string(),
            &wts_dir,
            "wfr_demo3",
            "review-merge",
        )
        .expect("create orphan worktree");

        let removed = cleanup_orphan_worktrees(&repo, &wts_dir, std::slice::from_ref(&tracked.path));
        assert_eq!(removed, 1);
        assert!(Path::new(&tracked.path).exists(), "kept worktree must stay");
        assert!(!Path::new(&orphan.path).exists(), "orphan worktree must be removed");

        cleanup_step_worktree(&tracked).expect("cleanup tracked");
        let _ = fs::remove_dir_all(&wts_dir);
        let _ = fs::remove_dir_all(&repo);
    }
}
