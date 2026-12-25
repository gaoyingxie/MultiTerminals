//! Isolated git worktree creation, diff preview, safe `--no-ff` merge, and cleanup.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use mt_host::git_worktree::{
    branch_exists, clean_path_buf, create_worktree, current_branch, git_stdout, is_path_within,
    list_worktrees, prune_worktrees, remove_worktree, repo_root as git_repo_root, run_git,
    strip_windows_verbatim_prefix, verify_worktree_removal_target, RemoveOptions, WorktreeSpec,
};
use mt_host::loopback_http::{HttpErr, Request};
use serde_json::Value;

use super::http::{parse_json, Caller, CleanupRequest};
use super::types::{
    OrchEvent, WorkerRecord, WorkerWorktree, WorktreeCleanupError, WorktreeCleanupRemoved,
    WorktreeCleanupReport, WorktreeCleanupSkipped, WorktreeDiffSnapshot, WorktreeMergeResult,
};
use super::{now_ms, OrchestrationService};
use crate::lock::LockOrRecover;

const MAX_WORKTREE_DIFF_BYTES: usize = 128 * 1024;
const WRK_DIR_PREFIX: &str = "wrk-";
const WRK_BRANCH_PREFIX: &str = "mt-worker/wrk-";

impl OrchestrationService {
    pub fn worktree_diff(&self, worker_id: &str) -> Result<WorktreeDiffSnapshot, String> {
        let (_, wt) = self.read_worker_worktree(worker_id, None)?;
        if wt.cleaned {
            return Err(format!("worktree for worker {worker_id} has already been cleaned"));
        }
        git_worktree_diff(worker_id, &wt)
    }

    pub fn worktree_merge(&self, worker_id: &str) -> Result<WorktreeMergeResult, String> {
        let (title, wt) = self.read_worker_worktree(worker_id, Some("wait for it to finish or stop it before merging"))?;
        if wt.cleaned {
            return Err(format!("worktree for worker {worker_id} has already been cleaned"));
        }
        let (merged, strategy, message, conflicts) = git_worktree_merge(worker_id, &title, &wt)?;
        let worker = if merged {
            self.update_worktree_flag(worker_id, |w| w.merged = true)?
        } else {
            self.registry.lock_or_recover().workers.get(worker_id).cloned()
                .ok_or_else(|| format!("unknown worker: {worker_id}"))?
        };
        Ok(WorktreeMergeResult { merged, strategy, message, conflicts, worker })
    }

    pub fn worktree_clean(&self, worker_id: &str, force: bool) -> Result<WorkerRecord, String> {
        let (_, wt) = self.read_worker_worktree(worker_id, Some("stop it before cleaning its worktree"))?;
        if wt.cleaned {
            return self.registry.lock_or_recover().workers.get(worker_id).cloned()
                .ok_or_else(|| format!("unknown worker: {worker_id}"));
        }
        let worktrees_root = &self.worktrees_dir;
        let repo_root = PathBuf::from(&wt.repo_root);
        verify_worktree_removal_target(worktrees_root, &repo_root, Path::new(&wt.path))?;
        if !wt.merged && !force {
            return Err("worktree has not been merged yet; confirm cleanup with force=true to discard its branch".into());
        }
        if !force {
            ensure_worktree_has_no_unsaved_work(worker_id, &wt)?;
        }
        // Re-verify containment immediately before deletion so a path swap cannot slip through.
        git_cleanup_worktree_in_root(&wt.repo_root, &wt.path, &wt.branch, worktrees_root)?;
        let _ = run_git(&repo_root, &["update-ref", "-d", &merged_branch_ref_name(worker_id)]);
        self.update_worktree_flag(worker_id, |w| w.cleaned = true)
    }
    pub(super) fn handle_cleanup(&self, caller: &Caller, req: &Request) -> Result<Value, HttpErr> {
        if self.is_caller_a_worker(&self.registry.lock_or_recover(), caller) {
            return Err(HttpErr::forbidden("only a coordinator may run worktree cleanup"));
        }
        let body: CleanupRequest = if req.body.iter().all(u8::is_ascii_whitespace) {
            CleanupRequest::default()
        } else {
            parse_json(req, "cleanup")?
        };
        serde_json::to_value(self.cleanup_worktrees(body.dry_run, body.include_dirty))
            .map_err(|e| HttpErr::internal(format!("failed to serialize cleanup report: {e}")))
    }

