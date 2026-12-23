//! Headless integration and unit tests for the bounded review & merge engine.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use crate::git::run_git_bounded;
use crate::lock::LockOrRecover;
use crate::orchestration::{
    OrchEvent, OrchRuntime, OrchestrationService, ParentSessionState, WorkerLaunch,
};

use super::*;

static SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "mt-review-test-{}-{tag}-{n}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn git_ok(cwd: &Path, args: &[&str]) -> String {
    let out = run_git_bounded(cwd, args, Duration::from_secs(15), 2 * 1024 * 1024).unwrap();
    assert!(
        out.success,
        "git {:?} failed in {}: stderr={} stdout={}",
        args,
        cwd.display(),
        out.stderr_lossy(),
        out.stdout_lossy()
    );
    out.stdout_lossy()
}

fn init_repo(tag: &str) -> PathBuf {
    let dir = temp_dir(tag);
    git_ok(&dir, &["init", "-b", "main"]);
    git_ok(&dir, &["config", "user.name", "Review Tester"]);
    git_ok(&dir, &["config", "user.email", "review@multiterminals.local"]);
    git_ok(&dir, &["config", "core.autocrlf", "false"]);
    fs::write(dir.join("base.txt"), "line1\nline2\nline3\n").unwrap();
    git_ok(&dir, &["add", "."]);
    git_ok(&dir, &["commit", "-m", "initial commit"]);
    dir
}

struct TestRuntime {
    roots: Vec<PathBuf>,
    events: Mutex<Vec<OrchEvent>>,
    prompts: Mutex<Vec<(String, String, String)>>,
}

impl TestRuntime {
    fn new(root: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            roots: vec![root],
            events: Mutex::new(Vec::new()),
            prompts: Mutex::new(Vec::new()),
        })
    }
}

impl OrchRuntime for TestRuntime {
    fn allowed_project_roots(&self) -> Vec<PathBuf> {
        self.roots.clone()
    }
    fn default_cwd_for_session(&self, _sid: &str) -> Option<PathBuf> {
        self.roots.first().cloned()
    }
    fn default_agent_for_session(&self, _sid: &str) -> Option<String> {
        Some("pi".to_string())
    }
    fn parent_session_state(&self, _sid: &str) -> ParentSessionState {
        ParentSessionState::TerminalOrOffline
    }
    fn spawn_worker_process(&self, _launch: &WorkerLaunch) -> Result<(), String> {
        Ok(())
    }
    fn send_prompt(&self, tab: &str, agent: &str, text: &str) -> Result<(), String> {
        self.prompts
            .lock_or_recover()
            .push((tab.to_string(), agent.to_string(), text.to_string()));
        Ok(())
    }
    fn stop_worker_process(&self, _tab: &str, _reason: &str) {}
    fn emit_event(&self, event: OrchEvent) {
        self.events.lock_or_recover().push(event);
    }
    fn list_models(&self, _agent: Option<&str>) -> Value {
        json!({})
    }
}

fn spawn_worktree_worker(svc: &OrchestrationService, task: &str) -> (String, PathBuf, String) {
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
    let (_, json_body) = resp.split_once("\r\n\r\n").unwrap();
    let val: Value = serde_json::from_str(json_body).unwrap();
    let worker_id = val["worker"]["id"].as_str().unwrap().to_string();
    let wt_path = PathBuf::from(val["worker"]["cwd"].as_str().unwrap());
    let tab_id = val["worker"]["tabId"].as_str().unwrap().to_string();
    (worker_id, wt_path, tab_id)
}

fn finish_worker(svc: &OrchestrationService, tab_id: &str) {
    svc.on_worker_turn_end_with_limit(tab_id, "finished task", false, false);
}

