//! Unit & CLI tests for `POST /v1/orch/cleanup` and `mt-orch cleanup`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use mt_host::git_worktree::{branch_exists, git_stdout, list_worktrees};
use serde_json::{json, Value};

use super::tests::{raw_http, temp_dir, FakeRuntime};
use super::*;

fn init_git_repo(tag: &str) -> PathBuf {
    let root = temp_dir(tag);
    git_stdout(&root, &["init"]).unwrap();
    git_stdout(&root, &["config", "user.name", "Tester"]).unwrap();
    git_stdout(&root, &["config", "user.email", "tester@example.com"]).unwrap();
    fs::write(root.join("README.md"), "hello\n").unwrap();
    git_stdout(&root, &["add", "."]).unwrap();
    git_stdout(&root, &["commit", "-m", "init"]).unwrap();
    root
}

fn spawn_worktree_worker(svc: &OrchestrationService, parent: &str, title: &str) -> Value {
    let auth = format!("Bearer {}", svc.token());
    let (st, res) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", parent),
            ("X-MT-Orch-Role", "coordinator"),
        ],
        Some(&json!({ "task": title, "title": title, "worktree": true }).to_string()),
    );
    assert_eq!(st, 200, "spawn failed: {res}");
    res["worker"].clone()
}

fn post_worker_done(svc: &OrchestrationService, worker: &Value) {
    let auth = format!("Bearer {}", svc.token());
    let (st, res) = raw_http(
        svc.addr,
        "POST",
        "/v1/done",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", worker["sessionId"].as_str().unwrap()),
            ("X-MT-Worker-Id", worker["id"].as_str().unwrap()),
            ("X-MT-Orch-Role", "worker"),
        ],
        Some(&json!({ "summary": "done", "status": "completed" }).to_string()),
    );
    assert_eq!(st, 200, "done failed: {res}");
}

fn post_worker_ask(svc: &OrchestrationService, worker: &Value) {
    let auth = format!("Bearer {}", svc.token());
    let (st, res) = raw_http(
        svc.addr,
        "POST",
        "/v1/ask",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", worker["sessionId"].as_str().unwrap()),
            ("X-MT-Worker-Id", worker["id"].as_str().unwrap()),
            ("X-MT-Orch-Role", "worker"),
        ],
        Some(&json!({ "question": "Need input?", "options": ["Yes", "No"] }).to_string()),
    );
    assert_eq!(st, 200, "ask failed: {res}");
}

fn post_cleanup(svc: &OrchestrationService, parent: &str, payload: Option<Value>) -> (u16, Value) {
    let auth = format!("Bearer {}", svc.token());
    let body = payload.map(|v| v.to_string());
    raw_http(
        svc.addr,
        "POST",
        "/v1/orch/cleanup",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", parent),
            ("X-MT-Orch-Role", "coordinator"),
        ],
        body.as_deref(),
    )
}

fn add_raw_worktree(repo: &Path, path: &Path, branch: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let path_str = path.to_string_lossy().to_string();
    git_stdout(repo, &["worktree", "add", "-b", branch, &path_str, "HEAD"]).unwrap();
}