    /// Safely prune completed/cancelled/orphan `wrk-*` worktrees under `self.worktrees_dir`.
    pub fn cleanup_worktrees(&self, dry_run: bool, include_dirty: bool) -> WorktreeCleanupReport {
        let (active_ids, active_paths, active_branches, reg_by_path, mut repos) = self.snapshot_cleanup_context();
        let root_key = norm_path_key(&self.worktrees_dir);
        let (mut candidates, mut skipped, mut skipped_keys) = (BTreeMap::<String, CleanupCandidate>::new(), Vec::new(), HashSet::new());
        let mut record_skip = |key: String, id: String, path: &Path, reason: &str| {
            if skipped_keys.insert(key) {
                skipped.push(WorktreeCleanupSkipped { id, path: strip_windows_verbatim_prefix(path), reason: reason.into() });
            }
        };

        if let Ok(entries) = fs::read_dir(&self.worktrees_dir) {
            for entry in entries.flatten() {
                let path = clean_path_buf(&entry.path());
                if !path.is_dir() { continue; }
                let (name, key) = (entry.file_name().to_string_lossy().to_string(), norm_path_key(&path));
                if !is_path_within(&self.worktrees_dir, &path) || key == root_key {
                    record_skip(key, name, &path, "outside worktrees root");
                    continue;
                }
                if !name.starts_with(WRK_DIR_PREFIX) {
                    record_skip(key, name, &path, "non-wrk path");
                    continue;
                }
                let reg = reg_by_path.get(&key);
                let repo = reg.map(|(_, wt)| clean_path_buf(Path::new(&wt.repo_root)))
                    .filter(|p| p.is_dir())
                    .or_else(|| resolve_worktree_repo_root(&path));
                if let Some(ref r) = repo { repos.entry(norm_path_key(r)).or_insert_with(|| r.clone()); }
                let branch = reg.map(|(_, wt)| wt.branch.clone())
                    .or_else(|| current_branch(&path))
                    .filter(|b| b.starts_with(WRK_BRANCH_PREFIX));
                candidates.insert(key, CleanupCandidate { id: name, path, repo_root: repo, branch });
            }
        }

        let repo_list: Vec<PathBuf> = repos.values().cloned().collect();
        for repo in &repo_list {
            let repo_key = norm_path_key(repo);
            let Ok(listed) = list_worktrees(repo) else { continue };
            for wt in listed {
                if wt.bare { continue; }
                let wt_path = clean_path_buf(&wt.path);
                let wt_key = norm_path_key(&wt_path);
                if wt_key == repo_key { continue; }
                let in_root = is_path_within(&self.worktrees_dir, &wt_path) && wt_key != root_key;
                let dir_name = wt_path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
                let managed_branch = wt.branch.as_deref().filter(|b| b.starts_with(WRK_BRANCH_PREFIX)).map(ToOwned::to_owned);
                if managed_branch.is_none() && !in_root { continue; }
                if !in_root {
                    let id = managed_branch.as_deref().and_then(|b| b.strip_prefix("mt-worker/")).unwrap_or(&dir_name).to_string();
                    record_skip(wt_key, id, &wt_path, "outside worktrees root");
                    continue;
                }
                if !dir_name.starts_with(WRK_DIR_PREFIX) {
                    record_skip(wt_key, dir_name, &wt_path, "non-wrk path");
                    continue;
                }
                candidates.entry(wt_key)
                    .and_modify(|c| {
                        if c.repo_root.is_none() { c.repo_root = Some(repo.clone()); }
                        if c.branch.is_none() { c.branch = managed_branch.clone(); }
                    })
                    .or_insert_with(|| CleanupCandidate { id: dir_name, path: wt_path, repo_root: Some(repo.clone()), branch: managed_branch });
            }
        }

        let (mut removed, mut errors, mut cleaned_keys) = (Vec::new(), Vec::new(), HashSet::new());
        for (key, cand) in candidates {
            let display_path = strip_windows_verbatim_prefix(&cand.path);
            if !cand.id.starts_with(WRK_DIR_PREFIX) || !is_path_within(&self.worktrees_dir, &cand.path) || key == root_key {
                record_skip(key, cand.id, &cand.path, "outside worktrees root");
                continue;
            }
            if active_ids.contains(&cand.id) || active_paths.contains(&key)
                || cand.branch.as_deref().is_some_and(|b| active_branches.contains(b))
            {
                record_skip(key, cand.id, &cand.path, "active worker");
                continue;
            }
            if !include_dirty && is_worktree_dirty(&cand.path) {
                record_skip(key, cand.id, &cand.path, "dirty worktree");
                continue;
            }
            let managed_branch = cand.branch.filter(|b| b.starts_with(WRK_BRANCH_PREFIX));
            if dry_run {
                removed.push(WorktreeCleanupRemoved { id: cand.id, path: display_path, branch: managed_branch, branch_deleted: false });
                continue;
            }
            match remove_candidate_worktree(cand.repo_root.as_deref(), &cand.path, include_dirty) {
                Ok(()) => {
                    let branch_deleted = match (&cand.repo_root, &managed_branch) {
                        (Some(repo), Some(br)) => { let _ = prune_worktrees(repo); delete_managed_branch(repo, br, include_dirty) }
                        _ => false,
                    };
                    cleaned_keys.insert(key);
                    removed.push(WorktreeCleanupRemoved { id: cand.id, path: display_path, branch: managed_branch, branch_deleted });
                }
                Err(error) => errors.push(WorktreeCleanupError { id: cand.id, path: display_path, error }),
            }
        }
        if !dry_run {
            for repo in &repo_list { let _ = prune_worktrees(repo); }
            if !cleaned_keys.is_empty() { self.mark_cleaned_worktrees(&cleaned_keys); }
        }
        WorktreeCleanupReport { ok: errors.is_empty(), dry_run, removed, skipped, errors }
    }