#[test]
fn review_snapshot_handles_uncommitted_committed_and_mixed_worker_states() {
    let repo = init_repo("worker-states");
    let data = temp_dir("worker-states-data");
    let rt = TestRuntime::new(repo.clone());
    let svc = OrchestrationService::start(&data, rt).unwrap();

    // 1. Pure uncommitted (modified + untracked)
    let (w1, wt1, tab1) = spawn_worktree_worker(&svc, "uncommitted only");
    fs::write(wt1.join("base.txt"), "line1\nchanged\nline3\n").unwrap();
    fs::write(wt1.join("notes.txt"), "alpha\nbeta\n").unwrap();
    finish_worker(&svc, &tab1);

    let snap1 = load_worker_review_snapshot(&svc, &w1).unwrap();
    assert!(snap1.commits.is_empty());
    assert!(snap1.has_uncommitted);
    assert!(!snap1.truncated);
    assert_eq!(snap1.files.len(), 2);
    let f_base = snap1.files.iter().find(|f| f.path == "base.txt").unwrap();
    assert_eq!(f_base.origin, ChangeOrigin::Uncommitted);
    assert_eq!(f_base.kind, FileChangeKind::Modified);
    assert_eq!(f_base.additions, 1);
    assert_eq!(f_base.deletions, 1);
    let f_notes = snap1.files.iter().find(|f| f.path == "notes.txt").unwrap();
    assert_eq!(f_notes.kind, FileChangeKind::Untracked);
    assert_eq!(f_notes.origin, ChangeOrigin::Uncommitted);
    assert_eq!(f_notes.hunks.len(), 1);
    assert_eq!(f_notes.hunks[0].lines.len(), 2);
    assert_eq!(f_notes.hunks[0].lines[0].new_line, Some(1));
    assert_eq!(f_notes.hunks[0].lines[1].new_line, Some(2));

    // 2. Pure multi-commit
    let (w2, wt2, tab2) = spawn_worktree_worker(&svc, "multi commits");
    fs::write(wt2.join("c1.txt"), "one\n").unwrap();
    git_ok(&wt2, &["add", "c1.txt"]);
    git_ok(&wt2, &["commit", "-m", "feat: first"]);
    fs::write(wt2.join("c2.txt"), "two\n").unwrap();
    git_ok(&wt2, &["add", "c2.txt"]);
    git_ok(&wt2, &["commit", "-m", "feat: second"]);
    finish_worker(&svc, &tab2);

    let snap2 = load_worker_review_snapshot(&svc, &w2).unwrap();
    assert_eq!(snap2.commits.len(), 2);
    assert_eq!(snap2.commits[0].subject, "feat: second");
    assert_eq!(snap2.commits[1].subject, "feat: first");
    assert!(!snap2.has_uncommitted);
    for f in &snap2.files {
        assert_eq!(f.origin, ChangeOrigin::Committed);
        assert_eq!(f.kind, FileChangeKind::Added);
    }

    // 3. Mixed state: committed-only + both + uncommitted-only
    let (w3, wt3, tab3) = spawn_worktree_worker(&svc, "mixed state");
    fs::write(wt3.join("only_committed.txt"), "committed\n").unwrap();
    fs::write(wt3.join("both.txt"), "v1\n").unwrap();
    git_ok(&wt3, &["add", "."]);
    git_ok(&wt3, &["commit", "-m", "commit step"]);
    fs::write(wt3.join("both.txt"), "v1\nv2 uncommitted\n").unwrap();
    fs::write(wt3.join("only_uncommitted.txt"), "draft\n").unwrap();
    finish_worker(&svc, &tab3);

    let snap3 = load_worker_review_snapshot(&svc, &w3).unwrap();
    assert_eq!(snap3.commits.len(), 1);
    assert!(snap3.has_uncommitted);
    let origins: HashMap<_, _> = snap3
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.origin))
        .collect();
    assert_eq!(origins.get("only_committed.txt"), Some(&ChangeOrigin::Committed));
    assert_eq!(origins.get("both.txt"), Some(&ChangeOrigin::Both));
    assert_eq!(
        origins.get("only_uncommitted.txt"),
        Some(&ChangeOrigin::Uncommitted)
    );

    svc.shutdown();
    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&data);
}