#[test]
fn cleanup_dry_run_previews_without_modifying_disk_or_branches() {
    let root = init_git_repo("cleanup-dry-repo");
    let data = temp_dir("cleanup-dry-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();

    let w = spawn_worktree_worker(&svc, "p-dry", "dry-run worker");
    let wid = w["id"].as_str().unwrap().to_string();
    let wpath = PathBuf::from(w["cwd"].as_str().unwrap());
    let wbranch = w["worktree"]["branch"].as_str().unwrap().to_string();
    post_worker_done(&svc, &w);

    let (st, res) = post_cleanup(&svc, "p-dry", Some(json!({ "dryRun": true })));
    assert_eq!(st, 200, "cleanup dry-run failed: {res}");
    assert_eq!(res["ok"], true);
    assert_eq!(res["dryRun"], true);
    assert!(res["errors"].as_array().unwrap().is_empty());
    assert!(
        res["removed"].as_array().unwrap().iter().any(|r| r["id"] == wid && r["branch"] == wbranch),
        "expected {wid} in dry-run removed list: {res}"
    );
    assert!(wpath.exists(), "dry-run must not delete worktree directory");
    assert!(branch_exists(&root, &wbranch), "dry-run must not delete git branch");

    svc.shutdown();
    let _ = fs::remove_dir_all(&data);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cleanup_protects_active_running_and_waiting_answer_workers() {
    let root = init_git_repo("cleanup-active-repo");
    let data = temp_dir("cleanup-active-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();

    let running = spawn_worktree_worker(&svc, "p-act", "running worker");
    let waiting = spawn_worktree_worker(&svc, "p-act", "waiting worker");
    post_worker_ask(&svc, &waiting);

    let r_id = running["id"].as_str().unwrap();
    let r_path = PathBuf::from(running["cwd"].as_str().unwrap());
    let r_branch = running["worktree"]["branch"].as_str().unwrap();
    let w_id = waiting["id"].as_str().unwrap();
    let w_path = PathBuf::from(waiting["cwd"].as_str().unwrap());
    let w_branch = waiting["worktree"]["branch"].as_str().unwrap();

    // Even with includeDirty=true, active workers (Running & WaitingAnswer) must never be touched.
    let (st, res) = post_cleanup(&svc, "p-act", Some(json!({ "includeDirty": true })));
    assert_eq!(st, 200, "cleanup failed: {res}");
    assert_eq!(res["ok"], true);
    assert!(res["removed"].as_array().unwrap().is_empty(), "active workers must not be removed: {res}");
    let skipped = res["skipped"].as_array().unwrap();
    assert!(skipped.iter().any(|s| s["id"] == r_id && s["reason"] == "active worker"), "missing running skip: {res}");
    assert!(skipped.iter().any(|s| s["id"] == w_id && s["reason"] == "active worker"), "missing waiting skip: {res}");
    assert!(r_path.exists() && branch_exists(&root, r_branch));
    assert!(w_path.exists() && branch_exists(&root, w_branch));

    // A worker caller must be forbidden from invoking cleanup.
    let auth = format!("Bearer {}", svc.token());
    let (wst, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/orch/cleanup",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", running["sessionId"].as_str().unwrap()),
            ("X-MT-Worker-Id", r_id),
            ("X-MT-Orch-Role", "worker"),
        ],
        Some("{}"),
    );
    assert_eq!(wst, 403, "worker role must not be allowed to run cleanup");

    svc.shutdown();
    let _ = fs::remove_dir_all(&data);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cleanup_protects_non_wrk_and_outside_worktrees_root_paths() {
    let root = init_git_repo("cleanup-guard-repo");
    let data = temp_dir("cleanup-guard-data");
    let outside = temp_dir("cleanup-guard-outside");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();

    // 1. User manual worktree outside worktrees_dir (like MultiTerminals-bot-coordinator).
    let manual_outside = outside.join("MultiTerminals-bot-coordinator");
    add_raw_worktree(&root, &manual_outside, "feature/bot-coordinator");

    // 2. Worktree outside worktrees_dir that happens to use a `mt-worker/wrk-*` branch.
    let escaped_wt = outside.join("wrk-outside-manual");
    add_raw_worktree(&root, &escaped_wt, "mt-worker/wrk-outside-manual");

    // 3. Non-`wrk-*` directory inside worktrees_dir.
    let manual_inside = svc.worktrees_dir().join("keep-manual-wt");
    add_raw_worktree(&root, &manual_inside, "feature/manual-inside");

    let (st, res) = post_cleanup(&svc, "p-guard", Some(json!({ "includeDirty": true })));
    assert_eq!(st, 200, "cleanup failed: {res}");
    assert_eq!(res["ok"], true);
    assert!(res["removed"].as_array().unwrap().is_empty(), "protected paths must never be removed: {res}");

    let skipped = res["skipped"].as_array().unwrap();
    assert!(
        skipped.iter().any(|s| s["id"] == "wrk-outside-manual" && s["reason"] == "outside worktrees root"),
        "expected outside mt-worker worktree to be skipped: {res}"
    );
    assert!(
        skipped.iter().any(|s| s["id"] == "keep-manual-wt" && s["reason"] == "non-wrk path"),
        "expected non-wrk dir to be skipped: {res}"
    );

    // Every protected directory & branch must remain intact.
    assert!(root.exists());
    assert!(manual_outside.exists() && branch_exists(&root, "feature/bot-coordinator"));
    assert!(escaped_wt.exists() && branch_exists(&root, "mt-worker/wrk-outside-manual"));
    assert!(manual_inside.exists() && branch_exists(&root, "feature/manual-inside"));

    svc.shutdown();
    let _ = fs::remove_dir_all(&outside);
    let _ = fs::remove_dir_all(&data);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cleanup_skips_dirty_by_default_and_removes_with_include_dirty() {
    let root = init_git_repo("cleanup-dirty-repo");
    let data = temp_dir("cleanup-dirty-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();

    let w = spawn_worktree_worker(&svc, "p-dirty", "dirty worker");
    let wid = w["id"].as_str().unwrap().to_string();
    let wpath = PathBuf::from(w["cwd"].as_str().unwrap());
    let wbranch = w["worktree"]["branch"].as_str().unwrap().to_string();
    post_worker_done(&svc, &w);

    // Leave an uncommitted file in the completed worktree.
    fs::write(wpath.join("uncommitted.txt"), "wip changes\n").unwrap();

    // Default cleanup skips dirty worktrees.
    let (st1, res1) = post_cleanup(&svc, "p-dirty", None);
    assert_eq!(st1, 200, "default cleanup failed: {res1}");
    assert!(res1["removed"].as_array().unwrap().is_empty(), "dirty worktree must be skipped by default: {res1}");
    assert!(
        res1["skipped"].as_array().unwrap().iter().any(|s| s["id"] == wid && s["reason"] == "dirty worktree"),
        "expected dirty skip: {res1}"
    );
    assert!(wpath.exists() && branch_exists(&root, &wbranch));

    // With includeDirty=true, the dirty worktree and its mt-worker branch are removed.
    let (st2, res2) = post_cleanup(&svc, "p-dirty", Some(json!({ "includeDirty": true })));
    assert_eq!(st2, 200, "force cleanup failed: {res2}");
    assert_eq!(res2["ok"], true);
    assert!(
        res2["removed"].as_array().unwrap().iter().any(|r| r["id"] == wid && r["branchDeleted"] == true),
        "expected dirty worktree to be removed with includeDirty=true: {res2}"
    );
    assert!(!wpath.exists(), "dirty worktree directory should be gone after force cleanup");
    assert!(!branch_exists(&root, &wbranch), "dirty worktree branch should be deleted after force cleanup");

    svc.shutdown();
    let _ = fs::remove_dir_all(&data);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cleanup_removes_clean_completed_and_orphan_worktrees_and_deletes_branches() {
    let root = init_git_repo("cleanup-clean-repo");
    let data = temp_dir("cleanup-clean-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();

    // 1. Registered completed worker with clean worktree.
    let w = spawn_worktree_worker(&svc, "p-clean", "completed worker");
    let wid = w["id"].as_str().unwrap().to_string();
    let wpath = PathBuf::from(w["cwd"].as_str().unwrap());
    let wbranch = w["worktree"]["branch"].as_str().unwrap().to_string();
    post_worker_done(&svc, &w);

    // 2. Unregistered orphan `wrk-*` worktree directly under worktrees_dir.
    let orphan_id = "wrk-orphan001";
    let orphan_path = svc.worktrees_dir().join(orphan_id);
    let orphan_branch = format!("mt-worker/{orphan_id}");
    add_raw_worktree(&root, &orphan_path, &orphan_branch);

    let (st, res) = post_cleanup(&svc, "p-clean", Some(json!({})));
    assert_eq!(st, 200, "cleanup failed: {res}");
    assert_eq!(res["ok"], true);
    assert_eq!(res["dryRun"], false);
    assert!(res["errors"].as_array().unwrap().is_empty());

    let removed = res["removed"].as_array().unwrap();
    assert_eq!(removed.len(), 2, "expected both clean worktrees removed: {res}");
    assert!(removed.iter().any(|r| r["id"] == wid && r["branchDeleted"] == true));
    assert!(removed.iter().any(|r| r["id"] == orphan_id && r["branchDeleted"] == true));

    assert!(!wpath.exists() && !branch_exists(&root, &wbranch));
    assert!(!orphan_path.exists() && !branch_exists(&root, &orphan_branch));
    assert_eq!(list_worktrees(&root).unwrap().len(), 1, "only main repo worktree should remain");

    // Registered worker metadata should reflect `cleaned = true`.
    let updated = svc.list_workers("p-clean").into_iter().find(|r| r.id == wid).unwrap();
    assert!(updated.worktree.unwrap().cleaned);

    svc.shutdown();
    let _ = fs::remove_dir_all(&data);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn bridge_cli_cleanup_supports_dry_run_and_force_flags() {
    let root = init_git_repo("cleanup-cli-repo");
    let data = temp_dir("cleanup-cli-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();
    let script = svc.bridge_script_path().unwrap().to_path_buf();

    // --help must document cleanup.
    let help = Command::new("node").arg(&script).arg("--help").output().expect("run node mt-orch --help");
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("cleanup"), "missing cleanup in --help: {help_text}");

    let orphan_path = svc.worktrees_dir().join("wrk-cli-dirty");
    add_raw_worktree(&root, &orphan_path, "mt-worker/wrk-cli-dirty");
    fs::write(orphan_path.join("dirty.txt"), "dirty\n").unwrap();

    let run_cli = |args: &[&str]| -> Value {
        let out = Command::new("node")
            .arg(&script)
            .args(args)
            .env("MT_ORCH_URL", svc.base_url())
            .env("MT_ORCH_TOKEN", svc.token())
            .env("MT_SESSION_ID", "p-cli")
            .env("MT_ORCH_ROLE", "coordinator")
            .env_remove("MT_WORKER_ID")
            .env_remove("MT_BOT_ID")
            .output()
            .expect("run node mt-orch cleanup");
        assert!(
            out.status.success(),
            "mt-orch {args:?} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };

    // --dry-run --force previews removal without deleting.
    let preview = run_cli(&["cleanup", "--dry-run", "--force"]);
    assert_eq!(preview["dryRun"], true);
    assert_eq!(preview["removed"].as_array().unwrap().len(), 1);
    assert!(orphan_path.exists());

    // --force actually removes dirty worktree and branch.
    let forced = run_cli(&["cleanup", "--force"]);
    assert_eq!(forced["ok"], true);
    assert_eq!(forced["dryRun"], false);
    assert_eq!(forced["removed"].as_array().unwrap().len(), 1);
    assert!(!orphan_path.exists());
    assert!(!branch_exists(&root, "mt-worker/wrk-cli-dirty"));

    svc.shutdown();
    let _ = fs::remove_dir_all(&data);
    let _ = fs::remove_dir_all(&root);
}