    #[allow(clippy::type_complexity)]
    fn snapshot_cleanup_context(&self) -> (HashSet<String>, HashSet<String>, HashSet<String>, HashMap<String, (String, WorkerWorktree)>, BTreeMap<String, PathBuf>) {
        let (mut active_ids, mut active_paths, mut active_branches) = (HashSet::new(), HashSet::new(), HashSet::new());
        let (mut reg_by_path, mut repos) = (HashMap::new(), BTreeMap::new());
        for w in self.registry.lock_or_recover().workers.values() {
            if w.status.is_active() {
                active_ids.insert(w.id.clone());
                if !w.cwd.trim().is_empty() { active_paths.insert(norm_path_key(Path::new(&w.cwd))); }
                if let Some(wt) = &w.worktree {
                    active_paths.insert(norm_path_key(Path::new(&wt.path)));
                    active_branches.insert(wt.branch.clone());
                }
            }
            if let Some(wt) = &w.worktree {
                reg_by_path.insert(norm_path_key(Path::new(&wt.path)), (w.id.clone(), wt.clone()));
                let root = clean_path_buf(Path::new(&wt.repo_root));
                if root.is_dir() { repos.entry(norm_path_key(&root)).or_insert(root); }
            }
        }
        for root in self.runtime.allowed_project_roots() {
            if let Ok(repo) = git_repo_root(&root) { repos.entry(norm_path_key(&repo)).or_insert(repo); }
        }
        (active_ids, active_paths, active_branches, reg_by_path, repos)
    }

    fn mark_cleaned_worktrees(&self, cleaned_keys: &HashSet<String>) {
        let (now, mut changed) = (now_ms(), false);
        {
            let mut reg = self.registry.lock_or_recover();
            for w in reg.workers.values_mut() {
                if let Some(wt) = w.worktree.as_mut() {
                    if !wt.cleaned && cleaned_keys.contains(&norm_path_key(Path::new(&wt.path))) {
                        wt.cleaned = true;
                        w.updated_at = now;
                        changed = true;
                    }
                }
            }
        }
        if changed { self.persist_state(); }
    }

    pub(crate) fn read_worker_worktree(&self, worker_id: &str, active_hint: Option<&str>) -> Result<(String, WorkerWorktree), String> {
        let reg = self.registry.lock_or_recover();
        let w = reg.workers.get(worker_id).ok_or_else(|| format!("unknown worker: {worker_id}"))?;
        if let Some(hint) = active_hint.filter(|_| w.status.is_active()) {
            return Err(format!("worker {worker_id} is still active; {hint}"));
        }
        let wt = w.worktree.clone().ok_or_else(|| format!("worker {worker_id} was not spawned with --worktree"))?;
        Ok((w.title.clone(), wt))
    }

