//! Transactional worktree merge engine with per-repository in-process locking.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use mt_host::git_worktree::{clean_path_buf, current_branch, strip_windows_verbatim_prefix};

use crate::git::{run_git_bounded, GitCommandOutput};
use crate::lock::LockOrRecover;
use crate::orchestration::{require_global, OrchestrationService};

use super::snapshot::split_nul_tokens;
use super::{MergeOutcome, MergeStrategy, WorktreeMergeRequest};

const GIT_MERGE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_MERGE_OUTPUT_BYTES: usize = 512 * 1024;
const MAX_DIRTY_FILES_REPORTED: usize = 5;

static REPO_LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();

fn repo_lock(repo_root: &Path) -> Arc<Mutex<()>> {
    let text = strip_windows_verbatim_prefix(&clean_path_buf(repo_root)).replace('\\', "/");
    let key = if cfg!(windows) { text.to_ascii_lowercase() } else { text };
    let table = REPO_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = table.lock_or_recover();
    Arc::clone(map.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
}

/// Merge a worker's isolated worktree back into its main repository using the global service.
pub fn merge_worktree(req: &WorktreeMergeRequest) -> Result<MergeOutcome, String> {
    merge_worktree_with_service(require_global()?.as_ref(), req)
}

/// Transactional merge executed against a specific [`OrchestrationService`].
pub fn merge_worktree_with_service(
    service: &OrchestrationService,
    req: &WorktreeMergeRequest,
) -> Result<MergeOutcome, String> {
    let (title, wt) = service.read_worker_worktree(
        &req.worker_id,
        Some("wait for it to finish or stop it before merging"),
    )?;
    if wt.cleaned {
        return Err(format!("worktree for worker {} has already been cleaned", req.worker_id));
    }

    let (repo_root, wt_path) = (PathBuf::from(&wt.repo_root), PathBuf::from(&wt.path));
    if !wt_path.exists() {
        return Err(format!("worktree directory no longer exists: {}", wt.path));
    }
    if !repo_root.exists() {
        return Err(format!("main repository directory does not exist: {}", wt.repo_root));
    }

    let lock = repo_lock(&repo_root);
    let _repo_guard = lock.lock_or_recover();

    if let Some(state) = detect_in_progress_state(&repo_root)? {
        return Ok(MergeOutcome::RepoMergeInProgress {
            state: state.to_string(),
            message: format!(
                "Main repository already has a {state} in progress; finish or abort it manually before merging."
            ),
        });
    }

    let main_dirty = inspect_dirty_status(&repo_root)?;
    if !main_dirty.tracked.is_empty() {
        let total = main_dirty.tracked.len();
        let files = main_dirty
            .tracked
            .into_iter()
            .take(MAX_DIRTY_FILES_REPORTED)
            .collect();
        return Ok(MergeOutcome::DirtyMainRepo {
            files,
            total,
            message: "Main repository has uncommitted changes; commit or stash them before merging.".into(),
        });
    }
    let unrelated_untracked_count = if !main_dirty.untracked.is_empty() {
        let incoming = collect_incoming_paths(&wt_path, &wt.base_commit)?;
        let conflicting = untracked_conflicts_with_incoming(&main_dirty.untracked, &incoming);
        if !conflicting.is_empty() {
            let total = conflicting.len();
            let files = conflicting
                .into_iter()
                .take(MAX_DIRTY_FILES_REPORTED)
                .collect();
            return Ok(MergeOutcome::DirtyMainRepo {
                files,
                total,
                message: "Main repository has untracked file(s) that would be overwritten by this merge; move or remove them before merging.".into(),
            });
        }
        main_dirty.untracked.len()
    } else {
        0
    };

    let actual_branch = current_branch(&repo_root).unwrap_or_else(|| "HEAD".to_string());
    if let Some(expected) = wt.base_branch.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
        if actual_branch != expected && !req.allow_branch_mismatch {
            return Ok(MergeOutcome::BranchMismatch {
                expected: expected.to_string(),
                actual: actual_branch.clone(),
                message: format!(
                    "Main repository is on branch '{actual_branch}', expected '{expected}'. Switch branches or allow branch mismatch to continue."
                ),
            });
        }
    }

    let custom_msg = req
        .commit_message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let commit_msg = custom_msg
        .map(str::to_string)
        .unwrap_or_else(|| format!("chore(worker): {title} ({})", req.worker_id));
    let mut auto_committed = false;
    if inspect_dirty_status(&wt_path)?.has_any() {
        run_git_ok(&wt_path, &["add", "-A"], "stage worker changes")?;
        run_git_ok(
            &wt_path,
            &[
                "-c", "user.name=MultiTerminals Worker",
                "-c", "user.email=worker@multiterminals.local",
                "commit", "-m", &commit_msg,
            ],
            "commit worker changes before merge",
        )?;
        auto_committed = true;
    }

    let wt_head = git_rev_parse_head(&wt_path)?;
    let ahead = rev_list_count(&repo_root, &format!("HEAD..{}", wt.branch))?;
    let range_count = rev_list_count(&wt_path, &format!("{}..{wt_head}", wt.base_commit))?;
    let effective_commits = match req.strategy {
        MergeStrategy::CherryPick => range_count.min(ahead),
        MergeStrategy::MergeNoFf | MergeStrategy::SquashMerge => ahead,
    };
    if effective_commits == 0 {
        return Ok(MergeOutcome::NothingToMerge {
            message: format!("Worker branch {} has no new changes ahead of HEAD.", wt.branch),
        });
    }

    let orig_head = git_rev_parse_head(&repo_root)?;
    match req.strategy {
        MergeStrategy::MergeNoFf => {
            let out = if let Some(msg) = custom_msg {
                git_merge_cmd(&repo_root, &["merge", "--no-ff", "-m", msg, &wt.branch])?
            } else {
                git_merge_cmd(&repo_root, &["merge", "--no-ff", "--no-edit", &wt.branch])?
            };
            if !out.success {
                return rollback_conflict(&repo_root, &orig_head, &["merge", "--abort"], "Merge", &out);
            }
        }
        MergeStrategy::SquashMerge => {
            let out = git_merge_cmd(&repo_root, &["merge", "--squash", &wt.branch])?;
            if !out.success {
                return rollback_conflict(&repo_root, &orig_head, &["reset", "--merge"], "Squash merge", &out);
            }
            if git_merge_cmd(&repo_root, &["diff", "--cached", "--quiet"])?.success {
                let _ = git_merge_cmd(&repo_root, &["reset", "--merge"]);
                return Ok(MergeOutcome::NothingToMerge {
                    message: format!("Squash merge of {} produced no changes relative to HEAD.", wt.branch),
                });
            }
            if let Err(err) = commit_in_repo(&repo_root, &commit_msg) {
                let _ = git_merge_cmd(&repo_root, &["reset", "--merge"]);
                verify_head_unchanged(&repo_root, &orig_head)?;
                return Err(format!("squash commit failed and was rolled back: {err}"));
            }
        }
        MergeStrategy::CherryPick => {
            let range = format!("{}..{wt_head}", wt.base_commit);
            let out = git_merge_cmd(&repo_root, &["cherry-pick", &range])?;
            if !out.success {
                return rollback_conflict(&repo_root, &orig_head, &["cherry-pick", "--abort"], "Cherry-pick", &out);
            }
        }
    }

    let new_head = git_rev_parse_head(&repo_root)?;
    service.mark_worktree_merged(&req.worker_id)?;
    let cleaned = if req.auto_clean {
        service.worktree_clean(&req.worker_id, false)?;
        true
    } else {
        false
    };

    let strategy_label = match req.strategy {
        MergeStrategy::MergeNoFf => "Merged (--no-ff)",
        MergeStrategy::SquashMerge => "Squash-merged",
        MergeStrategy::CherryPick => "Cherry-picked",
    };
    Ok(MergeOutcome::Merged {
        strategy: req.strategy,
        commit: new_head,
        commit_count: effective_commits,
        auto_committed,
        cleaned,
        message: format!("{strategy_label} {} ({effective_commits} commit(s)) into {actual_branch}.", wt.branch),
        warning: (unrelated_untracked_count > 0).then(|| {
            format!(
                "Main repository has {unrelated_untracked_count} unrelated untracked item(s) that were left untouched."
            )
        }),
    })
}

