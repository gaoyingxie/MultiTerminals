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

const GIT_MERGE_TIMEOUT: Duration = Duration::from_secs(120);
const GIT_READ_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_MERGE_OUTPUT_BYTES: usize = 512 * 1024;
const MAX_DIRTY_FILES_REPORTED: usize = 5;
const MAX_DETAIL_CHARS: usize = 600;
const STATE_PATHS: [&str; 7] = [
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REBASE_HEAD",
    "REVERT_HEAD",
    "rebase-merge",
    "rebase-apply",
    "sequencer/todo",
];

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
    // Fail-fast pre-check outside the lock; authoritative checks run again inside it.
    let (_, pre_wt) = service.read_worker_worktree(
        &req.worker_id,
        Some("wait for it to finish or stop it before merging"),
    )?;
    if pre_wt.cleaned {
        return Err(format!("worktree for worker {} has already been cleaned", req.worker_id));
    }
    let repo_root = PathBuf::from(&pre_wt.repo_root);

    let lock = repo_lock(&repo_root);
    let _repo_guard = lock.lock_or_recover();

    // Re-validate worker liveness and worktree state inside the lock (closes check-then-lock TOCTOU).
    let (title, wt) = service.read_worker_worktree(
        &req.worker_id,
        Some("wait for it to finish or stop it before merging"),
    )?;
    if wt.cleaned {
        return Err(format!("worktree for worker {} has already been cleaned", req.worker_id));
    }
    let (repo_root, wt_path) = (PathBuf::from(&wt.repo_root), PathBuf::from(&wt.path));
    if norm_path_str(&repo_root) != norm_path_str(Path::new(&pre_wt.repo_root)) {
        return Err(format!(
            "worker {} repository changed while waiting for the merge lock; retry",
            req.worker_id
        ));
    }
    if !wt_path.exists() {
        return Err(format!("worktree directory no longer exists: {}", wt.path));
    }
    if !repo_root.exists() {
        return Err(format!("main repository directory does not exist: {}", wt.repo_root));
    }

    if let Some(state) = detect_in_progress_state(&repo_root)? {
        return Ok(MergeOutcome::RepoMergeInProgress {
            state: state.to_string(),
            message: format!(
                "Main repository already has a {state} in progress; finish or abort it manually before merging."
            ),
        });
    }
    let main_unmerged = unmerged_files(&repo_root)?;
    if !main_unmerged.is_empty() {
        return Ok(MergeOutcome::RepoMergeInProgress {
            state: "unmerged-files".to_string(),
            message: format!(
                "Main repository has unresolved unmerged index entries ({}) that must be resolved or reset first.",
                main_unmerged.len()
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

    // Refuse detached HEAD or in-progress git operation inside the worker worktree BEFORE any git add/commit.
    ensure_worktree_safe_to_merge(&wt_path, &wt.branch)?;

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

    let incoming = collect_incoming_paths(&wt_path, &wt.base_commit)?;
    let ignored_conflicts = ignored_untracked_conflicts(&repo_root, &incoming)?;
    if !ignored_conflicts.is_empty() {
        let total = ignored_conflicts.len();
        let files: Vec<String> = ignored_conflicts
            .into_iter()
            .take(MAX_DIRTY_FILES_REPORTED)
            .collect();
        return Ok(MergeOutcome::DirtyMainRepo {
            files: files.clone(),
            total,
            message: format!(
                "Main repository has local ignored file(s) that would be overwritten by this merge (git merge --no-overwrite-ignore does not prevent overwriting ignored untracked files): {}. Move, back up, or remove these ignored file(s) before merging.",
                files.join(", ")
            ),
        });
    }

    let untracked_conflicting = untracked_conflicts_with_incoming(&main_dirty.untracked, &incoming);
    if !untracked_conflicting.is_empty() {
        let total = untracked_conflicting.len();
        let files = untracked_conflicting
            .into_iter()
            .take(MAX_DIRTY_FILES_REPORTED)
            .collect();
        return Ok(MergeOutcome::DirtyMainRepo {
            files,
            total,
            message: "Main repository has untracked file(s) that would be overwritten by this merge; move or remove them before merging.".into(),
        });
    }
    let unrelated_untracked_count = main_dirty.untracked.len();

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
    let recovered_after_error = match req.strategy {
        MergeStrategy::MergeNoFf => {
            let mut args = vec!["-c", "merge.overwriteIgnore=false", "merge", "--no-ff", "--no-overwrite-ignore"];
            if let Some(msg) = custom_msg {
                args.extend_from_slice(&["-m", msg]);
            } else {
                args.push("--no-edit");
            }
            args.push(&wt.branch);
            let out = run_mutating_git(&repo_root, &args);
            match classify_strategy_outcome(&repo_root, &out, &orig_head, &wt.branch, MergeStrategy::MergeNoFf)? {
                StrategyAttempt::Landed { recovered } => recovered,
                StrategyAttempt::Failed(outcome) => return Ok(outcome),
                StrategyAttempt::RolledBackAfterError(msg) => return Err(msg),
            }
        }
        MergeStrategy::SquashMerge => {
            let out = run_mutating_git(
                &repo_root,
                &["-c", "merge.overwriteIgnore=false", "merge", "--squash", "--no-overwrite-ignore", &wt.branch],
            );
            let mut sq_recovered = match classify_strategy_outcome(&repo_root, &out, &orig_head, &wt.branch, MergeStrategy::SquashMerge)? {
                StrategyAttempt::Landed { recovered } => recovered,
                StrategyAttempt::Failed(outcome) => return Ok(outcome),
                StrategyAttempt::RolledBackAfterError(msg) => return Err(msg),
            };
            if staged_tree_is_empty(&repo_root)? {
                reset_squash_or_fail(&repo_root, &orig_head)?;
                return Ok(MergeOutcome::NothingToMerge {
                    message: format!("Squash merge of {} produced no changes relative to HEAD.", wt.branch),
                });
            }
            if let Err(commit_err) = commit_in_repo(&repo_root, &commit_msg) {
                match squash_commit_landed(&repo_root, &orig_head) {
                    Ok(true) => sq_recovered = true,
                    _ => {
                        rollback_and_verify(&repo_root, &orig_head, &["reset", "--merge"]).map_err(|roll_err| {
                            format!(
                                "squash commit failed ({commit_err}) and rollback to {orig_head} could not verify a clean repository: {roll_err}"
                            )
                        })?;
                        return Err(format!(
                            "squash commit failed ({commit_err}); staged changes were rolled back and main repository verified clean at {orig_head}."
                        ));
                    }
                }
            }
            sq_recovered
        }
        MergeStrategy::CherryPick => {
            let range = format!("{}..{wt_head}", wt.base_commit);
            let out = run_mutating_git(&repo_root, &["-c", "merge.overwriteIgnore=false", "cherry-pick", &range]);
            match classify_strategy_outcome(&repo_root, &out, &orig_head, &wt.branch, MergeStrategy::CherryPick)? {
                StrategyAttempt::Landed { recovered } => recovered,
                StrategyAttempt::Failed(outcome) => return Ok(outcome),
                StrategyAttempt::RolledBackAfterError(msg) => return Err(msg),
            }
        }
    };

    let new_head = git_rev_parse_head(&repo_root)?;
    service.record_worktree_merge_ref(&req.worker_id, &wt_head);
    service.mark_worktree_merged(&req.worker_id).map_err(|e| {
        format!(
            "Merge succeeded (HEAD is now {new_head}), but recording the merged flag failed: {e}"
        )
    })?;

    let mut warnings: Vec<String> = Vec::new();
    let mut message = {
        let strategy_label = match req.strategy {
            MergeStrategy::MergeNoFf => "Merged (--no-ff)",
            MergeStrategy::SquashMerge => "Squash-merged",
            MergeStrategy::CherryPick => "Cherry-picked",
        };
        format!("{strategy_label} {} ({effective_commits} commit(s)) into {actual_branch}.", wt.branch)
    };
    if recovered_after_error {
        message.push_str(" Note: a git command timed out or failed to report its exit status, but verification confirmed the merge commit is on HEAD and the command was not re-run.");
        warnings.push("Git command timed out; merge success was verified from repository state afterward.".to_string());
    }
    let cleaned = if req.auto_clean {
        match service.worktree_clean(&req.worker_id, false) {
            Ok(_) => true,
            Err(err) => {
                let note = format!(
                    "Merged successfully, but automatic worktree cleanup was not completed: {err}"
                );
                message.push(' ');
                message.push_str(&note);
                warnings.push(note);
                false
            }
        }
    } else {
        false
    };
    if unrelated_untracked_count > 0 {
        warnings.push(format!(
            "Main repository has {unrelated_untracked_count} unrelated untracked item(s) that were left untouched."
        ));
    }
    let warning = if warnings.is_empty() { None } else { Some(warnings.join("\n")) };

    Ok(MergeOutcome::Merged {
        strategy: req.strategy,
        commit: new_head,
        commit_count: effective_commits,
        auto_committed,
        cleaned,
        message,
        warning,
    })
}

fn norm_path_str(path: &Path) -> String {
    let text = strip_windows_verbatim_prefix(&clean_path_buf(path)).replace('\\', "/");
    if cfg!(windows) { text.to_ascii_lowercase() } else { text }
}

enum StrategyAttempt {
    Landed { recovered: bool },
    Failed(MergeOutcome),
    RolledBackAfterError(String),
}

fn classify_strategy_outcome(
    repo_root: &Path,
    out: &Result<GitCommandOutput, String>,
    orig_head: &str,
    branch: &str,
    strategy: MergeStrategy,
) -> Result<StrategyAttempt, String> {
    if let Ok(success) = out {
        if success.success {
            return Ok(StrategyAttempt::Landed { recovered: false });
        }
    }
    let (op_label, abort_args): (&str, &[&str]) = match strategy {
        MergeStrategy::MergeNoFf => ("Merge", &["merge", "--abort"]),
        MergeStrategy::SquashMerge => ("Squash merge", &["reset", "--merge"]),
        MergeStrategy::CherryPick => ("Cherry-pick", &["cherry-pick", "--abort"]),
    };

    if let Ok(failed) = out {
        let conflicts = collect_conflicts(repo_root);
        rollback_conflict(repo_root, orig_head, abort_args, op_label, &failed.error_detail(op_label), conflicts)
            .map(|o| StrategyAttempt::Failed(o))
    } else {
        let err_text = out.as_ref().err().map(String::as_str).unwrap_or("unknown git execution error");
        // `Err` means timeout / drain failure / spawn failure: never blindly abort; inspect state first.
        match merge_completed_despite_error(repo_root, orig_head, branch, strategy)? {
            true => Ok(StrategyAttempt::Landed { recovered: true }),
            false => {
                let conflicts = collect_conflicts(repo_root);
                rollback_and_verify(repo_root, orig_head, abort_args).map_err(|roll_err| {
                    format!(
                        "{op_label} timed out or failed to report status ({err_text}), and rollback could not verify a clean main repository. {roll_err} Please inspect `git status` in {} and run `{abort_str}` or `git reset --hard {orig_head}` if needed.",
                        repo_root.display(),
                        abort_str = abort_args.join(" "),
                    )
                })?;
                let head_after = git_rev_parse_head(repo_root)?;
                if head_after != orig_head {
                    return Err(format!(
                        "{op_label} timed out ({err_text}); rollback left HEAD at {head_after} instead of {orig_head}; inspect manually."
                    ));
                }
                if !conflicts.is_empty() {
                    let count = conflicts.len();
                    return Ok(StrategyAttempt::Failed(MergeOutcome::Conflicts {
                        files: conflicts,
                        message: format!(
                            "{op_label} failed ({err_text}) on {count} conflicted file(s); automatic abort verified the main repository clean."
                        ),
                    }));
                }
                Ok(StrategyAttempt::RolledBackAfterError(format!(
                    "{op_label} timed out or failed to report status ({err_text}); main repository was rolled back and verified clean at {orig_head}."
                )))
            }
        }
    }
}

fn merge_completed_despite_error(
    repo_root: &Path,
    orig_head: &str,
    branch: &str,
    strategy: MergeStrategy,
) -> Result<bool, String> {
    let head_now = git_rev_parse_head(repo_root)?;
    if !state_markers(repo_root)?.is_empty() || !unmerged_files(repo_root)?.is_empty() {
        return Ok(false);
    }
    match strategy {
        MergeStrategy::MergeNoFf => {
            Ok(head_now != orig_head && branch_is_ancestor(repo_root, branch, &head_now))
        }
        MergeStrategy::SquashMerge => Ok(false),
        MergeStrategy::CherryPick => {
            if head_now == orig_head || git_path_exists(repo_root, "sequencer/todo")? {
                return Ok(false);
            }
            let count = rev_list_count(repo_root, &format!("{orig_head}..{head_now}"))?;
            if count == 0 {
                return Ok(false);
            }
            let wt_clean = git_read_cmd(repo_root, &["-c", "diff.mnemonicPrefix=false", "diff", "--quiet"])
                .is_ok_and(|o| o.success);
            let idx_clean = staged_tree_is_clean(repo_root);
            Ok(wt_clean && idx_clean)
        }
    }
}

fn squash_commit_landed(repo_root: &Path, orig_head: &str) -> Result<bool, String> {
    let head_now = git_rev_parse_head(repo_root)?;
    if head_now == orig_head {
        return Ok(false);
    }
    Ok(state_markers(repo_root)?.is_empty()
        && unmerged_files(repo_root)?.is_empty()
        && staged_tree_is_clean(repo_root)
        && git_read_cmd(repo_root, &["-c", "diff.mnemonicPrefix=false", "diff", "--quiet"])
            .is_ok_and(|o| o.success))
}

fn staged_tree_is_clean(repo_root: &Path) -> bool {
    git_read_cmd(repo_root, &["-c", "diff.mnemonicPrefix=false", "diff", "--cached", "--quiet"])
        .is_ok_and(|o| o.success)
}

fn staged_tree_is_empty(repo_root: &Path) -> Result<bool, String> {
    for attempt in 0..2 {
        match git_read_cmd(repo_root, &["-c", "diff.mnemonicPrefix=false", "diff", "--cached", "--quiet"]) {
            Ok(out) if out.success => return Ok(true),
            Ok(_) => return Ok(false),
            Err(err) if attempt == 1 => return Err(format!("failed to inspect staged squash changes: {err}")),
            Err(_) => continue,
        }
    }
    Ok(true)
}

fn reset_squash_or_fail(repo_root: &Path, orig_head: &str) -> Result<(), String> {
    rollback_and_verify(repo_root, orig_head, &["reset", "--merge"]).map_err(|e| {
        format!("failed to reset squash staging state and verify clean repository: {e}")
    })
}

fn branch_is_ancestor(repo_root: &Path, branch: &str, head: &str) -> bool {
    run_git_bounded(
        repo_root,
        &["merge-base", "--is-ancestor", branch, head],
        GIT_READ_TIMEOUT,
        MAX_MERGE_OUTPUT_BYTES,
    )
    .is_ok_and(|o| o.success)
}

/// `rollback_conflict` is only reached on non-zero git exit (conflict/hook failure).
/// It never claims the repo is clean unless HEAD == `orig_head`, no merge state files
/// exist, and the unmerged index is empty.
fn rollback_conflict(
    repo_root: &Path,
    orig_head: &str,
    abort_args: &[&str],
    op: &str,
    failure_detail: &str,
    conflicts: Vec<String>,
) -> Result<MergeOutcome, String> {
    rollback_and_verify(repo_root, orig_head, abort_args).map_err(|residual| {
        let manual = if op == "Cherry-pick" { "git cherry-pick --abort" } else { "git merge --abort" };
        format!(
            "{op} failed ({detail}), and automatic rollback FAILED to leave the main repository clean. Residual state: {residual}. Please manually run `{manual}` (or `git reset --hard {orig_head}`) in {} and verify `git status`.",
            repo_root.display(),
            detail = truncate_detail(failure_detail),
        )
    })?;

    let message = if !conflicts.is_empty() {
        format!(
            "{op} conflicted on {} file(s) and was aborted; main repository verified clean (no merge state files or unmerged index entries).",
            conflicts.len()
        )
    } else if !failure_detail.trim().is_empty() {
        let detail = truncate_detail(failure_detail);
        if detail.to_ascii_lowercase().contains("would be overwritten") {
            format!(
                "{op} failed and was aborted (main repository verified clean). A local untracked or ignored file would be overwritten; move or remove it before merging. Detail: {detail}"
            )
        } else {
            format!("{op} failed and was aborted; main repository verified clean. Detail: {detail}")
        }
    } else {
        format!("{op} failed and was aborted; main repository verified clean.")
    };
    Ok(MergeOutcome::Conflicts { files: conflicts, message })
}

/// Run abort, check its exit status, and verify post-conditions. Falls back to
/// `git reset --merge` and (if still dirty) `git reset --hard <orig_head>` since main
/// repository tracked files were verified clean before the merge started.
fn rollback_and_verify(
    repo_root: &Path,
    orig_head: &str,
    abort_args: &[&str],
) -> Result<(), String> {
    let first_abort = run_mutating_git(repo_root, abort_args);
    let first_ok = first_abort.as_ref().is_ok_and(|o| o.success);
    if first_ok && repository_clean_problems(repo_root, orig_head)?.is_empty() {
        return Ok(());
    }

    if abort_args.first().copied() != Some("cherry-pick") {
        let _ = run_mutating_git(repo_root, &["cherry-pick", "--abort"]);
    }
    let _ = run_mutating_git(repo_root, &["reset", "--merge"]);
    let mut problems = repository_clean_problems(repo_root, orig_head)?;
    if problems.is_empty() {
        return Ok(());
    }

    // Last resort: restore tracked worktree and index to `orig_head` (untracked files untouched).
    let hard = run_mutating_git(repo_root, &["reset", "--hard", orig_head]);
    problems = repository_clean_problems(repo_root, orig_head)?;
    if problems.is_empty() {
        return Ok(());
    }
    Err(format!(
        "abort `{}` exit ok={first_ok}, reset fallback problems [{}], hard reset exit ok={} still left: {}",
        abort_args.join(" "),
        problems.join(", "),
        hard.as_ref().is_ok_and(|o| o.success),
        repository_clean_problems(repo_root, orig_head)?.join("; "),
    ))
}

fn repository_clean_problems(repo_root: &Path, orig_head: &str) -> Result<Vec<String>, String> {
    let mut problems = Vec::new();
    let head_now = git_rev_parse_head(repo_root)?;
    if head_now != orig_head {
        problems.push(format!("HEAD is {head_now} (expected {orig_head})"));
    }
    for marker in state_markers(repo_root)? {
        problems.push(format!("{marker} exists"));
    }
    let unmerged = unmerged_files(repo_root)?;
    if !unmerged.is_empty() {
        problems.push(format!("unmerged index entries remain: {}", unmerged.join(", ")));
    }
    Ok(problems)
}

fn state_markers(repo_root: &Path) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    for name in STATE_PATHS {
        if git_path_exists(repo_root, name)? {
            found.push(name.to_string());
        }
    }
    Ok(found)
}

fn git_path_exists(cwd: &Path, git_path_name: &str) -> Result<bool, String> {
    let raw = run_git_ok(cwd, &["rev-parse", "--git-path", git_path_name], "rev-parse --git-path")?;
    let rel = raw.trim();
    if rel.is_empty() {
        return Ok(false);
    }
    let p = Path::new(rel);
    let full = if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
    Ok(full.exists())
}

fn unmerged_files(cwd: &Path) -> Result<Vec<String>, String> {
    let out = run_git_bounded(cwd, &["ls-files", "--unmerged", "-z"], GIT_READ_TIMEOUT, MAX_MERGE_OUTPUT_BYTES)?;
    if !out.success {
        return Err(out.error_detail("ls-files --unmerged"));
    }
    let mut seen = Vec::new();
    for token in split_nul_tokens(&out.stdout) {
        let path = token.rsplit_once('\t').map(|(_, p)| p).unwrap_or(token.as_str());
        if !path.is_empty() && !seen.iter().any(|p: &String| p == path) {
            seen.push(path.to_string());
        }
    }
    Ok(seen)
}

fn truncate_detail(detail: &str) -> String {
    let trimmed = detail.trim();
    if trimmed.chars().count() <= MAX_DETAIL_CHARS {
        return trimmed.to_string();
    }
    let end = trimmed.char_indices().nth(MAX_DETAIL_CHARS).map(|(i, _)| i).unwrap_or(trimmed.len());
    format!("{}…", &trimmed[..end])
}

fn detect_in_progress_state(repo_root: &Path) -> Result<Option<&'static str>, String> {
    if git_path_exists(repo_root, "MERGE_HEAD")? {
        Ok(Some("merge"))
    } else if git_path_exists(repo_root, "CHERRY_PICK_HEAD")? || git_path_exists(repo_root, "sequencer/todo")? {
        Ok(Some("cherry-pick"))
    } else if git_path_exists(repo_root, "REBASE_HEAD")?
        || git_path_exists(repo_root, "rebase-merge")?
        || git_path_exists(repo_root, "rebase-apply")?
    {
        Ok(Some("rebase"))
    } else if git_path_exists(repo_root, "REVERT_HEAD")? {
        Ok(Some("revert"))
    } else {
        Ok(None)
    }
}

/// Validate the worker worktree's own git state and branch before auto-committing.
fn ensure_worktree_safe_to_merge(wt_path: &Path, expected_branch: &str) -> Result<(), String> {
    if let Some(state) = detect_in_progress_state(wt_path)? {
        return Err(format!(
            "Worktree at {} has an in-progress {state} (or incomplete git sequence); finish or abort it inside the worktree before merging. Refusing to auto-commit an unfinished operation.",
            wt_path.display()
        ));
    }
    let unmerged = unmerged_files(wt_path)?;
    if !unmerged.is_empty() {
        return Err(format!(
            "Worktree at {} has unmerged conflicted files ({}); resolve them before merging instead of auto-committing conflict markers.",
            wt_path.display(),
            unmerged.iter().take(MAX_DIRTY_FILES_REPORTED).cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let symbolic = git_read_cmd(wt_path, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .map_err(|e| format!("failed to read worktree current branch: {e}"))?;
    if !symbolic.success {
        return Err(format!(
            "Worktree at {} is on a detached HEAD instead of branch '{expected_branch}'; check out '{}' in the worktree before merging (nothing was auto-committed or merged).",
            wt_path.display(),
            expected_branch
        ));
    }
    let cur_branch = symbolic.stdout_lossy().trim().to_string();
    if cur_branch.is_empty() || cur_branch == "HEAD" {
        return Err(format!(
            "Worktree at {} is on a detached HEAD (could not resolve symbolic branch); check out '{}' before merging.",
            wt_path.display(),
            expected_branch
        ));
    }
    if cur_branch != expected_branch {
        return Err(format!(
            "Worktree at {} is currently on branch '{cur_branch}', expected '{expected_branch}'; switch or reconcile the worktree branch before merging.",
            wt_path.display()
        ));
    }
    Ok(())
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
    let out = git_read_cmd(cwd, &["status", "--porcelain=v1", "-z"])?;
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
    let out = git_read_cmd(wt_path, &["-c", "diff.mnemonicPrefix=false", "diff", "--name-only", "-z", base_commit])?;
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

/// Find local ignored untracked files in the main repo that overlap incoming paths.
/// Git 2.5x merge-ort overwrites ignored untracked files even with `-c merge.overwriteIgnore=false`
/// and `--no-overwrite-ignore`, so we must refuse explicitly before merging.
fn ignored_untracked_conflicts(repo_root: &Path, incoming: &[String]) -> Result<Vec<String>, String> {
    if incoming.is_empty() {
        return Ok(Vec::new());
    }
    let mut found: Vec<String> = Vec::new();
    for chunk in incoming.chunks(64) {
        let mut args = vec!["ls-files", "--others", "--ignored", "--exclude-standard", "-z", "--"];
        let mut added = 0usize;
        for p in chunk {
            if !p.starts_with('-') {
                args.push(p.as_str());
                added += 1;
            }
        }
        if added == 0 {
            continue;
        }
        let out = run_git_bounded(repo_root, &args, GIT_READ_TIMEOUT, MAX_MERGE_OUTPUT_BYTES)?;
        if !out.success {
            return Err(out.error_detail("ls-files ignored"));
        }
        for token in split_nul_tokens(&out.stdout) {
            let path = token.trim_end_matches('/');
            if !path.is_empty() && !found.iter().any(|p| p == path) {
                found.push(path.to_string());
            }
        }
    }
    Ok(untracked_conflicts_with_incoming(&found, incoming))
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
    git_read_cmd(repo_root, &["-c", "diff.mnemonicPrefix=false", "diff", "--name-only", "--diff-filter=U", "-z"])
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

fn rev_list_count(cwd: &Path, range: &str) -> Result<usize, String> {
    let out = run_git_ok(cwd, &["rev-list", "--count", range], "rev-list --count")?;
    out.trim().parse().map_err(|err| format!("invalid rev-list count '{}': {err}", out.trim()))
}

fn commit_in_repo(repo_root: &Path, message: &str) -> Result<(), String> {
    let has = |key: &str| {
        git_read_cmd(repo_root, &["config", "--get", key])
            .is_ok_and(|o| o.success && !o.stdout_lossy().trim().is_empty())
    };
    let out = if has("user.name") && has("user.email") {
        run_mutating_git(repo_root, &["commit", "-m", message])?
    } else {
        run_mutating_git(
            repo_root,
            &[
                "-c", "user.name=MultiTerminals Worker",
                "-c", "user.email=worker@multiterminals.local",
                "commit", "-m", message,
            ],
        )?
    };
    if !out.success {
        return Err(out.error_detail("commit"));
    }
    Ok(())
}

/// Unified wrapper for git commands that mutate main-repository git state (merge,
/// cherry-pick, commit, reset). Callers MUST reconcile `Err` via state checks rather
/// than `?`-propagating it blindly, because a timeout/drain error can happen after commit.
fn run_mutating_git(cwd: &Path, args: &[&str]) -> Result<GitCommandOutput, String> {
    run_git_bounded(cwd, args, GIT_MERGE_TIMEOUT, MAX_MERGE_OUTPUT_BYTES)
}

fn git_read_cmd(cwd: &Path, args: &[&str]) -> Result<GitCommandOutput, String> {
    run_git_bounded(cwd, args, GIT_READ_TIMEOUT, MAX_MERGE_OUTPUT_BYTES)
}

fn run_git_ok(cwd: &Path, args: &[&str], label: &str) -> Result<String, String> {
    let out = git_read_cmd(cwd, args)?;
    if !out.success {
        return Err(format!("failed to {label}: {}", out.error_detail(label)));
    }
    Ok(out.stdout_lossy())
}

#[cfg(test)]
mod unit_tests {
    use std::fs;
    use std::thread;

    use super::super::merge_tests::{
        assert_repo_clean_at, finish_worker, git_ok, init_repo, merge_req, spawn_worker, start_service,
    };
    use super::*;

    #[test]
    fn git_timeout_is_raised_and_completed_merge_detected_despite_error() {
        assert_eq!(GIT_MERGE_TIMEOUT, Duration::from_secs(120));
        let repo = init_repo("c1-reconcile");
        fs::write(repo.join("worker.txt"), "from worker\n").unwrap();
        git_ok(&repo, &["checkout", "-b", "worker"]);
        git_ok(&repo, &["add", "worker.txt"]);
        git_ok(&repo, &["commit", "-m", "worker change"]);
        git_ok(&repo, &["checkout", "main"]);
        let orig_head = git_ok(&repo, &["rev-parse", "HEAD"]).trim().to_string();

        // Before merge lands: timeout reconciliation must report not-completed.
        assert!(!merge_completed_despite_error(&repo, &orig_head, "worker", MergeStrategy::MergeNoFf).unwrap());
        // Merge commit created (simulates timeout/drain failure after commit landed).
        git_ok(&repo, &["merge", "--no-ff", "--no-edit", "worker"]);
        assert!(
            merge_completed_despite_error(&repo, &orig_head, "worker", MergeStrategy::MergeNoFf).unwrap(),
            "HEAD already contains branch and is clean: must recognize merge as landed"
        );
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn partial_cherry_pick_is_not_treated_as_success_and_rolls_back_to_orig_head() {
        let repo = init_repo("c1-partial-cp");
        git_ok(&repo, &["checkout", "-b", "worker"]);
        fs::write(repo.join("cp1.txt"), "first\n").unwrap();
        git_ok(&repo, &["add", "cp1.txt"]);
        git_ok(&repo, &["commit", "-m", "cp1"]);
        fs::write(repo.join("base.txt"), "line1\nbranch-conflict\nline3\n").unwrap();
        git_ok(&repo, &["commit", "-am", "cp2 conflicting"]);
        let base = git_ok(&repo, &["rev-parse", "HEAD~2"]).trim().to_string();
        git_ok(&repo, &["checkout", "main"]);
        fs::write(repo.join("base.txt"), "line1\nmain-conflict\nline3\n").unwrap();
        git_ok(&repo, &["commit", "-am", "main conflicting"]);
        let orig_head = git_ok(&repo, &["rev-parse", "HEAD"]).trim().to_string();

        // Cherry-pick starts and stops on 2nd commit -> HEAD advanced, CHERRY_PICK_HEAD present.
        let range = format!("{base}..worker");
        let _ = git_ok_allow_fail(&repo, &["cherry-pick", &range]);
        assert_ne!(git_ok(&repo, &["rev-parse", "HEAD"]).trim(), orig_head);

        assert!(
            !merge_completed_despite_error(&repo, &orig_head, "worker", MergeStrategy::CherryPick).unwrap(),
            "partial cherry-pick must NOT be reported as merged"
        );
        assert!(repository_clean_problems(&repo, &orig_head).unwrap().len() >= 2);

        rollback_and_verify(&repo, &orig_head, &["cherry-pick", "--abort"]).unwrap();
        assert_repo_clean_at(&repo, &orig_head);

        // Now cherry-pick only the clean first commit: sequence finishes (CHERRY_PICK_HEAD gone),
        // which must be recognized as completed even if the caller got a timeout Err.
        let clean_range = format!("{base}..HEAD~1");
        let clean_tip = git_ok(&repo, &["rev-parse", "worker~1"]).trim().to_string();
        let one_range = format!("{base}..{clean_tip}");
        assert_ne!(clean_range, one_range);
        assert!(git_ok_allow_fail(&repo, &["cherry-pick", &one_range]));
        assert!(
            merge_completed_despite_error(&repo, &orig_head, "worker", MergeStrategy::CherryPick).unwrap(),
            "completed cherry-pick sequence with clean index/worktree must count as landed"
        );
        rollback_and_verify(&repo, &orig_head, &["cherry-pick", "--abort"]).unwrap();
        assert_repo_clean_at(&repo, &orig_head);
        let _ = fs::remove_dir_all(&repo);
    }

    fn git_ok_allow_fail(cwd: &Path, args: &[&str]) -> bool {
        run_git_bounded(cwd, args, Duration::from_secs(20), MAX_MERGE_OUTPUT_BYTES)
            .map(|o| o.success)
            .unwrap_or(false)
    }

    #[test]
    fn rollback_reports_residual_state_instead_of_claiming_clean_when_abort_blocked() {
        let repo = init_repo("c1-blocked-abort");
        git_ok(&repo, &["checkout", "-b", "b"]);
        fs::write(repo.join("base.txt"), "line1\nb-side\nline3\n").unwrap();
        git_ok(&repo, &["commit", "-am", "b edit"]);
        git_ok(&repo, &["checkout", "main"]);
        fs::write(repo.join("base.txt"), "line1\nmain-side\nline3\n").unwrap();
        git_ok(&repo, &["commit", "-am", "main edit"]);
        let orig_head = git_ok(&repo, &["rev-parse", "HEAD"]).trim().to_string();

        assert!(!git_ok_allow_fail(&repo, &["merge", "--no-ff", "b"]));
        assert!(git_path_exists(&repo, "MERGE_HEAD").unwrap());

        // Hold index.lock so every git abort/reset fails -> repository remains dirty.
        let lock_rel = git_ok(&repo, &["rev-parse", "--git-path", "index.lock"]);
        let lock_path = Path::new(lock_rel.trim());
        let lock_full = if lock_path.is_absolute() { lock_path.to_path_buf() } else { repo.join(lock_path) };
        fs::write(&lock_full, b"locked").unwrap();

        let res = rollback_conflict(
            &repo,
            &orig_head,
            &["merge", "--abort"],
            "Merge",
            "simulated merge conflict",
            collect_conflicts(&repo),
        );
        match res {
            Err(err) => {
                assert!(err.contains("FAILED"), "must warn rollback failed: {err}");
                assert!(!err.contains("verified clean"), "must never claim verified clean when dirty: {err}");
                assert!(err.contains("MERGE_HEAD") || err.contains("unmerged"), "must list residual state: {err}");
            }
            Ok(other) => panic!("must return Err when repo is not clean, got {other:?}"),
        }
        // Confirm we didn't reset the repo to clean behind lock.
        assert!(git_path_exists(&repo, "MERGE_HEAD").unwrap());

        fs::remove_file(&lock_full).unwrap();
        rollback_and_verify(&repo, &orig_head, &["merge", "--abort"]).unwrap();
        assert_repo_clean_at(&repo, &orig_head);
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn merge_rechecks_worker_activity_after_acquiring_repo_lock() {
        let repo = init_repo("c4-toctou");
        let (svc, data) = start_service(&repo, "c4-toctou-data");
        let (worker_id, wt, tab_id) = spawn_worker(&svc, "toctou worker");
        fs::write(wt.join("toctou.txt"), "change\n").unwrap();
        git_ok(&wt, &["add", "toctou.txt"]);
        git_ok(&wt, &["commit", "-m", "toctou change"]);
        finish_worker(&svc, &tab_id);
        let orig_head = git_ok(&repo, &["rev-parse", "HEAD"]).trim().to_string();

        // Hold the per-repository merge lock while a merge request queues behind it.
        let lock = repo_lock(&repo);
        let guard = lock.lock_or_recover();
        let svc_bg = Arc::clone(&svc);
        let req = merge_req(&worker_id, MergeStrategy::MergeNoFf, false);
        let handle = thread::spawn(move || merge_worktree_with_service(&svc_bg, &req));

        thread::sleep(Duration::from_millis(300));
        // Worker becomes active while merge is blocked waiting for the lock.
        svc.send_to_worker(&worker_id, "continue working").unwrap();
        drop(guard);

        let res = handle.join().unwrap();
        match res {
            Err(err) => assert!(err.contains("active"), "expected active-worker refusal after lock, got: {err}"),
            Ok(other) => panic!("merge must not run when worker became active before lock acquired: {other:?}"),
        }
        assert_eq!(git_ok(&repo, &["rev-parse", "HEAD"]).trim(), orig_head);

        svc.shutdown();
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&repo);
    }
}