    fn update_worktree_flag(&self, worker_id: &str, mutate: impl FnOnce(&mut WorkerWorktree)) -> Result<WorkerRecord, String> {
        let updated = {
            let mut reg = self.registry.lock_or_recover();
            let w = reg.workers.get_mut(worker_id).ok_or_else(|| format!("unknown worker: {worker_id}"))?;
            if let Some(wt) = w.worktree.as_mut() { mutate(wt); }
            w.updated_at = now_ms();
            w.clone()
        };
        self.runtime.emit_event(OrchEvent::WorkerUpdated { worker: updated.clone() });
        self.persist_state();
        Ok(updated)
    }

    pub(crate) fn mark_worktree_merged(&self, worker_id: &str) -> Result<WorkerRecord, String> {
        self.update_worktree_flag(worker_id, |w| w.merged = true)
    }

    /// Record the branch tip that was merged so `worktree_clean(force=false)` only
    /// flags commits created *after* the merge (works for squash and cherry-pick too).
    pub(crate) fn record_worktree_merge_ref(&self, worker_id: &str, branch_head: &str) {
        if let Ok((_, wt)) = self.read_worker_worktree(worker_id, None) {
            record_merged_branch_tip(Path::new(&wt.repo_root), worker_id, branch_head);
        }
    }
}

pub(super) fn cleanup_opt_worktree(wt: &Option<WorkerWorktree>) {
    if let Some(w) = wt {
        let _ = git_cleanup_worktree_raw(&w.repo_root, &w.path, &w.branch);
    }
}

pub(super) fn git_create_worktree(
    source_cwd: &str,
    worktrees_dir: &Path,
    worker_id: &str,
) -> Result<WorkerWorktree, String> {
    let branch = format!("mt-worker/{worker_id}");
    let info = create_worktree(&WorktreeSpec::new(Path::new(source_cwd), worktrees_dir, worker_id, &branch))?;
    Ok(WorkerWorktree {
        repo_root: strip_windows_verbatim_prefix(&info.repo_root),
        path: strip_windows_verbatim_prefix(&info.path),
        branch: info.branch,
        base_branch: info.base_branch,
        base_commit: info.base_commit,
        merged: false,
        cleaned: false,
    })
}

pub(super) fn git_cleanup_worktree_raw(repo_root: &str, worktree_path: &str, branch: &str) -> Result<(), String> {
    let wt_path = Path::new(worktree_path);
    if worktree_path.trim().is_empty() || !wt_path.is_absolute() {
        return Err(format!("refusing to clean worktree with non-absolute path '{worktree_path}'"));
    }
    let repo_canon = clean_path_buf(Path::new(repo_root));
    let wt_canon = clean_path_buf(wt_path);
    if norm_path_key(&repo_canon) == norm_path_key(&wt_canon) {
        return Err(format!("refusing to clean main repository directory '{worktree_path}'"));
    }
    if wt_path.parent().and_then(Path::file_name).is_none() {
        return Err(format!("refusing to clean worktree at filesystem root '{worktree_path}'"));
    }
    let opts = RemoveOptions {
        force: true,
        delete_branch: true,
        allowed_branch_prefixes: vec!["mt-worker/".into()],
    };
    remove_worktree(Path::new(repo_root), wt_path, Some(branch), &opts)
}

fn git_cleanup_worktree_in_root(
    repo_root: &str,
    worktree_path: &str,
    branch: &str,
    worktrees_root: &Path,
) -> Result<(), String> {
    verify_worktree_removal_target(worktrees_root, Path::new(repo_root), Path::new(worktree_path))?;
    git_cleanup_worktree_raw(repo_root, worktree_path, branch)
}

/// Ref `refs/mt/worktree-merged/<worker>` records the branch tip that was merged,
/// so `worktree_clean(force=false)` can tell post-merge commits apart from a squash/cherry-pick.
pub(super) fn record_merged_branch_tip(repo_root: &Path, worker_id: &str, branch_head: &str) {
    if branch_head.trim().is_empty() {
        return;
    }
    let ref_name = merged_branch_ref_name(worker_id);
    let _ = run_git(repo_root, &["update-ref", &ref_name, branch_head]);
}