#[test]
fn review_snapshot_handles_unicode_paths_crlf_empty_lines_and_binary_untracked() {
    let repo = init_repo("unicode-crlf-bin");
    fs::create_dir_all(repo.join("目录")).unwrap();
    fs::write(
        repo.join("目录").join("中文文件.txt"),
        b"first\r\nold_mid\r\n\r\nlast\r\n",
    )
    .unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-m", "add unicode crlf file"]);

    // Modify unicode CRLF file: delete blank line and add a blank line.
    fs::write(
        repo.join("目录").join("中文文件.txt"),
        b"first\r\nnew_mid\r\n\r\n\r\nlast\r\n",
    )
    .unwrap();
    // Add untracked unicode text file & binary file containing NUL bytes (> 100 KiB).
    fs::write(repo.join("说明文档.md"), "标题\r\n第二行\r\n").unwrap();
    let mut bin_data = vec![0x89, b'P', b'N', b'G', 0x00, 0x01, 0x02, 0x03];
    bin_data.resize(128 * 1024, 0x42);
    fs::write(repo.join("image.bin"), &bin_data).unwrap();

    let target = ReviewTarget::Workspace {
        cwd: repo.display().to_string(),
        session_id: "sess-1".to_string(),
    };
    let snap = load_review_snapshot(&target).unwrap();
    assert!(snap.commits.is_empty());
    assert!(snap.has_uncommitted);

    let unicode_file = snap
        .files
        .iter()
        .find(|f| f.path == "目录/中文文件.txt")
        .expect("unicode path must not be octal-escaped");
    assert_eq!(unicode_file.origin, ChangeOrigin::Uncommitted);
    assert!(!unicode_file.hunks.is_empty());
    let lines = &unicode_file.hunks[0].lines;
    assert!(
        lines.iter().all(|l| !l.text.contains('\r')),
        "CRLF carriage returns must be stripped"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Add && l.text.is_empty()),
        "empty added line must be preserved as empty string"
    );

    let untracked_doc = snap
        .files
        .iter()
        .find(|f| f.path == "说明文档.md")
        .expect("untracked unicode path should be preserved");
    assert_eq!(untracked_doc.kind, FileChangeKind::Untracked);
    assert_eq!(untracked_doc.hunks[0].lines[0].text, "标题");
    assert_eq!(untracked_doc.hunks[0].lines[1].text, "第二行");

    let bin_file = snap
        .files
        .iter()
        .find(|f| f.path == "image.bin")
        .expect("binary untracked file should be listed");
    assert!(bin_file.is_binary);
    assert!(bin_file.hunks.is_empty());
    assert_eq!(bin_file.additions, 0);

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn review_truncates_large_diffs_and_loads_deferred_single_file_on_demand() {
    let repo = init_repo("large-trunc");

    // 1. Untracked file > 500 lines -> capped at 500 lines and marked truncated.
    let mut big_untracked = String::new();
    for i in 1..=650 {
        big_untracked.push_str(&format!("untracked line {i}\n"));
    }
    fs::write(repo.join("big_untracked.txt"), &big_untracked).unwrap();

    // 2. Large tracked files pushing total diff past 2 MiB so a trailing file is deferred.
    let chunk = "A".repeat(120);
    let mut heavy_body = String::new();
    for i in 0..9_000 {
        heavy_body.push_str(&format!("{i:05}:{chunk}\n"));
    }
    fs::write(repo.join("01_heavy.txt"), "seed\n").unwrap();
    fs::write(repo.join("02_heavy.txt"), "seed\n").unwrap();
    fs::write(repo.join("zz_tail.txt"), "before\n").unwrap();
    git_ok(&repo, &["add", "01_heavy.txt", "02_heavy.txt", "zz_tail.txt"]);
    git_ok(&repo, &["commit", "-m", "seed large files"]);

    fs::write(repo.join("01_heavy.txt"), &heavy_body).unwrap();
    fs::write(repo.join("02_heavy.txt"), &heavy_body).unwrap();
    fs::write(repo.join("zz_tail.txt"), "before\nafter tail change\n").unwrap();

    let target = ReviewTarget::Workspace {
        cwd: repo.display().to_string(),
        session_id: "sess-large".to_string(),
    };
    let snap = load_review_snapshot(&target).unwrap();
    assert!(snap.truncated, "overall snapshot should report truncation");

    let big_u = snap
        .files
        .iter()
        .find(|f| f.path == "big_untracked.txt")
        .unwrap();
    assert!(big_u.truncated);
    assert_eq!(big_u.hunks[0].lines.len(), 500);

    let heavy1 = snap
        .files
        .iter()
        .find(|f| f.path == "01_heavy.txt")
        .unwrap();
    assert!(heavy1.truncated, "file exceeding 512 KiB / 4000 lines must be truncated");
    let parsed_lines: usize = heavy1.hunks.iter().map(|h| h.lines.len()).sum();
    assert!(parsed_lines <= MAX_FILE_DIFF_LINES);

    let tail_summary = snap
        .files
        .iter()
        .find(|f| f.path == "zz_tail.txt")
        .unwrap();
    assert!(
        !tail_summary.diff_loaded,
        "trailing file past 2 MiB full-diff cap should be deferred"
    );
    assert_eq!(tail_summary.additions, 1);

    // On-demand single-file load fetches exact hunks for the deferred file.
    let tail_loaded = load_single_file_diff(&target, "zz_tail.txt").unwrap();
    assert!(tail_loaded.diff_loaded);
    assert!(!tail_loaded.truncated);
    assert_eq!(tail_loaded.hunks.len(), 1);
    assert!(tail_loaded.hunks[0]
        .lines
        .iter()
        .any(|l| l.kind == DiffLineKind::Add && l.text == "after tail change"));

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn merge_guards_block_dirty_repo_branch_mismatch_and_in_progress_merge() {
    let repo = init_repo("merge-guards");
    let data = temp_dir("merge-guards-data");
    let rt = TestRuntime::new(repo.clone());
    let svc = OrchestrationService::start(&data, rt).unwrap();

    let (wid, wt, tab) = spawn_worktree_worker(&svc, "guard checks");
    fs::write(wt.join("feature.txt"), "new feature\n").unwrap();

    // Active worker is rejected.
    let active_err = merge_worktree_with_service(
        &svc,
        &WorktreeMergeRequest {
            worker_id: wid.clone(),
            strategy: MergeStrategy::MergeNoFf,
            auto_clean: false,
            allow_branch_mismatch: false,
            commit_message: None,
        },
    );
    assert!(active_err.is_err());
    finish_worker(&svc, &tab);

    // 1a. Dirty main repo (> 5 tracked staged changes) -> returns first 5 with real total=7.
    for i in 1..=7 {
        let name = format!("dirty_{i}.tmp");
        fs::write(repo.join(&name), "keep\n").unwrap();
        git_ok(&repo, &["add", &name]);
    }
    let dirty_out = merge_worktree_with_service(
        &svc,
        &WorktreeMergeRequest {
            worker_id: wid.clone(),
            strategy: MergeStrategy::MergeNoFf,
            auto_clean: false,
            allow_branch_mismatch: false,
            commit_message: None,
        },
    )
    .unwrap();
    match dirty_out {
        MergeOutcome::DirtyMainRepo { files, total, .. } => {
            assert_eq!(files.len(), 5);
            assert_eq!(total, 7);
        }
        other => panic!("expected DirtyMainRepo, got {other:?}"),
    }
    git_ok(&repo, &["reset", "--hard", "HEAD"]);
    for i in 1..=7 {
        let _ = fs::remove_file(repo.join(format!("dirty_{i}.tmp")));
    }

    // 1b. Conflicting untracked file in main repo (same path as incoming feature.txt) -> hard rejected.
    fs::write(repo.join("feature.txt"), "local untracked conflict\n").unwrap();
    let conflict_untracked = merge_worktree_with_service(
        &svc,
        &WorktreeMergeRequest {
            worker_id: wid.clone(),
            strategy: MergeStrategy::MergeNoFf,
            auto_clean: false,
            allow_branch_mismatch: false,
            commit_message: None,
        },
    )
    .unwrap();
    match conflict_untracked {
        MergeOutcome::DirtyMainRepo { files, total, message } => {
            assert_eq!(files, vec!["feature.txt".to_string()]);
            assert_eq!(total, 1);
            assert!(message.contains("untracked"));
        }
        other => panic!("expected DirtyMainRepo for conflicting untracked file, got {other:?}"),
    }
    fs::remove_file(repo.join("feature.txt")).unwrap();
    // 2. Main repo in-progress merge (MERGE_HEAD present) -> blocked WITHOUT aborting user's merge!
    git_ok(&repo, &["checkout", "-b", "user-side"]);
    fs::write(repo.join("base.txt"), "user side conflict\n").unwrap();
    git_ok(&repo, &["commit", "-am", "user side"]);
    git_ok(&repo, &["checkout", "main"]);
    fs::write(repo.join("base.txt"), "main side conflict\n").unwrap();
    git_ok(&repo, &["commit", "-am", "main side"]);
    let conflict_run = run_git_bounded(
        &repo,
        &["merge", "user-side"],
        Duration::from_secs(10),
        64 * 1024,
    )
    .unwrap();
    assert!(!conflict_run.success);
    assert!(repo.join(".git").join("MERGE_HEAD").exists());

    let in_prog = merge_worktree_with_service(
        &svc,
        &WorktreeMergeRequest {
            worker_id: wid.clone(),
            strategy: MergeStrategy::MergeNoFf,
            auto_clean: false,
            allow_branch_mismatch: false,
            commit_message: None,
        },
    )
    .unwrap();
    match in_prog {
        MergeOutcome::RepoMergeInProgress { state, .. } => assert_eq!(state, "merge"),
        other => panic!("expected RepoMergeInProgress, got {other:?}"),
    }
    assert!(
        repo.join(".git").join("MERGE_HEAD").exists(),
        "must NEVER run git merge --abort on user's in-progress merge"
    );
    git_ok(&repo, &["merge", "--abort"]);

    // 3. Branch mismatch -> blocked when allow_branch_mismatch=false, allowed when true.
    git_ok(&repo, &["checkout", "user-side"]);
    let mismatch = merge_worktree_with_service(
        &svc,
        &WorktreeMergeRequest {
            worker_id: wid.clone(),
            strategy: MergeStrategy::MergeNoFf,
            auto_clean: false,
            allow_branch_mismatch: false,
            commit_message: None,
        },
    )
    .unwrap();
    match mismatch {
        MergeOutcome::BranchMismatch {
            expected, actual, ..
        } => {
            assert_eq!(expected, "main");
            assert_eq!(actual, "user-side");
        }
        other => panic!("expected BranchMismatch, got {other:?}"),
    }

    let allowed = merge_worktree_with_service(
        &svc,
        &WorktreeMergeRequest {
            worker_id: wid.clone(),
            strategy: MergeStrategy::MergeNoFf,
            auto_clean: false,
            allow_branch_mismatch: true,
            commit_message: None,
        },
    )
    .unwrap();
    assert!(matches!(allowed, MergeOutcome::Merged { .. }));
    assert!(repo.join("feature.txt").exists());

    svc.shutdown();
    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&data);
}