fn rollback_conflict(
    repo_root: &Path,
    orig_head: &str,
    abort_args: &[&str],
    op: &str,
    out: &GitCommandOutput,
) -> Result<MergeOutcome, String> {
    let conflicts = collect_conflicts(repo_root);
    let _ = git_merge_cmd(repo_root, abort_args);
    verify_head_unchanged(repo_root, orig_head)?;
    let detail = out.error_detail(op);
    let message = if !conflicts.is_empty() {
        format!("{op} conflicted on {} file(s) and was aborted to keep the main repository clean.", conflicts.len())
    } else if !detail.trim().is_empty() {
        format!("{op} failed and was aborted: {}", detail.trim())
    } else {
        format!("{op} failed and was aborted to keep the main repository clean.")
    };
    Ok(MergeOutcome::Conflicts { files: conflicts, message })
}

fn detect_in_progress_state(repo_root: &Path) -> Result<Option<&'static str>, String> {
    let raw = run_git_ok(repo_root, &["rev-parse", "--git-dir"], "rev-parse --git-dir")?;
    let p = Path::new(raw.trim());
    let git_dir = if p.is_absolute() { p.to_path_buf() } else { repo_root.join(p) };
    if git_dir.join("MERGE_HEAD").exists() {
        Ok(Some("merge"))
    } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
        Ok(Some("cherry-pick"))
    } else if git_dir.join("REBASE_HEAD").exists()
        || git_dir.join("rebase-merge").exists()
        || git_dir.join("rebase-apply").exists()
    {
        Ok(Some("rebase"))
    } else {
        Ok(None)
    }
}

struct DirtyStatus {
    tracked: Vec<String>,
    untracked: Vec<String>,
}

impl DirtyStatus {
    fn has_any(&self) -> bool {
        !self.tracked.is_empty() || !self.untracked.is_empty()
    }
}