fn merged_branch_ref_name(worker_id: &str) -> String {
    let safe: String = worker_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    format!("refs/mt/worktree-merged/{safe}")
}

fn unsafe_clean_err(reason: &str) -> String {
    format!(
        "{}: {reason}",
        crate::review::WORKTREE_CLEAN_UNSAFE_ERR_MARKER
    )
}

fn ensure_worktree_has_no_unsaved_work(worker_id: &str, wt: &WorkerWorktree) -> Result<(), String> {
    let wt_path = Path::new(&wt.path);
    let repo_root = Path::new(&wt.repo_root);
    if wt_path.exists() {
        let status = git_stdout(wt_path, &["status", "--porcelain=v1", "--untracked-files=all"])?;
        if !status.trim().is_empty() {
            return Err(unsafe_clean_err(
                "worktree has uncommitted changes or untracked files that force cleanup would permanently delete",
            ));
        }
    }
    let branch = wt.branch.trim();
    if branch.is_empty() || !branch_exists(repo_root, branch) {
        return Ok(());
    }
    let ref_name = merged_branch_ref_name(worker_id);
    if let Ok(recorded) = git_stdout(repo_root, &["rev-parse", "--verify", "--quiet", &ref_name]) {
        let recorded = recorded.trim();
        if !recorded.is_empty() {
            let count = git_stdout(repo_root, &["rev-list", "--count", &format!("{recorded}..{branch}")])?;
            if count.trim().parse::<usize>().unwrap_or(1) > 0 {
                return Err(unsafe_clean_err(
                    "worker branch has new commits made after it was merged that are not in the main repository yet",
                ));
            }
            return Ok(());
        }
    }
    if run_git(repo_root, &["merge-base", "--is-ancestor", branch, "HEAD"])
        .is_ok_and(|o| o.status.success())
    {
        return Ok(());
    }
    if let Ok(cherry) = git_stdout(repo_root, &["cherry", "HEAD", branch]) {
        if !cherry.lines().any(|line| line.starts_with('+')) {
            return Ok(());
        }
    }
    Err(unsafe_clean_err(
        "worker branch has commits that are not merged into the main repository HEAD",
    ))
}

fn git_worktree_diff(worker_id: &str, wt: &WorkerWorktree) -> Result<WorktreeDiffSnapshot, String> {
    let wt_path = Path::new(&wt.path);
    if !wt_path.exists() {
        return Err(format!("worktree directory no longer exists: {}", wt.path));
    }
    let has_uncommitted = !git_stdout(wt_path, &["status", "--porcelain"])?.trim().is_empty();
    let commit_count = git_stdout(wt_path, &["rev-list", "--count", &format!("{}..HEAD", wt.base_commit)])
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let mut changed_files: Vec<String> = Vec::new();
    let mut push_unique = |p: &str| {
        let p = p.trim();
        if !p.is_empty() && !changed_files.iter().any(|e| e == p) {
            changed_files.push(p.to_string());
        }
    };
    if let Ok(names) = git_stdout(wt_path, &["-c", "diff.mnemonicPrefix=false", "diff", "--name-only", &wt.base_commit]) {
        names.lines().for_each(&mut push_unique);
    }
    let mut untracked = Vec::new();
    if let Ok(out) = git_stdout(wt_path, &["ls-files", "--others", "--exclude-standard"]) {
        for line in out.lines().map(str::trim).filter(|s| !s.is_empty()) {
            push_unique(line);
            untracked.push(line.to_string());
        }
    }
    let mut stat = git_stdout(wt_path, &["-c", "diff.mnemonicPrefix=false", "diff", "--stat", &wt.base_commit]).unwrap_or_default().trim_end().to_string();
    if !untracked.is_empty() {
        if !stat.is_empty() { stat.push('\n'); }
        stat.push_str(&format!("Untracked files ({}): {}", untracked.len(), untracked.join(", ")));
    }
    let mut diff = git_stdout(wt_path, &["-c", "diff.mnemonicPrefix=false", "diff", &wt.base_commit]).unwrap_or_default();
    for file in &untracked {
        if diff.len() >= MAX_WORKTREE_DIFF_BYTES { break; }
        if let Ok(preview) = crate::review::snapshot::read_untracked_bounded(&wt_path.join(file)) {
            diff.push_str(&format!("\ndiff --git a/{file} b/{file}\nnew file\n--- /dev/null\n+++ b/{file}\n"));
            if preview.is_binary {
                diff.push_str("Binary file (untracked)\n");
            } else {
                for line in preview.lines.iter().take(200) {
                    diff.push('+');
                    diff.push_str(line);
                    diff.push('\n');
                }
                if preview.truncated || preview.lines.len() > 200 {
                    diff.push_str("+… [untracked file preview truncated]\n");
                }
            }
        }
    }
    let mut truncated = false;
    if diff.len() > MAX_WORKTREE_DIFF_BYTES {
        let mut end = MAX_WORKTREE_DIFF_BYTES;
        while end > 0 && !diff.is_char_boundary(end) { end -= 1; }
        diff.truncate(end);
        diff.push_str("\n… [diff truncated at 128 KB]");
        truncated = true;
    }
    Ok(WorktreeDiffSnapshot {
        worker_id: worker_id.to_string(), branch: wt.branch.clone(), worktree_path: wt.path.clone(),
        repo_root: wt.repo_root.clone(), base_commit: wt.base_commit.clone(), changed_files,
        stat, diff, truncated, has_uncommitted, commit_count, merged: wt.merged, cleaned: wt.cleaned,
    })
}

