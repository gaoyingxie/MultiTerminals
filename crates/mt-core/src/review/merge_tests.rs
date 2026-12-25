//! Regression tests for worktree merge safety, ignored files, and diff prefixes.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::git::run_git_bounded;
use crate::orchestration::{
    OrchEvent, OrchRuntime, OrchestrationService, ParentSessionState, WorkerLaunch,
};

use super::{
    load_worker_review_snapshot, load_worker_single_file_diff, merge_worktree_with_service,
    MergeOutcome, MergeStrategy, WorktreeMergeRequest,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn temp_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("mt-merge-safe-{}-{tag}-{n}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

pub(crate) fn git_out(cwd: &Path, args: &[&str]) -> (bool, String, String) {
    let out = run_git_bounded(cwd, args, Duration::from_secs(20), 2 * 1024 * 1024).unwrap();
    (out.success, out.stdout_lossy(), out.stderr_lossy())
}

pub(crate) fn git_ok(cwd: &Path, args: &[&str]) -> String {
    let (ok, stdout, stderr) = git_out(cwd, args);
    assert!(ok, "git {args:?} failed in {}: {stderr}", cwd.display());
    stdout
}

pub(crate) fn init_repo(tag: &str) -> PathBuf {
    let dir = temp_dir(tag);
    git_ok(&dir, &["init", "-b", "main"]);
    git_ok(&dir, &["config", "user.name", "Tester"]);
    git_ok(&dir, &["config", "user.email", "tester@example.local"]);
    git_ok(&dir, &["config", "core.autocrlf", "false"]);
    fs::write(dir.join("base.txt"), "line1\nline2\nline3\n").unwrap();
    fs::write(dir.join(".gitignore"), "local.conf\n.env.local\n").unwrap();
    git_ok(&dir, &["add", "."]);
    git_ok(&dir, &["commit", "-m", "initial commit"]);
    dir
}

struct TestRuntime {
    roots: Vec<PathBuf>,
}

impl OrchRuntime for TestRuntime {
    fn allowed_project_roots(&self) -> Vec<PathBuf> { self.roots.clone() }
    fn default_cwd_for_session(&self, _sid: &str) -> Option<PathBuf> { self.roots.first().cloned() }
    fn default_agent_for_session(&self, _sid: &str) -> Option<String> { Some("pi".into()) }
    fn parent_session_state(&self, _sid: &str) -> ParentSessionState { ParentSessionState::TerminalOrOffline }
    fn spawn_worker_process(&self, _launch: &WorkerLaunch) -> Result<(), String> { Ok(()) }
    fn send_prompt(&self, _tab: &str, _agent: &str, _text: &str) -> Result<(), String> { Ok(()) }
    fn stop_worker_process(&self, _tab: &str, _reason: &str) {}
    fn emit_event(&self, _event: OrchEvent) {}
    fn list_models(&self, _agent: Option<&str>) -> Value { json!({}) }
}

pub(crate) fn start_service(repo: &Path, tag: &str) -> (Arc<OrchestrationService>, PathBuf) {
    let data = temp_dir(tag);
    let rt = Arc::new(TestRuntime { roots: vec![repo.to_path_buf()] });
    let svc = OrchestrationService::start(&data, rt).unwrap();
    (svc, data)
}

pub(crate) fn spawn_worker(svc: &OrchestrationService, task: &str) -> (String, PathBuf, String) {
    let url = svc.base_url();
    let host_port = url.strip_prefix("http://").unwrap();
    let body = json!({ "task": task, "worktree": true }).to_string();
    let req = format!(
        "POST /v1/spawn HTTP/1.1\r\nHost: {host_port}\r\nAuthorization: Bearer {}\r\nX-MT-Session-Id: parent-1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        svc.token(),
        body.len()
    );
    let mut stream = TcpStream::connect(host_port).unwrap();
    stream.write_all(req.as_bytes()).unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    let (_, body_text) = resp.split_once("\r\n\r\n").unwrap();
    let val: Value = serde_json::from_str(body_text).unwrap();
    let worker_id = val["worker"]["id"].as_str().unwrap().to_string();
    let wt_path = PathBuf::from(val["worker"]["cwd"].as_str().unwrap());
    let tab_id = val["worker"]["tabId"].as_str().unwrap().to_string();
    (worker_id, wt_path, tab_id)
}

pub(crate) fn finish_worker(svc: &OrchestrationService, tab_id: &str) {
    svc.on_worker_turn_end_with_limit(tab_id, "done", false, false);
}

pub(crate) fn merge_req(worker_id: &str, strategy: MergeStrategy, auto_clean: bool) -> WorktreeMergeRequest {
    WorktreeMergeRequest {
        worker_id: worker_id.to_string(),
        strategy,
        auto_clean,
        allow_branch_mismatch: false,
        commit_message: None,
    }
}

pub(crate) fn assert_repo_clean_at(repo: &Path, expected_head: &str) {
    assert_eq!(git_ok(repo, &["rev-parse", "HEAD"]).trim(), expected_head);
    assert_eq!(git_ok(repo, &["status", "--porcelain"]).trim(), "");
    assert_eq!(git_ok(repo, &["ls-files", "--unmerged"]).trim(), "");
    for name in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REBASE_HEAD", "REVERT_HEAD"] {
        let (ok, out, _) = git_out(repo, &["rev-parse", "--git-path", name]);
        assert!(ok);
        let p = Path::new(out.trim());
        let full = if p.is_absolute() { p.to_path_buf() } else { repo.join(p) };
        assert!(!full.exists(), "{name} must not exist ({})", full.display());
    }
}

fn git_path_file_exists(cwd: &Path, name: &str) -> bool {
    let rel = git_ok(cwd, &["rev-parse", "--git-path", name]);
    let p = Path::new(rel.trim());
    let full = if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
    full.exists()
}

fn install_hooks(repo: &Path, hooks: &[(&str, &str)]) -> PathBuf {
    let hooks_dir = temp_dir("hooks");
    for (name, body) in hooks {
        let path = hooks_dir.join(name);
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    }
    git_ok(repo, &["config", "core.hooksPath", &hooks_dir.to_string_lossy().replace('\\', "/")]);
    hooks_dir
}

fn cleanup_all(svc: &OrchestrationService, repo: &Path, data: &Path) {
    svc.shutdown();
    let _ = fs::remove_dir_all(data);
    let _ = fs::remove_dir_all(repo);
}

// ---------------------------------------------------------------------------
// C5: local ignored untracked files must never be silently overwritten
// ---------------------------------------------------------------------------

#[test]
fn merge_preserves_local_ignored_untracked_files_for_all_strategies() {
    for strategy in [MergeStrategy::MergeNoFf, MergeStrategy::SquashMerge, MergeStrategy::CherryPick] {
        let repo = init_repo(&format!("c5-ignored-{strategy:?}"));
        let (svc, data) = start_service(&repo, &format!("c5-data-{strategy:?}"));
        let (worker_id, wt, tab_id) = spawn_worker(&svc, "ignored collision worker");

        fs::write(repo.join("local.conf"), "LOCAL_SECRET=do-not-overwrite\n").unwrap();
        fs::write(wt.join("local.conf"), "worker-tracked-conf\n").unwrap();
        fs::write(wt.join("feature.txt"), "new feature\n").unwrap();
        git_ok(&wt, &["add", "-f", "local.conf", "feature.txt"]);
        git_ok(&wt, &["commit", "-m", "add local.conf and feature"]);
        finish_worker(&svc, &tab_id);

        let orig_head = git_ok(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        let outcome = merge_worktree_with_service(&svc, &merge_req(&worker_id, strategy, false)).unwrap();
        match &outcome {
            MergeOutcome::DirtyMainRepo { files, message, .. } => {
                assert!(files.iter().any(|f| f == "local.conf"), "local.conf must be listed: {files:?}");
                assert!(message.contains("ignored"), "message must mention ignored files: {message}");
            }
            other => panic!("{strategy:?}: expected DirtyMainRepo for ignored collision, got {other:?}"),
        }
        assert_eq!(
            fs::read_to_string(repo.join("local.conf")).unwrap(),
            "LOCAL_SECRET=do-not-overwrite\n",
            "local.conf must stay intact for {strategy:?}"
        );
        assert!(!repo.join("feature.txt").exists(), "merge must not land when ignored files collide");
        assert_repo_clean_at(&repo, &orig_head);
        cleanup_all(&svc, &repo, &data);
    }
}

// ---------------------------------------------------------------------------
// C3: worktree in-progress state and detached HEAD are refused before auto-commit
// ---------------------------------------------------------------------------

#[test]
fn merge_refuses_worktree_with_unresolved_merge_conflict_instead_of_committing_markers() {
    let repo = init_repo("c3-wt-conflict");
    let (svc, data) = start_service(&repo, "c3-wt-conflict-data");
    let (worker_id, wt, tab_id) = spawn_worker(&svc, "worktree conflict worker");

    fs::write(wt.join("base.txt"), "line1\nworker-side\nline3\n").unwrap();
    git_ok(&wt, &["add", "base.txt"]);
    git_ok(&wt, &["commit", "-m", "worker edit"]);
    finish_worker(&svc, &tab_id);

    fs::write(repo.join("base.txt"), "line1\nmain-side\nline3\n").unwrap();
    git_ok(&repo, &["add", "base.txt"]);
    git_ok(&repo, &["commit", "-m", "main edit"]);
    let orig_head = git_ok(&repo, &["rev-parse", "HEAD"]).trim().to_string();

    // Start a conflicting merge inside the worktree against main; leave it unresolved.
    let (merge_ok, _, _) = git_out(&wt, &["merge", "main"]);
    assert!(!merge_ok, "worktree merge against conflicting main should conflict");
    assert!(git_path_file_exists(&wt, "MERGE_HEAD"), "worktree must have MERGE_HEAD in its gitdir");
    assert!(fs::read_to_string(wt.join("base.txt")).unwrap().contains("<<<<<<< "));
    let wt_head_before = git_ok(&wt, &["rev-parse", "HEAD"]).trim().to_string();

    for strategy in [MergeStrategy::MergeNoFf, MergeStrategy::CherryPick] {
        let err = merge_worktree_with_service(&svc, &merge_req(&worker_id, strategy, false))
            .expect_err("merge must refuse a worktree with an in-progress merge");
        assert!(
            err.contains("in-progress") || err.contains("in progress"),
            "error must explain in-progress worktree state, got: {err}"
        );
    }
    assert_eq!(git_ok(&wt, &["rev-parse", "HEAD"]).trim(), wt_head_before, "worktree must not get auto-commit");
    assert!(git_path_file_exists(&wt, "MERGE_HEAD"), "worktree MERGE_HEAD must remain untouched");
    assert_repo_clean_at(&repo, &orig_head);

    cleanup_all(&svc, &repo, &data);
}

#[test]
fn merge_refuses_detached_head_worktree_without_auto_committing() {
    let repo = init_repo("c3-detached");
    let (svc, data) = start_service(&repo, "c3-detached-data");
    let (worker_id, wt, tab_id) = spawn_worker(&svc, "detached worker");

    fs::write(wt.join("detached_new.txt"), "work on detached HEAD\n").unwrap();
    git_ok(&wt, &["add", "detached_new.txt"]);
    git_ok(&wt, &["commit", "-m", "commit on branch first"]);
    finish_worker(&svc, &tab_id);
    // Detach at an earlier commit and leave an uncommitted file behind.
    git_ok(&wt, &["checkout", "--detach", "HEAD~1"]);
    fs::write(wt.join("uncommitted.txt"), "not committed\n").unwrap();
    let wt_head_before = git_ok(&wt, &["rev-parse", "HEAD"]).trim().to_string();
    let orig_head = git_ok(&repo, &["rev-parse", "HEAD"]).trim().to_string();

    let err = merge_worktree_with_service(&svc, &merge_req(&worker_id, MergeStrategy::MergeNoFf, false))
        .expect_err("detached HEAD worktree must be rejected");
    assert!(err.contains("detached HEAD"), "error must mention detached HEAD: {err}");
    assert!(!git_out(&wt, &["symbolic-ref", "--quiet", "HEAD"]).0, "worktree still detached");
    assert_eq!(git_ok(&wt, &["rev-parse", "HEAD"]).trim(), wt_head_before);
    assert!(fs::read_to_string(wt.join("uncommitted.txt")).is_ok());
    assert_repo_clean_at(&repo, &orig_head);

    cleanup_all(&svc, &repo, &data);
}

// ---------------------------------------------------------------------------
// C1: hook failures after state is dirty roll back and only claim clean when verified
// ---------------------------------------------------------------------------

#[test]
fn merge_hook_failure_after_staging_rolls_back_and_verifies_clean() {
    let repo = init_repo("c1-hook");
    let (svc, data) = start_service(&repo, "c1-hook-data");
    let (worker_id, wt, tab_id) = spawn_worker(&svc, "hook worker");
    fs::write(wt.join("feature.txt"), "feature\n").unwrap();
    git_ok(&wt, &["add", "feature.txt"]);
    git_ok(&wt, &["commit", "-m", "add feature"]);
    finish_worker(&svc, &tab_id);

    let orig_head = git_ok(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    let hooks_dir = install_hooks(&repo, &[
        ("pre-merge-commit", "exit 1"),
        ("commit-msg", "exit 1"),
    ]);

    // MergeNoFf triggers pre-merge-commit after MERGE_HEAD and staged files are written.
    let no_ff = merge_worktree_with_service(&svc, &merge_req(&worker_id, MergeStrategy::MergeNoFf, false)).unwrap();
    assert!(!matches!(no_ff, MergeOutcome::Merged { .. }), "failing hook must not merge");
    assert_repo_clean_at(&repo, &orig_head);
    assert!(!repo.join("feature.txt").exists(), "staged files from failed merge must be removed");

    // SquashMerge stages cleanly (pre-merge-commit does not run with --squash) then fails in commit-msg.
    let sq = merge_worktree_with_service(&svc, &merge_req(&worker_id, MergeStrategy::SquashMerge, false));
    match sq {
        Ok(o) => assert!(!matches!(o, MergeOutcome::Merged { .. }), "failing commit-msg must not merge"),
        Err(err) => assert!(
            err.contains("verified clean") || err.contains("clean"),
            "squash failure error should report clean rollback state: {err}"
        ),
    }
    assert_repo_clean_at(&repo, &orig_head);
    assert!(!repo.join("feature.txt").exists(), "squash staged files must be cleaned up");

    let _ = fs::remove_dir_all(&hooks_dir);
    cleanup_all(&svc, &repo, &data);
}

// ---------------------------------------------------------------------------
// C2: auto_clean failure after successful merge returns Ok(Merged) with message note
// and squash auto_clean still removes clean worktrees
// ---------------------------------------------------------------------------

#[test]
fn auto_clean_failure_returns_merged_outcome_with_warning_and_squash_cleans() {
    let repo = init_repo("c2-auto-clean");
    let (svc, data) = start_service(&repo, "c2-auto-clean-data");
    let (worker_id, wt, tab_id) = spawn_worker(&svc, "auto clean worker");
    fs::write(wt.join("auto_feature.txt"), "content\n").unwrap();
    git_ok(&wt, &["add", "auto_feature.txt"]);
    git_ok(&wt, &["commit", "-m", "auto feature"]);
    finish_worker(&svc, &tab_id);

    // Dirty the worktree from post-merge hook: runs after merge commit, before auto_clean.
    let wt_fwd = wt.to_string_lossy().replace('\\', "/");
    let hooks_dir = install_hooks(&repo, &[(
        "post-merge",
        &format!("printf 'hook change\\n' >> '{wt_fwd}/created_by_hook.txt'"),
    )]);

    let outcome = merge_worktree_with_service(&svc, &merge_req(&worker_id, MergeStrategy::MergeNoFf, true)).unwrap();
    match &outcome {
        MergeOutcome::Merged { cleaned, message, warning, .. } => {
            assert!(!cleaned, "auto_clean must not force-remove a worktree that became dirty");
            assert!(
                message.contains("automatic worktree cleanup was not completed"),
                "message must explain cleanup not completed: {message}"
            );
            assert!(warning.as_deref().unwrap_or("").contains("automatic worktree cleanup"));
        }
        other => panic!("merge itself landed so outcome must be Merged, got {other:?}"),
    }
    assert!(repo.join("auto_feature.txt").exists(), "merge commit must exist on main");
    assert!(wt.exists(), "worktree must not be force-deleted after merge");
    let rec = svc.list_all_workers().into_iter().find(|w| w.id == worker_id).unwrap();
    let wt_meta = rec.worktree.unwrap();
    assert!(wt_meta.merged && !wt_meta.cleaned);

    // Now squash-merge a second clean worker with auto_clean=true: clean worktree must be removed.
    let (w2, wt2, tab2) = spawn_worker(&svc, "clean squash");
    git_ok(&repo, &["config", "--unset", "core.hooksPath"]);
    let _ = &hooks_dir;
    fs::write(wt2.join("sq_clean.txt"), "sq\n").unwrap();
    git_ok(&wt2, &["add", "sq_clean.txt"]);
    git_ok(&wt2, &["commit", "-m", "sq clean"]);
    finish_worker(&svc, &tab2);
    let res2 = merge_worktree_with_service(&svc, &merge_req(&w2, MergeStrategy::SquashMerge, true)).unwrap();
    assert!(
        matches!(res2, MergeOutcome::Merged { cleaned: true, .. }),
        "clean squash auto_clean must remove worktree: {res2:?}"
    );
    assert!(!wt2.exists(), "squash auto_clean worktree directory removed");

    cleanup_all(&svc, &repo, &data);
}

// ---------------------------------------------------------------------------
// C6: diff.mnemonicPrefix=true in user config never corrupts review snapshots
// ---------------------------------------------------------------------------

#[test]
fn snapshot_forces_non_mnemonic_diff_prefixes_even_when_user_config_enables_them() {
    let repo = init_repo("c6-mnemonic");
    let (svc, data) = start_service(&repo, "c6-mnemonic-data");
    let (worker_id, wt, tab_id) = spawn_worker(&svc, "mnemonic worker");

    git_ok(&repo, &["config", "diff.mnemonicPrefix", "true"]);
    fs::write(wt.join("base.txt"), "line1\nmodified by worker\nline3\nline4\n").unwrap();
    fs::write(wt.join("second.txt"), "new file content\n").unwrap();
    git_ok(&wt, &["add", "."]);
    git_ok(&wt, &["commit", "-m", "edit two files"]);
    finish_worker(&svc, &tab_id);

    let base_ref = svc.list_all_workers().into_iter().find(|w| w.id == worker_id).unwrap()
        .worktree.unwrap().base_commit;
    let (_, raw, _) = git_out(&wt, &["diff", &base_ref]);
    assert!(
        raw.contains("w/base.txt") || raw.contains("i/base.txt"),
        "test precondition failed: expected git mnemonic prefixes in raw diff, got:\n{raw}"
    );

    let snap = load_worker_review_snapshot(&svc, &worker_id).unwrap();
    assert_eq!(snap.files.len(), 2, "must have exactly two changed files, got {:?}", snap.files.iter().map(|f| &f.path).collect::<Vec<_>>());
    let unique: HashSet<&str> = snap.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(unique.len(), snap.files.len(), "no duplicate file entries allowed");
    for f in &snap.files {
        assert!(!f.path.starts_with("w/") && !f.path.starts_with("i/"), "bad mnemonic path {}", f.path);
        assert!(f.diff_loaded, "file {} should be loaded", f.path);
        if !f.is_binary {
            assert!(!f.hunks.is_empty(), "text file {} must have hunks", f.path);
        }
    }
    let base_file = snap.files.iter().find(|f| f.path == "base.txt").unwrap();
    assert_eq!(base_file.path, "base.txt");

    let single = load_worker_single_file_diff(&svc, &worker_id, "base.txt").unwrap();
    assert_eq!(single.path, "base.txt");
    assert!(!single.hunks.is_empty(), "single file diff must parse hunks with mnemonicPrefix=true");

    cleanup_all(&svc, &repo, &data);
}