#[test]
fn merge_strategies_succeed_emit_events_auto_clean_and_rollback_conflicts_cleanly() {
    let repo = init_repo("merge-strategies");
    let data = temp_dir("merge-strategies-data");
    let rt = TestRuntime::new(repo.clone());
    let svc = OrchestrationService::start(&data, rt.clone()).unwrap();

    // NothingToMerge case
    let (w0, _wt0, tab0) = spawn_worktree_worker(&svc, "no-op worker");
    finish_worker(&svc, &tab0);
    let noop = merge_worktree_with_service(
        &svc,
        &WorktreeMergeRequest {
            worker_id: w0.clone(),
            strategy: MergeStrategy::MergeNoFf,
            auto_clean: false,
            allow_branch_mismatch: false,
            commit_message: None,
        },
    )
    .unwrap();
    assert!(matches!(noop, MergeOutcome::NothingToMerge { .. }));

    // 1. MergeNoFf success (with uncommitted file auto-committed) + WorkerUpdated event
    let (w1, wt1, tab1) = spawn_worktree_worker(&svc, "merge no-ff");
    fs::write(wt1.join("m1.txt"), "from w1\n").unwrap();
    finish_worker(&svc, &tab1);

    let res1 = merge_worktree_with_service(
        &svc,
        &WorktreeMergeRequest {
            worker_id: w1.clone(),
            strategy: MergeStrategy::MergeNoFf,
            auto_clean: false,
            allow_branch_mismatch: false,
            commit_message: None,
        },
    )
    .unwrap();
    match res1 {
        MergeOutcome::Merged {
            strategy,
            auto_committed,
            cleaned,
            ..
        } => {
            assert_eq!(strategy, MergeStrategy::MergeNoFf);
            assert!(auto_committed);
            assert!(!cleaned);
        }
        other => panic!("expected Merged, got {other:?}"),
    }
    let parents = git_ok(&repo, &["rev-list", "--parents", "-n", "1", "HEAD"]);
    assert_eq!(
        parents.split_whitespace().count(),
        3,
        "MergeNoFf must create a 2-parent merge commit"
    );
    let w1_rec = svc
        .list_all_workers()
        .into_iter()
        .find(|w| w.id == w1)
        .unwrap();
    assert!(w1_rec.worktree.as_ref().unwrap().merged);
    assert!(rt.events.lock_or_recover().iter().any(|e| matches!(
        e,
        OrchEvent::WorkerUpdated { worker } if worker.id == w1 && worker.worktree.as_ref().is_some_and(|wt| wt.merged)
    )));

    // 2. SquashMerge success (2 commits squashed into 1)
    let (w2, wt2, tab2) = spawn_worktree_worker(&svc, "squash worker");
    fs::write(wt2.join("sq1.txt"), "s1\n").unwrap();
    git_ok(&wt2, &["add", "sq1.txt"]);
    git_ok(&wt2, &["commit", "-m", "squash part 1"]);
    fs::write(wt2.join("sq2.txt"), "s2\n").unwrap();
    git_ok(&wt2, &["add", "sq2.txt"]);
    git_ok(&wt2, &["commit", "-m", "squash part 2"]);
    finish_worker(&svc, &tab2);

    let before_sq = git_ok(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    let res2 = merge_worktree_with_service(
        &svc,
        &WorktreeMergeRequest {
            worker_id: w2.clone(),
            strategy: MergeStrategy::SquashMerge,
            auto_clean: false,
            allow_branch_mismatch: false,
            commit_message: Some("feat: custom squash message".into()),
        },
    )
    .unwrap();
    assert!(matches!(
        res2,
        MergeOutcome::Merged {
            strategy: MergeStrategy::SquashMerge,
            commit_count: 2,
            ..
        }
    ));
    let sq_count = git_ok(&repo, &["rev-list", "--count", &format!("{before_sq}..HEAD")]);
    assert_eq!(sq_count.trim(), "1", "SquashMerge must add exactly 1 commit");
    assert!(repo.join("sq1.txt").exists() && repo.join("sq2.txt").exists());
    let sq_subject = git_ok(&repo, &["log", "-1", "--pretty=%s"]);
    assert_eq!(sq_subject.trim(), "feat: custom squash message");

    // 3. CherryPick success + auto_clean=true
    let (w3, wt3, tab3) = spawn_worktree_worker(&svc, "cherry-pick worker");
    fs::write(wt3.join("cp1.txt"), "c1\n").unwrap();
    git_ok(&wt3, &["add", "cp1.txt"]);
    git_ok(&wt3, &["commit", "-m", "cp commit 1"]);
    fs::write(wt3.join("cp2.txt"), "c2\n").unwrap();
    git_ok(&wt3, &["add", "cp2.txt"]);
    git_ok(&wt3, &["commit", "-m", "cp commit 2"]);
    finish_worker(&svc, &tab3);

    let before_cp = git_ok(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    let res3 = merge_worktree_with_service(
        &svc,
        &WorktreeMergeRequest {
            worker_id: w3.clone(),
            strategy: MergeStrategy::CherryPick,
            auto_clean: true,
            allow_branch_mismatch: false,
            commit_message: None,
        },
    )
    .unwrap();
    assert!(matches!(
        res3,
        MergeOutcome::Merged {
            strategy: MergeStrategy::CherryPick,
            commit_count: 2,
            cleaned: true,
            ..
        }
    ));
    let cp_count = git_ok(&repo, &["rev-list", "--count", &format!("{before_cp}..HEAD")]);
    assert_eq!(cp_count.trim(), "2", "CherryPick must replay both commits");
    assert!(!wt3.exists(), "auto_clean must remove the worktree directory");
    let w3_rec = svc
        .list_all_workers()
        .into_iter()
        .find(|w| w.id == w3)
        .unwrap();
    assert!(w3_rec.worktree.as_ref().unwrap().cleaned);

    // 4. Conflict auto-rollback for ALL 3 strategies: HEAD & working tree stay completely clean!
    let (wc, wtc, tabc) = spawn_worktree_worker(&svc, "conflicting worker");
    fs::write(wtc.join("base.txt"), "worker conflicting content\n").unwrap();
    git_ok(&wtc, &["add", "base.txt"]);
    git_ok(&wtc, &["commit", "-m", "worker conflict edit"]);
    finish_worker(&svc, &tabc);

    // Advance main with a conflicting edit on base.txt.
    fs::write(repo.join("base.txt"), "main conflicting content\n").unwrap();
    git_ok(&repo, &["commit", "-am", "main conflict edit"]);
    let orig_head = git_ok(&repo, &["rev-parse", "HEAD"]).trim().to_string();

    for strategy in [
        MergeStrategy::MergeNoFf,
        MergeStrategy::SquashMerge,
        MergeStrategy::CherryPick,
    ] {
        let outcome = merge_worktree_with_service(
            &svc,
            &WorktreeMergeRequest {
                worker_id: wc.clone(),
                strategy,
                auto_clean: false,
                allow_branch_mismatch: false,
                commit_message: None,
            },
        )
        .unwrap();
        match outcome {
            MergeOutcome::Conflicts { files, .. } => {
                assert!(
                    files.contains(&"base.txt".to_string()),
                    "strategy {strategy:?} must report base.txt conflict, got {files:?}"
                );
            }
            other => panic!("expected Conflicts for {strategy:?}, got {other:?}"),
        }
        let head_after = git_ok(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        assert_eq!(
            head_after, orig_head,
            "HEAD must stay unchanged after {strategy:?} rollback"
        );
        let status_after = git_ok(&repo, &["status", "--porcelain"]);
        assert!(
            status_after.trim().is_empty(),
            "working tree must stay clean after {strategy:?} rollback, got: {status_after}"
        );
        assert!(!repo.join(".git").join("MERGE_HEAD").exists());
        assert!(!repo.join(".git").join("CHERRY_PICK_HEAD").exists());
    }

    svc.shutdown();
    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&data);
}

#[test]
fn prompt_formatters_group_by_file_preserve_fences_and_format_conflicts() {
    let target = ReviewTarget::Worker {
        worker_id: "wrk-abc123".to_string(),
    };
    let comments = vec![
        ReviewComment {
            id: "c1".into(),
            path: "src/b.rs".into(),
            side: LineSide::New,
            start_line: 20,
            end_line: 22,
            excerpt: "let s = \"```fence```\";".into(),
            body: "Avoid magic literal.".into(),
        },
        ReviewComment {
            id: "c2".into(),
            path: "src/a.rs".into(),
            side: LineSide::Old,
            start_line: 5,
            end_line: 5,
            excerpt: "old_fn()".into(),
            body: "Keep backwards compatibility.".into(),
        },
        ReviewComment {
            id: "c3".into(),
            path: "src/b.rs".into(),
            side: LineSide::New,
            start_line: 3,
            end_line: 6,
            excerpt: "fn init() {}".into(),
            body: "Document invariants.".into(),
        },
    ];

    let prompt = format_review_prompt(&target, &comments, Some("Overall looks solid."));
    assert!(prompt.contains("wrk-abc123"));
    assert!(prompt.contains("## General Note\n\nOverall looks solid."));
    let idx_b_early = prompt.find("### src/b.rs:L3-L6").unwrap();
    let idx_b_late = prompt.find("### src/b.rs:L20-L22").unwrap();
    let idx_a = prompt.find("### src/a.rs:L5 (old)").unwrap();
    assert!(!prompt.contains("L5-L5"), "single-line comment must format as L5, not L5-L5");
    assert!(idx_b_early < idx_b_late, "comments in same file should be ordered by line");
    assert!(idx_b_late < idx_a, "files should be grouped in first-seen order");
    assert!(
        prompt.contains("````\nlet s = \"```fence```\";\n````"),
        "fence must expand when excerpt contains triple backticks"
    );

    let conflict_prompt = format_conflict_prompt(
        "wrk-abc123",
        &["src/lib.rs".into(), "Cargo.toml".into()],
        Some("main"),
    );
    assert!(conflict_prompt.contains("wrk-abc123"));
    assert!(conflict_prompt.contains("branch `main`"));
    assert!(conflict_prompt.contains("- `src/lib.rs`"));
    assert!(conflict_prompt.contains("- `Cargo.toml`"));
}

#[test]
fn diff_parser_handles_invalid_utf8_renames_binaries_and_empty_hunk_lines() {
    let mut raw: Vec<u8> = Vec::new();
    raw.extend_from_slice(
        concat!(
            "diff --git a/old_name.txt b/new_name.txt\r\n",
            "similarity index 80%\r\n",
            "rename from old_name.txt\r\n",
            "rename to new_name.txt\r\n",
            "--- a/old_name.txt\r\n",
            "+++ b/new_name.txt\r\n",
            "@@ -1,3 +1,3 @@\r\n",
            "-\r\n",
            "+\r\n",
            " keep ",
        )
        .as_bytes(),
    );
    raw.extend_from_slice(&[0xff, 0xfe]);
    raw.extend_from_slice(
        concat!(
            "\r\n",
            "-old\r\n",
            "+new\r\n",
            "diff --git a/logo.png b/logo.png\r\n",
            "Binary files a/logo.png and b/logo.png differ\r\n",
        )
        .as_bytes(),
    );

    let files = parse_unified_diff(&raw);
    assert_eq!(files.len(), 2);

    let renamed = &files[0];
    assert_eq!(renamed.path, "new_name.txt");
    assert_eq!(renamed.old_path.as_deref(), Some("old_name.txt"));
    assert_eq!(
        renamed.kind,
        FileChangeKind::Renamed {
            from: "old_name.txt".to_string()
        }
    );
    assert_eq!(renamed.additions, 2);
    assert_eq!(renamed.deletions, 2);
    let lines = &renamed.hunks[0].lines;
    assert_eq!(lines[0].kind, DiffLineKind::Del);
    assert_eq!(lines[0].old_line, Some(1));
    assert_eq!(lines[0].text, "");
    assert_eq!(lines[1].kind, DiffLineKind::Add);
    assert_eq!(lines[1].new_line, Some(1));
    assert_eq!(lines[1].text, "");
    assert_eq!(lines[2].kind, DiffLineKind::Context);
    assert_eq!(lines[2].old_line, Some(2));
    assert_eq!(lines[2].new_line, Some(2));
    assert!(lines[2].text.contains('\u{FFFD}'));

    let bin = &files[1];
    assert_eq!(bin.path, "logo.png");
    assert!(bin.is_binary);
    assert!(bin.hunks.is_empty());
}

#[test]
fn worktree_diff_reads_untracked_binary_bounded_without_dumping_raw_bytes() {
    let repo = init_repo("wt-diff-bin");
    let data = temp_dir("wt-diff-bin-data");
    let rt = TestRuntime::new(repo.clone());
    let svc = OrchestrationService::start(&data, rt).unwrap();

    let (wid, wt, tab) = spawn_worktree_worker(&svc, "binary untracked");
    let mut blob = vec![0u8, 1, 2, 3, 4];
    blob.resize(256 * 1024, 0xAB);
    fs::write(wt.join("blob.dat"), &blob).unwrap();
    finish_worker(&svc, &tab);

    let snap = svc.worktree_diff(&wid).unwrap();
    assert!(snap.changed_files.contains(&"blob.dat".to_string()));
    assert!(snap.diff.contains("Binary file (untracked)"));

    svc.shutdown();
    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&data);
}

#[test]
fn merge_allows_unrelated_untracked_files_with_warning_and_snapshot_reports_them() {
    let repo = init_repo("merge-unrelated-untracked");
    let data = temp_dir("merge-unrelated-untracked-data");
    let rt = TestRuntime::new(repo.clone());
    let svc = OrchestrationService::start(&data, rt).unwrap();

    let (wid, wt, tab) = spawn_worktree_worker(&svc, "unrelated untracked");
    fs::write(wt.join("worker_only.txt"), "from worker\n").unwrap();
    finish_worker(&svc, &tab);

    // Add 6 unrelated untracked files in the main repository.
    for i in 1..=6 {
        fs::write(repo.join(format!("scratch_{i}.log")), "local scratch\n").unwrap();
    }

    let snap = load_worker_review_snapshot(&svc, &wid).unwrap();
    assert_eq!(snap.main_repo_untracked_files.len(), 5);
    assert_eq!(snap.main_repo_untracked_total, 6);

    let outcome = merge_worktree_with_service(
        &svc,
        &WorktreeMergeRequest {
            worker_id: wid.clone(),
            strategy: MergeStrategy::MergeNoFf,
            auto_clean: false,
            allow_branch_mismatch: false,
            commit_message: None,
        },
    )
    .unwrap();
    match outcome {
        MergeOutcome::Merged { warning, .. } => {
            let warn = warning.expect("expected warning about unrelated untracked files");
            assert!(warn.contains("6"), "warning should mention count: {warn}");
        }
        other => panic!("expected Merged despite unrelated untracked files, got {other:?}"),
    }
    assert!(repo.join("worker_only.txt").exists());
    assert!(repo.join("scratch_1.log").exists());

    svc.shutdown();
    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&data);
}