fn git_worktree_merge(
    worker_id: &str,
    title: &str,
    wt: &WorkerWorktree,
) -> Result<(bool, String, String, Vec<String>), String> {
    let (wt_path, repo_root) = (Path::new(&wt.path), Path::new(&wt.repo_root));
    if !wt_path.exists() {
        return Err(format!("worktree directory no longer exists: {}", wt.path));
    }
    if !git_stdout(repo_root, &["status", "--porcelain"])?.trim().is_empty() {
        return Ok((
            false, "dirty-repo".into(),
            "Main repository has uncommitted changes; commit or stash them before merging this worker branch.".into(),
            Vec::new(),
        ));
    }
    if !git_stdout(wt_path, &["status", "--porcelain"])?.trim().is_empty() {
        git_stdout(wt_path, &["add", "-A"]).map_err(|e| format!("failed to stage worker changes: {e}"))?;
        let msg = format!("chore(worker): {title} ({worker_id})");
        git_stdout(
            wt_path,
            &["-c", "user.name=MultiTerminals Worker", "-c", "user.email=worker@multiterminals.local", "commit", "-m", &msg],
        )
        .map_err(|e| format!("failed to commit worker changes before merge: {e}"))?;
    }
    let ahead: usize = git_stdout(repo_root, &["rev-list", "--count", &format!("HEAD..{}", wt.branch)])
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    if ahead == 0 {
        return Ok((true, "nothing-to-merge".into(), format!("Branch {} has no new commits ahead of HEAD.", wt.branch), Vec::new()));
    }
    let merge_out = run_git(repo_root, &["merge", "--no-ff", "--no-edit", &wt.branch])?;
    if merge_out.status.success() {
        return Ok((true, "merge-no-ff".into(), format!("Merged {} ({ahead} commit(s)) into current branch.", wt.branch), Vec::new()));
    }
    let conflicts: Vec<String> = git_stdout(repo_root, &["-c", "diff.mnemonicPrefix=false", "diff", "--name-only", "--diff-filter=U"])
        .unwrap_or_default().lines().map(str::trim).filter(|s| !s.is_empty()).map(ToOwned::to_owned).collect();
    let _ = run_git(repo_root, &["merge", "--abort"]);
    let stderr = String::from_utf8_lossy(&merge_out.stderr).trim().to_string();
    let msg = if !conflicts.is_empty() {
        format!("Merge conflicted on {} file(s) and was aborted to keep the main repo clean.", conflicts.len())
    } else if !stderr.is_empty() {
        format!("Merge failed and was aborted: {stderr}")
    } else {
        "Merge failed and was aborted to keep the main repo clean.".into()
    };
    Ok((false, "conflict-aborted".into(), msg, conflicts))
}

struct CleanupCandidate {
    id: String,
    path: PathBuf,
    repo_root: Option<PathBuf>,
    branch: Option<String>,
}