pub(crate) fn list_untracked_files_bounded(cwd: &Path, limit: usize) -> (Vec<String>, usize) {
    let Ok(status) = inspect_dirty_status(cwd) else {
        return (Vec::new(), 0);
    };
    let total = status.untracked.len();
    let files = status.untracked.into_iter().take(limit).collect();
    (files, total)
}

fn inspect_dirty_status(cwd: &Path) -> Result<DirtyStatus, String> {
    let out = git_merge_cmd(cwd, &["status", "--porcelain=v1", "-z"])?;
    if !out.success {
        return Err(out.error_detail("status"));
    }
    let tokens = split_nul_tokens(&out.stdout);
    let (mut tracked, mut untracked, mut i) = (Vec::new(), Vec::new(), 0usize);
    while i < tokens.len() {
        let entry = &tokens[i];
        if entry.len() >= 4 {
            let (x, y) = (entry.as_bytes()[0] as char, entry.as_bytes()[1] as char);
            if !(x == '!' && y == '!') {
                let path = entry[3..].to_string();
                if x == '?' && y == '?' {
                    untracked.push(path);
                } else {
                    tracked.push(path);
                    if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
                        i += 1;
                    }
                }
            }
        }
        i += 1;
    }
    Ok(DirtyStatus { tracked, untracked })
}

fn collect_incoming_paths(wt_path: &Path, base_commit: &str) -> Result<Vec<String>, String> {
    let out = git_merge_cmd(wt_path, &["diff", "--name-only", "-z", base_commit])?;
    if !out.success {
        return Err(out.error_detail("diff --name-only"));
    }
    let mut paths: Vec<String> = split_nul_tokens(&out.stdout)
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
    let wt_dirty = inspect_dirty_status(wt_path)?;
    for path in wt_dirty.untracked {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    Ok(paths)
}

fn untracked_conflicts_with_incoming(untracked: &[String], incoming: &[String]) -> Vec<String> {
    untracked
        .iter()
        .filter(|u| incoming.iter().any(|inc| paths_overlap(u, inc)))
        .cloned()
        .collect()
}

fn paths_overlap(a: &str, b: &str) -> bool {
    let a_norm = a.trim_end_matches('/');
    let b_norm = b.trim_end_matches('/');
    if a_norm.is_empty() || b_norm.is_empty() {
        return false;
    }
    a_norm == b_norm
        || b_norm
            .strip_prefix(a_norm)
            .is_some_and(|rest| rest.starts_with('/'))
        || a_norm
            .strip_prefix(b_norm)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn collect_conflicts(repo_root: &Path) -> Vec<String> {
    git_merge_cmd(repo_root, &["diff", "--name-only", "--diff-filter=U", "-z"])
        .ok()
        .filter(|o| o.success)
        .map(|o| split_nul_tokens(&o.stdout).into_iter().filter(|s| !s.is_empty()).collect())
        .unwrap_or_default()
}

fn git_rev_parse_head(cwd: &Path) -> Result<String, String> {
    let sha = run_git_ok(cwd, &["rev-parse", "HEAD"], "rev-parse HEAD")?.trim().to_string();
    if sha.is_empty() {
        return Err("git rev-parse HEAD returned empty output".into());
    }
    Ok(sha)
}

fn verify_head_unchanged(repo_root: &Path, orig_head: &str) -> Result<(), String> {
    let cur = git_rev_parse_head(repo_root)?;
    if cur != orig_head {
        return Err(format!("merge rollback invariant violated: HEAD moved from {orig_head} to {cur}"));
    }
    Ok(())
}

fn rev_list_count(cwd: &Path, range: &str) -> Result<usize, String> {
    let out = run_git_ok(cwd, &["rev-list", "--count", range], "rev-list --count")?;
    out.trim().parse().map_err(|err| format!("invalid rev-list count '{}': {err}", out.trim()))
}

fn commit_in_repo(repo_root: &Path, message: &str) -> Result<(), String> {
    let has = |key: &str| {
        git_merge_cmd(repo_root, &["config", "--get", key])
            .is_ok_and(|o| o.success && !o.stdout_lossy().trim().is_empty())
    };
    if has("user.name") && has("user.email") {
        run_git_ok(repo_root, &["commit", "-m", message], "commit")?;
    } else {
        run_git_ok(
            repo_root,
            &[
                "-c", "user.name=MultiTerminals Worker",
                "-c", "user.email=worker@multiterminals.local",
                "commit", "-m", message,
            ],
            "commit",
        )?;
    }
    Ok(())
}

fn git_merge_cmd(cwd: &Path, args: &[&str]) -> Result<GitCommandOutput, String> {
    run_git_bounded(cwd, args, GIT_MERGE_TIMEOUT, MAX_MERGE_OUTPUT_BYTES)
}

fn run_git_ok(cwd: &Path, args: &[&str], label: &str) -> Result<String, String> {
    let out = git_merge_cmd(cwd, args)?;
    if !out.success {
        return Err(format!("failed to {label}: {}", out.error_detail(label)));
    }
    Ok(out.stdout_lossy())
}