fn norm_path_key(path: &Path) -> String {
    let text = strip_windows_verbatim_prefix(&clean_path_buf(path)).replace('\\', "/");
    if cfg!(windows) { text.to_ascii_lowercase() } else { text }
}

fn resolve_worktree_repo_root(wt_path: &Path) -> Option<PathBuf> {
    let raw = git_stdout(wt_path, &["rev-parse", "--git-common-dir"]).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() { return None; }
    let common = Path::new(trimmed);
    let abs = clean_path_buf(&if common.is_absolute() { common.to_path_buf() } else { wt_path.join(common) });
    let repo = if abs.file_name().and_then(|s| s.to_str()) == Some(".git") { abs.parent()?.to_path_buf() } else { abs };
    let repo = clean_path_buf(&repo);
    (repo.is_dir() && norm_path_key(&repo) != norm_path_key(wt_path)).then_some(repo)
}

fn is_worktree_dirty(path: &Path) -> bool {
    if !path.exists() { return false; }
    match git_stdout(path, &["status", "--porcelain"]) {
        Ok(out) => !out.trim().is_empty(),
        Err(_) => fs::read_dir(path).map_or(true, |mut it| it.next().is_some()),
    }
}

fn delete_managed_branch(repo_root: &Path, branch: &str, force: bool) -> bool {
    if !branch.starts_with(WRK_BRANCH_PREFIX) || !branch_exists(repo_root, branch) { return false; }
    let flag = if force { "-D" } else { "-d" };
    run_git(repo_root, &["branch", flag, branch]).is_ok_and(|o| o.status.success())
}

fn remove_candidate_worktree(repo_root: Option<&Path>, path: &Path, include_dirty: bool) -> Result<(), String> {
    if !path.exists() {
        if let Some(repo) = repo_root { let _ = prune_worktrees(repo); }
        return Ok(());
    }
    if let Some(repo) = repo_root {
        let opts = RemoveOptions { force: include_dirty, delete_branch: false, allowed_branch_prefixes: Vec::new() };
        match remove_worktree(repo, path, None, &opts) {
            Ok(()) => return Ok(()),
            Err(err) if !include_dirty => {
                let target_key = norm_path_key(path);
                let still_listed = list_worktrees(repo).is_ok_and(|list| list.iter().any(|w| norm_path_key(&w.path) == target_key));
                if !still_listed && !is_worktree_dirty(path) {
                    fs::remove_dir_all(path).map_err(|e| format!("failed to remove orphan directory {}: {e}", path.display()))?;
                    let _ = prune_worktrees(repo);
                    return Ok(());
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        }
    }
    fs::remove_dir_all(path).map_err(|e| format!("failed to remove worktree directory {}: {e}", path.display()))
}

#[cfg(test)]
mod worktree_clean_tests {
    use std::fs;

    use super::*;
    use crate::review::merge_tests::{
        finish_worker, git_ok, init_repo, merge_req, spawn_worker, start_service, temp_dir,
    };
    use crate::review::{merge_worktree_with_service, MergeStrategy};

    fn branch_present(repo: &Path, branch: &str) -> bool {
        branch_exists(repo, branch)
    }

    #[test]
    fn worktree_clean_force_false_refuses_dirty_and_post_merge_commits() {
        let repo = init_repo("c2-dirty");
        let (svc, data) = start_service(&repo, "c2-dirty-data");

        // Worker 1: merged cleanly, then worktree gains uncommitted files.
        let (w1, wt1, tab1) = spawn_worker(&svc, "dirty after merge");
        fs::write(wt1.join("w1.txt"), "one\n").unwrap();
        git_ok(&wt1, &["add", "w1.txt"]);
        git_ok(&wt1, &["commit", "-m", "w1 change"]);
        finish_worker(&svc, &tab1);
        let out1 = merge_worktree_with_service(&svc, &merge_req(&w1, MergeStrategy::MergeNoFf, false)).unwrap();
        assert!(matches!(out1, crate::review::MergeOutcome::Merged { .. }), "w1 merge failed: {out1:?}");
        let branch1 = svc.list_all_workers().into_iter().find(|w| w.id == w1).unwrap()
            .worktree.unwrap().branch;

        fs::write(wt1.join("dirty_after.txt"), "uncommitted new file\n").unwrap();
        let err1 = svc.worktree_clean(&w1, false).expect_err("dirty merged worktree must not be force-deleted with force=false");
        assert!(err1.contains(crate::review::WORKTREE_CLEAN_UNSAFE_ERR_MARKER), "expected marker: {err1}");
        assert!(wt1.exists() && branch_present(&repo, &branch1), "nothing deleted on refused clean");
        // Explicit force=true after confirmation still works.
        svc.worktree_clean(&w1, true).unwrap();
        assert!(!wt1.exists() && !branch_present(&repo, &branch1));

        // Worker 2: merged cleanly, then new commits appear on worker branch.
        let (w2, wt2, tab2) = spawn_worker(&svc, "new commits after merge");
        fs::write(wt2.join("w2.txt"), "two\n").unwrap();
        git_ok(&wt2, &["add", "w2.txt"]);
        git_ok(&wt2, &["commit", "-m", "w2 change"]);
        finish_worker(&svc, &tab2);
        let out2 = merge_worktree_with_service(&svc, &merge_req(&w2, MergeStrategy::MergeNoFf, false)).unwrap();
        assert!(matches!(out2, crate::review::MergeOutcome::Merged { .. }), "w2 merge failed: {out2:?}");
        let branch2 = svc.list_all_workers().into_iter().find(|w| w.id == w2).unwrap()
            .worktree.unwrap().branch;

        fs::write(wt2.join("post_merge_commit.txt"), "new work\n").unwrap();
        git_ok(&wt2, &["add", "post_merge_commit.txt"]);
        git_ok(&wt2, &["commit", "-m", "new commit after merge"]);

        let err2 = svc.worktree_clean(&w2, false).expect_err("post-merge commits must not be silently deleted with force=false");
        assert!(err2.contains(crate::review::WORKTREE_CLEAN_UNSAFE_ERR_MARKER), "expected marker: {err2}");
        assert!(branch_present(&repo, &branch2) && wt2.join("post_merge_commit.txt").exists());
        svc.worktree_clean(&w2, true).unwrap();
        assert!(!wt2.exists() && !branch_present(&repo, &branch2));

        svc.shutdown();
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn worktree_clean_enforces_worktrees_dir_containment_and_active_guard() {
        let repo = init_repo("c8-contain");
        let (svc, data) = start_service(&repo, "c8-contain-data");
        let (wid, wt, tab) = spawn_worker(&svc, "containment worker");
        finish_worker(&svc, &tab);

        let outside = temp_dir("outside-precious");
        fs::write(outside.join("keep.txt"), "do not delete\n").unwrap();
        let branch = svc.list_all_workers().into_iter().find(|w| w.id == wid).unwrap()
            .worktree.as_ref().unwrap().branch.clone();

        let tamper_path = |new_path: &Path| {
            let mut reg = svc.registry.lock_or_recover();
            reg.workers.get_mut(&wid).unwrap().worktree.as_mut().unwrap().path =
                new_path.to_string_lossy().to_string();
        };

        // Outside worktrees_dir.
        tamper_path(&outside);
        assert!(svc.worktree_clean(&wid, true).is_err(), "outside path must be refused");
        assert!(outside.join("keep.txt").exists());
        assert!(branch_present(&repo, &branch));

        // Main repository itself.
        tamper_path(&repo);
        assert!(svc.worktree_clean(&wid, true).is_err(), "repo_root path must be refused");
        assert!(repo.join("base.txt").exists());
        assert!(branch_present(&repo, &branch));

        // worktrees_dir root itself.
        tamper_path(&svc.worktrees_dir);
        assert!(svc.worktree_clean(&wid, true).is_err(), "worktrees root itself must be refused");
        assert!(svc.worktrees_dir.exists());

        // Restore real path, then mark worker active: both force=false and force=true refused.
        tamper_path(&wt);
        {
            let mut reg = svc.registry.lock_or_recover();
            reg.workers.get_mut(&wid).unwrap().status = super::super::types::WorkerStatus::Running;
        }
        let active_err = svc.worktree_clean(&wid, true).expect_err("active worker cannot be force-cleaned");
        assert!(active_err.contains("active"), "error should mention active worker: {active_err}");
        assert!(wt.exists());
        assert!(svc.worktree_clean(&wid, false).is_err());

        svc.shutdown();
        let _ = fs::remove_dir_all(&outside);
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&repo);
    }
}
