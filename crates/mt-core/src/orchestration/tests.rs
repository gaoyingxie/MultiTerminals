//! Core unit tests migrated verbatim from the monolithic orchestration.rs.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use mt_host::crypto_rand::random_hex;
use mt_host::git_worktree::git_stdout as git_stdout_checked;
use serde_json::{json, Value};

use super::*;
use super::http::resolve_effort;
use crate::lock::LockOrRecover;

pub(super) struct FakeRuntime {
    pub(super) roots: Vec<PathBuf>,
    pub(super) default_cwd: Option<PathBuf>,
    pub(super) default_agent: Option<String>,
    pub(super) spawned: Mutex<Vec<WorkerLaunch>>,
    pub(super) prompts: Mutex<Vec<(String, String, String)>>,
    pub(super) stopped: Mutex<Vec<(String, String)>>,
    pub(super) events: Mutex<Vec<OrchEvent>>,
    pub(super) fail_next_spawn: AtomicBool,
    pub(super) parent_states: Mutex<HashMap<String, ParentSessionState>>,
    pub(super) fail_parent_prompt: AtomicBool,
    pub(super) fail_next_prompt: Mutex<Option<String>>,
}

impl FakeRuntime {
    pub(super) fn new(root: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            roots: vec![root.clone()],
            default_cwd: Some(root),
            default_agent: Some("pi".into()),
            spawned: Mutex::new(Vec::new()),
            prompts: Mutex::new(Vec::new()),
            stopped: Mutex::new(Vec::new()),
            events: Mutex::new(Vec::new()),
            fail_next_spawn: AtomicBool::new(false),
            parent_states: Mutex::new(HashMap::new()),
            fail_parent_prompt: AtomicBool::new(false),
            fail_next_prompt: Mutex::new(None),
        })
    }

    fn with_default_agent(root: PathBuf, agent: &str) -> Arc<Self> {
        Arc::new(Self {
            roots: vec![root.clone()],
            default_cwd: Some(root),
            default_agent: Some(agent.to_string()),
            spawned: Mutex::new(Vec::new()),
            prompts: Mutex::new(Vec::new()),
            stopped: Mutex::new(Vec::new()),
            events: Mutex::new(Vec::new()),
            fail_next_spawn: AtomicBool::new(false),
            parent_states: Mutex::new(HashMap::new()),
            fail_parent_prompt: AtomicBool::new(false),
            fail_next_prompt: Mutex::new(None),
        })
    }

    fn set_parent_state(&self, session_id: &str, state: ParentSessionState) {
        self.parent_states
            .lock_or_recover()
            .insert(session_id.to_string(), state);
    }
}

impl OrchRuntime for FakeRuntime {
    fn allowed_project_roots(&self) -> Vec<PathBuf> {
        self.roots.clone()
    }

    fn default_cwd_for_session(&self, _session_id: &str) -> Option<PathBuf> {
        self.default_cwd.clone()
    }

    fn default_agent_for_session(&self, _session_id: &str) -> Option<String> {
        self.default_agent.clone()
    }

    fn parent_session_state(&self, parent_session_id: &str) -> ParentSessionState {
        self.parent_states
            .lock_or_recover()
            .get(parent_session_id)
            .cloned()
            .unwrap_or(ParentSessionState::TerminalOrOffline)
    }
    fn spawn_worker_process(&self, launch: &WorkerLaunch) -> Result<(), String> {
        if self.fail_next_spawn.swap(false, Ordering::SeqCst) {
            return Err("simulated spawn failure".into());
        }
        self.spawned.lock_or_recover().push(launch.clone());
        Ok(())
    }

    fn send_prompt(&self, tab_id: &str, agent: &str, text: &str) -> Result<(), String> {
        if tab_id.starts_with("orch-") {
            if let Some(err) = self.fail_next_prompt.lock_or_recover().take() { return Err(err); }
        }
        if !tab_id.starts_with("orch-") && self.fail_parent_prompt.swap(false, Ordering::SeqCst) {
            return Err("simulated parent prompt failure".into());
        }
        self.prompts
            .lock_or_recover()
            .push((tab_id.into(), agent.into(), text.into()));
        Ok(())
    }

    fn list_models(&self, agent: Option<&str>) -> Value {
        let mut map = serde_json::Map::new();
        if agent.is_none() || agent == Some("pi") {
            map.insert(
                "pi".into(),
                json!([
                    { "provider": "neon", "id": "gemini-neon", "spec": "neon/gemini-neon" }
                ]),
            );
        }
        if agent.is_none() || agent == Some("claude") {
            map.insert(
                "claude".into(),
                json!([
                    { "id": "deepseek-chat", "source": "settings.model" },
                    { "id": "sonnet", "source": "alias" }
                ]),
            );
        }
        if agent.is_none() || agent == Some("codex") {
            map.insert(
                "codex".into(),
                json!([
                    { "id": "gpt-5.1-codex", "name": "GPT-5.1 Codex", "source": "codex.modelList" }
                ]),
            );
        }
        Value::Object(map)
    }

    fn stop_worker_process(&self, tab_id: &str, reason: &str) {
        self.stopped
            .lock_or_recover()
            .push((tab_id.into(), reason.into()));
    }

    fn emit_event(&self, event: OrchEvent) {
        self.events.lock_or_recover().push(event);
    }
}

pub(super) fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mt-orch-test-{name}-{}", random_hex(4)));
    fs::create_dir_all(&dir).unwrap();
    dir
}

pub(super) fn raw_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).unwrap();
    let body_bytes = body.unwrap_or("").as_bytes();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
    }
    req.push_str("Connection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    stream.write_all(body_bytes).unwrap();
    stream.flush().unwrap();

    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    let (head, body_str) = resp.split_once("\r\n\r\n").unwrap();
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let json_val: Value = serde_json::from_str(body_str).unwrap();
    (status, json_val)
}

#[test]
fn rejects_missing_or_wrong_bearer_token() {
    let root = temp_dir("auth");
    let data = temp_dir("auth-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, rt).unwrap();

    let (s1, _) = raw_http(svc.addr, "GET", "/v1/health", &[], None);
    assert_eq!(s1, 401);

    let (s2, _) = raw_http(
        svc.addr,
        "GET",
        "/v1/health",
        &[("Authorization", "Bearer wrong-token")],
        None,
    );
    assert_eq!(s2, 401);

    let auth = format!("Bearer {}", svc.token());
    let (s3, body) = raw_http(
        svc.addr,
        "GET",
        "/v1/health",
        &[("Authorization", &auth)],
        None,
    );
    assert_eq!(s3, 200);
    assert_eq!(body["ok"], true);

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn spawn_send_ask_done_and_stop_lifecycle() {
    let root = temp_dir("lifecycle");
    let subdir = root.join("sub");
    fs::create_dir_all(&subdir).unwrap();
    let data = temp_dir("lifecycle-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();
    let auth = format!("Bearer {}", svc.token());

    // 1. Spawn a Claude worker inside a subdirectory of the registered root.
    let (st, res) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", "sess-parent-1"),
            ("X-MT-Orch-Role", "coordinator"),
        ],
        Some(
            &json!({
                "task": "Review parser edge cases",
                "agent": "claude",
                "cwd": subdir.display().to_string(),
                "title": "Parser review",
                "permission": "default"
            })
            .to_string(),
        ),
    );
    assert_eq!(st, 200, "spawn response: {res}");
    let worker_id = res["worker"]["id"].as_str().unwrap().to_string();
    let worker_session = res["worker"]["sessionId"].as_str().unwrap().to_string();
    assert_eq!(res["worker"]["status"], "running");
    assert_eq!(res["worker"]["depth"], 1);
    assert_eq!(rt.spawned.lock_or_recover().len(), 1);
    assert_eq!(rt.prompts.lock_or_recover().len(), 1);

    // 2. Worker asks coordinator a question.
    let (st, res) = raw_http(
        svc.addr,
        "POST",
        "/v1/ask",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", &worker_session),
            ("X-MT-Worker-Id", &worker_id),
            ("X-MT-Orch-Role", "worker"),
        ],
        Some(&json!({ "question": "Keep legacy syntax?", "options": ["Yes", "No"] }).to_string()),
    );
    assert_eq!(st, 200, "ask response: {res}");
    assert_eq!(res["worker"]["status"], "waiting_answer");
    assert_eq!(
        res["worker"]["pendingQuestion"]["question"],
        "Keep legacy syntax?"
    );

    // 3. Wrong parent cannot send to this worker.
    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/send",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", "sess-other-parent"),
        ],
        Some(&json!({ "workerId": worker_id, "message": "hijack" }).to_string()),
    );
    assert_eq!(st, 403);

    // 4. Owning coordinator replies via send -> status returns to running, question cleared.
    let (st, res) = raw_http(
        svc.addr,
        "POST",
        "/v1/send",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", "sess-parent-1"),
        ],
        Some(&json!({ "workerId": worker_id, "message": "Yes, keep legacy syntax." }).to_string()),
    );
    assert_eq!(st, 200);
    assert_eq!(res["worker"]["status"], "running");
    assert!(res["worker"]["pendingQuestion"].is_null());
    assert_eq!(rt.prompts.lock_or_recover().len(), 2);

    // 5. Worker reports done.
    let (st, res) = raw_http(
        svc.addr,
        "POST",
        "/v1/done",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", &worker_session),
            ("X-MT-Worker-Id", &worker_id),
        ],
        Some(
            &json!({
                "summary": "Reviewed 3 edge cases, all covered.",
                "status": "completed",
                "artifacts": ["src/parser.rs"]
            })
            .to_string(),
        ),
    );
    assert_eq!(st, 200);
    assert_eq!(res["worker"]["status"], "completed");
    assert_eq!(res["worker"]["artifacts"][0], "src/parser.rs");

    // 6. Coordinator can reuse a completed worker via send (follow-up).
    let (st, res) = raw_http(
        svc.addr,
        "POST",
        "/v1/send",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", "sess-parent-1"),
        ],
        Some(&json!({ "workerId": worker_id, "message": "Also check UTF-8 BOM." }).to_string()),
    );
    assert_eq!(st, 200);
    assert_eq!(res["worker"]["status"], "running");

    // 7. Stop all active workers for this parent.
    let (st, res) = raw_http(
        svc.addr,
        "POST",
        "/v1/stop",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", "sess-parent-1"),
        ],
        Some(&json!({ "all": true }).to_string()),
    );
    assert_eq!(st, 200);
    assert_eq!(res["stopped"].as_array().unwrap().len(), 1);
    assert_eq!(rt.stopped.lock_or_recover().len(), 1);

    // 8. Sending to a cancelled worker is rejected (409).
    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/send",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", "sess-parent-1"),
        ],
        Some(&json!({ "workerId": worker_id, "message": "too late" }).to_string()),
    );
    assert_eq!(st, 409);

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn enforces_depth_one_and_max_eight_active_workers() {
    let root = temp_dir("guardrails");
    let data = temp_dir("guardrails-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();
    let auth = format!("Bearer {}", svc.token());

    let mut worker_sessions = Vec::new();
    for i in 0..MAX_ACTIVE_WORKERS_PER_PARENT {
        let (st, res) = raw_http(
            svc.addr,
            "POST",
            "/v1/spawn",
            &[
                ("Authorization", &auth),
                ("X-MT-Session-Id", "sess-coord"),
            ],
            Some(&json!({ "task": format!("Task #{i}") }).to_string()),
        );
        assert_eq!(st, 200);
        worker_sessions.push(res["worker"]["sessionId"].as_str().unwrap().to_string());
    }

    // 9th concurrent worker must be rejected with 429.
    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", "sess-coord"),
        ],
        Some(&json!({ "task": "Task #9" }).to_string()),
    );
    assert_eq!(st, 429);

    // Worker attempting to spawn a nested worker must be rejected with 403 even if it omits
    // X-MT-Orch-Role / X-MT-Worker-Id headers.
    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", &worker_sessions[0]),
        ],
        Some(&json!({ "task": "Nested sub-worker" }).to_string()),
    );
    assert_eq!(st, 403);

    // Once one worker finishes, another slot opens up.
    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/done",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", &worker_sessions[0]),
        ],
        Some(&json!({ "summary": "Finished #0" }).to_string()),
    );
    assert_eq!(st, 200);

    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", "sess-coord"),
        ],
        Some(&json!({ "task": "Task #9 after slot freed" }).to_string()),
    );
    assert_eq!(st, 200);

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn enforces_cwd_agent_and_permission_whitelists_and_releases_slot_on_spawn_error() {
    let root = temp_dir("whitelist-root");
    let outside = temp_dir("whitelist-outside");
    let data = temp_dir("whitelist-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();
    let auth = format!("Bearer {}", svc.token());

    // Outside registered roots -> 403.
    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", "sess-1"),
        ],
        Some(
            &json!({
                "task": "Escape workspace",
                "cwd": outside.display().to_string()
            })
            .to_string(),
        ),
    );
    assert_eq!(st, 403);

    // Unknown agent -> 400.
    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", "sess-1"),
        ],
        Some(&json!({ "task": "Run", "agent": "bash" }).to_string()),
    );
    assert_eq!(st, 400);

    // Unknown permission -> 400.
    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", "sess-1"),
        ],
        Some(&json!({ "task": "Run", "permission": "yolo" }).to_string()),
    );
    assert_eq!(st, 400);

    // Failed launch returns 500 and must NOT consume an active slot.
    rt.fail_next_spawn.store(true, Ordering::SeqCst);
    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", "sess-1"),
        ],
        Some(&json!({ "task": "Will fail to spawn" }).to_string()),
    );
    assert_eq!(st, 500);
    let workers = svc.list_workers("sess-1");
    assert_eq!(workers.len(), 1);
    assert_eq!(workers[0].status, WorkerStatus::Failed);

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(outside);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn deploys_embedded_scripts_and_builds_cmd_safe_claude_prompts() {
    let root = temp_dir("assets-root");
    let data = temp_dir("assets-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, rt).unwrap();

    let bridge = svc.bridge_script_path().expect("bridge script written");
    assert!(bridge.is_file());
    let browser_script = data.join("mt-browser.mjs");
    assert!(browser_script.is_file(), "mt-browser.mjs should be deployed into data_dir");
    let envs = svc.env_for_launch(&LaunchContext::coordinator("sess-assets"));
    assert!(envs.iter().any(|(k, v)| k == "MT_BROWSER_SCRIPT" && v.ends_with("mt-browser.mjs")));
    assert!(envs.iter().any(|(k, v)| k == "MT_BROWSER_CMD" && v.contains("mt-browser.mjs")));
    let browser_prompt = build_browser_system_prompt();
    for forbidden in ['"', '\n', '\r', '%', '!', '&', '|', '<', '>', '^'] {
        assert!(
            !browser_prompt.contains(forbidden),
            "browser system prompt contains cmd.exe unsafe char {forbidden:?}"
        );
    }

    for role in [OrchRole::Coordinator, OrchRole::Worker] {
        let prompt = build_claude_system_prompt(role);
        assert!(!prompt.is_empty());
        assert!(
            prompt.len() <= 850,
            "claude system prompt for {role:?} should stay compact (got {} chars)",
            prompt.len()
        );
        for forbidden in ['"', '\n', '\r', '%', '!', '&', '|', '<', '>', '^'] {
            assert!(
                !prompt.contains(forbidden),
                "claude system prompt for {role:?} contains cmd.exe unsafe char {forbidden:?}"
            );
        }
    }

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn bridge_cli_end_to_end_via_node() {
    use std::process::{Command, Stdio};

    let Some(node) = crate::which::which("node") else {
        return;
    };
    let root = temp_dir("cli-e2e-root");
    let data = temp_dir("cli-e2e-data");
    let rt = FakeRuntime::new(root.clone());
    let svc =
        OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();
    let script = svc.bridge_script_path().unwrap().to_path_buf();

    let run_cli = |args: &[&str],
                   role: &str,
                   session_id: &str,
                   worker_id: Option<&str>,
                   stdin_text: Option<&str>| {
        let mut cmd = Command::new(&node);
        cmd.arg(&script)
            .args(args)
            .env("MT_ORCH_URL", svc.base_url())
            .env("MT_ORCH_TOKEN", svc.token())
            .env("MT_SESSION_ID", session_id)
            .env("MT_ORCH_ROLE", role)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(wid) = worker_id {
            cmd.env("MT_WORKER_ID", wid);
        } else {
            cmd.env_remove("MT_WORKER_ID");
        }
        if stdin_text.is_some() {
            cmd.stdin(Stdio::piped());
        }
        let mut child = cmd.spawn().expect("spawn node bridge cli");
        if let Some(input) = stdin_text {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        child.wait_with_output().expect("wait node bridge cli")
    };

    // 1. Spawn via `--task -` (stdin multi-line).
    let out = run_cli(
        &["spawn", "--task", "-", "--title", "Multi-line task"],
        "coordinator",
        "sess-cli-1",
        None,
        Some("Line 1: inspect logs\nLine 2: summarize root cause"),
    );
    assert!(
        out.status.success(),
        "spawn failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let spawned: Value = serde_json::from_slice(&out.stdout).unwrap();
    let worker_id = spawned["worker"]["id"].as_str().unwrap().to_string();
    let worker_session = spawned["worker"]["sessionId"].as_str().unwrap().to_string();

    // 2. Worker cannot spawn nested worker (exit code != 0).
    let nested = run_cli(
        &["spawn", "--task", "Should be refused"],
        "worker",
        &worker_session,
        Some(&worker_id),
        None,
    );
    assert!(!nested.status.success());

    // 3. Worker calls `ask` -> `list` sees waiting_answer.
    let ask_out = run_cli(
        &["ask", "--question", "Use v1 or v2?", "--options", "v1,v2"],
        "worker",
        &worker_session,
        Some(&worker_id),
        None,
    );
    assert!(
        ask_out.status.success(),
        "ask failed: {}",
        String::from_utf8_lossy(&ask_out.stderr)
    );

    let list_out = run_cli(&["list"], "coordinator", "sess-cli-1", None, None);
    assert!(list_out.status.success());
    let listed: Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(listed["workers"][0]["status"], "waiting_answer");

    // 4. Coordinator replies with `send`, worker finishes with `done`.
    let send_out = run_cli(
        &["send", "--to", &worker_id, "--message", "Use v2"],
        "coordinator",
        "sess-cli-1",
        None,
        None,
    );
    assert!(send_out.status.success());

    let done_out = run_cli(
        &[
            "done",
            "--summary",
            "Migrated to v2",
            "--artifact",
            "src/v2.rs",
        ],
        "worker",
        &worker_session,
        Some(&worker_id),
        None,
    );
    assert!(done_out.status.success());
    let done_json: Value = serde_json::from_slice(&done_out.stdout).unwrap();
    assert_eq!(done_json["worker"]["status"], "completed");
    assert_eq!(done_json["worker"]["artifacts"][0], "src/v2.rs");

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn wakes_idle_rpc_parent_immediately_on_done_and_ask() {
    let root = temp_dir("wake-idle-root");
    let data = temp_dir("wake-idle-data");
    let rt = FakeRuntime::new(root.clone());
    rt.set_parent_state(
        "parent-rpc",
        ParentSessionState::RpcIdle {
            tab_id: "tab-parent".into(),
            agent: "pi".into(),
        },
    );
    let svc =
        OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();
    let auth = format!("Bearer {}", svc.token());

    let (st, res) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "parent-rpc")],
        Some(&json!({ "task": "Check docs", "title": "Docs check" }).to_string()),
    );
    assert_eq!(st, 200);
    let worker_session = res["worker"]["sessionId"].as_str().unwrap().to_string();

    // Worker calls `ask` -> idle parent is woken immediately.
    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/ask",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", &worker_session),
        ],
        Some(&json!({ "question": "Include archive?", "options": ["Yes", "No"] }).to_string()),
    );
    assert_eq!(st, 200);
    {
        let prompts = rt.prompts.lock_or_recover();
        assert_eq!(prompts.len(), 2); // 1 spawn task + 1 parent wake
        assert_eq!(prompts[1].0, "tab-parent");
        assert!(prompts[1].2.contains("Include archive?"));
        assert!(prompts[1].2.contains("Options: Yes, No"));
    }

    // Parent finishes its turn (becomes idle again), then worker calls `done` -> woken again.
    svc.on_session_idle("parent-rpc");
    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/done",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", &worker_session),
        ],
        Some(&json!({ "summary": "All links valid", "artifacts": ["docs/index.md"] }).to_string()),
    );
    assert_eq!(st, 200);
    {
        let prompts = rt.prompts.lock_or_recover();
        assert_eq!(prompts.len(), 3);
        assert_eq!(prompts[2].0, "tab-parent");
        assert!(prompts[2].2.contains("All links valid"));
        assert!(prompts[2].2.contains("Artifacts: docs/index.md"));
    }

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn queues_and_coalesces_wakes_while_parent_is_busy_then_flushes_on_idle() {
    let root = temp_dir("wake-busy-root");
    let data = temp_dir("wake-busy-data");
    let rt = FakeRuntime::new(root.clone());
    rt.set_parent_state(
        "parent-busy",
        ParentSessionState::RpcBusy {
            tab_id: "tab-busy".into(),
            agent: "claude".into(),
        },
    );
    let svc =
        OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();
    let auth = format!("Bearer {}", svc.token());

    let mut sessions = Vec::new();
    for title in ["Worker A", "Worker B"] {
        let (st, res) = raw_http(
            svc.addr,
            "POST",
            "/v1/spawn",
            &[("Authorization", &auth), ("X-MT-Session-Id", "parent-busy")],
            Some(&json!({ "task": format!("Do {title}"), "title": title }).to_string()),
        );
        assert_eq!(st, 200);
        sessions.push(res["worker"]["sessionId"].as_str().unwrap().to_string());
    }

    // Both workers finish while parent is busy: neither should interrupt parent mid-turn.
    for (idx, sess) in sessions.iter().enumerate() {
        let (st, _) = raw_http(
            svc.addr,
            "POST",
            "/v1/done",
            &[("Authorization", &auth), ("X-MT-Session-Id", sess)],
            Some(&json!({ "summary": format!("Result #{idx}") }).to_string()),
        );
        assert_eq!(st, 200);
    }
    assert_eq!(
        rt.prompts
            .lock_or_recover()
            .iter()
            .filter(|p| p.0 == "tab-busy")
            .count(),
        0
    );

    // Parent finishes its turn -> both updates coalesce into ONE prompt.
    rt.set_parent_state(
        "parent-busy",
        ParentSessionState::RpcIdle {
            tab_id: "tab-busy".into(),
            agent: "claude".into(),
        },
    );
    svc.on_session_idle("parent-busy");

    let parent_prompts: Vec<String> = rt
        .prompts
        .lock_or_recover()
        .iter()
        .filter(|p| p.0 == "tab-busy")
        .map(|p| p.2.clone())
        .collect();
    assert_eq!(parent_prompts.len(), 1);
    assert!(parent_prompts[0].contains("Updates (2)"));
    assert!(parent_prompts[0].contains("Result #0"));
    assert!(parent_prompts[0].contains("Result #1"));
    assert!(parent_prompts[0].contains("0 running, 0 waiting"));

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn optimistic_busy_prevents_concurrent_double_wake_before_agent_start() {
    let root = temp_dir("wake-opt-root");
    let data = temp_dir("wake-opt-data");
    let rt = FakeRuntime::new(root.clone());
    rt.set_parent_state(
        "parent-opt",
        ParentSessionState::RpcIdle {
            tab_id: "tab-opt".into(),
            agent: "pi".into(),
        },
    );
    let svc =
        OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();
    let auth = format!("Bearer {}", svc.token());

    let mut sessions = Vec::new();
    for title in ["W1", "W2"] {
        let (st, res) = raw_http(
            svc.addr,
            "POST",
            "/v1/spawn",
            &[("Authorization", &auth), ("X-MT-Session-Id", "parent-opt")],
            Some(&json!({ "task": title, "title": title }).to_string()),
        );
        assert_eq!(st, 200);
        sessions.push(res["worker"]["sessionId"].as_str().unwrap().to_string());
    }

    // W1 finishes while parent reports RpcIdle -> sent immediately, parent marked optimistically busy.
    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/done",
        &[("Authorization", &auth), ("X-MT-Session-Id", &sessions[0])],
        Some(&json!({ "summary": "From W1" }).to_string()),
    );
    assert_eq!(st, 200);

    // W2 finishes 1ms later before parent emits `agent_start` (runtime still reports RpcIdle):
    // must be queued, not interleaved!
    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/done",
        &[("Authorization", &auth), ("X-MT-Session-Id", &sessions[1])],
        Some(&json!({ "summary": "From W2" }).to_string()),
    );
    assert_eq!(st, 200);
    assert_eq!(
        rt.prompts
            .lock_or_recover()
            .iter()
            .filter(|p| p.0 == "tab-opt")
            .count(),
        1
    );

    // Once parent finishes processing W1 and signals idle, W2 is delivered.
    svc.on_session_idle("parent-opt");
    let parent_prompts: Vec<String> = rt
        .prompts
        .lock_or_recover()
        .iter()
        .filter(|p| p.0 == "tab-opt")
        .map(|p| p.2.clone())
        .collect();
    assert_eq!(parent_prompts.len(), 2);
    assert!(parent_prompts[0].contains("From W1"));
    assert!(parent_prompts[1].contains("From W2"));

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn implicit_done_on_turn_end_and_idempotency_after_explicit_done() {
    let root = temp_dir("implicit-root");
    let data = temp_dir("implicit-data");
    let rt = FakeRuntime::new(root.clone());
    rt.set_parent_state(
        "parent-imp",
        ParentSessionState::RpcIdle {
            tab_id: "tab-imp".into(),
            agent: "pi".into(),
        },
    );
    let svc =
        OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();
    let auth = format!("Bearer {}", svc.token());

    // Worker 1 forgets to call `done` -> `on_worker_turn_end` completes and wakes parent.
    let (st, res1) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "parent-imp")],
        Some(&json!({ "task": "Inspect build" }).to_string()),
    );
    assert_eq!(st, 200);
    let tab1 = res1["worker"]["tabId"].as_str().unwrap().to_string();

    svc.on_worker_turn_end(&tab1, "Build is green, 0 warnings.", false);
    let workers = svc.list_workers("parent-imp");
    assert_eq!(workers[0].status, WorkerStatus::Completed);
    assert_eq!(
        workers[0].summary.as_deref(),
        Some("Build is green, 0 warnings.")
    );
    assert_eq!(
        rt.prompts
            .lock_or_recover()
            .iter()
            .filter(|p| p.0 == "tab-imp")
            .count(),
        1
    );

    // A second turn_end on the same completed worker must be a no-op.
    svc.on_session_idle("parent-imp");
    svc.on_worker_turn_end(&tab1, "Duplicate trailing turn", false);
    assert_eq!(
        rt.prompts
            .lock_or_recover()
            .iter()
            .filter(|p| p.0 == "tab-imp")
            .count(),
        1
    );

    // Worker 2 calls explicit `done` first -> subsequent `turn_end` must NOT duplicate wake.
    let (st, res2) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "parent-imp")],
        Some(&json!({ "task": "Explicit worker" }).to_string()),
    );
    assert_eq!(st, 200);
    let tab2 = res2["worker"]["tabId"].as_str().unwrap().to_string();
    let sess2 = res2["worker"]["sessionId"].as_str().unwrap().to_string();

    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/done",
        &[("Authorization", &auth), ("X-MT-Session-Id", &sess2)],
        Some(&json!({ "summary": "Explicit summary" }).to_string()),
    );
    assert_eq!(st, 200);
    svc.on_session_idle("parent-imp");
    svc.on_worker_turn_end(&tab2, "Trailing chatter after done", false);

    let parent_prompts: Vec<String> = rt
        .prompts
        .lock_or_recover()
        .iter()
        .filter(|p| p.0 == "tab-imp")
        .map(|p| p.2.clone())
        .collect();
    assert_eq!(parent_prompts.len(), 2);
    assert!(parent_prompts[1].contains("Explicit summary"));

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}
#[path = "../orchestration_turn_end_tests.rs"]
mod turn_end_tests;

#[test]
fn worker_crash_reports_failure_with_stderr_and_releases_slot() {
    let root = temp_dir("crash-root");
    let data = temp_dir("crash-data");
    let rt = FakeRuntime::new(root.clone());
    rt.set_parent_state(
        "parent-crash",
        ParentSessionState::RpcIdle {
            tab_id: "tab-crash".into(),
            agent: "pi".into(),
        },
    );
    let svc =
        OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();
    let auth = format!("Bearer {}", svc.token());

    let (st, res) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "parent-crash")],
        Some(&json!({ "task": "Run flaky check" }).to_string()),
    );
    assert_eq!(st, 200);
    let tab = res["worker"]["tabId"].as_str().unwrap().to_string();

    svc.on_worker_exit(&tab, Some(1), "FATAL: out of memory", "self", "");

    let workers = svc.list_workers("parent-crash");
    assert_eq!(workers[0].status, WorkerStatus::Failed);
    assert!(workers[0]
        .summary
        .as_deref()
        .unwrap_or("")
        .contains("FATAL: out of memory"));

    let parent_prompts: Vec<String> = rt
        .prompts
        .lock_or_recover()
        .iter()
        .filter(|p| p.0 == "tab-crash")
        .map(|p| p.2.clone())
        .collect();
    assert_eq!(parent_prompts.len(), 1);
    assert!(parent_prompts[0].contains("failed"));
    assert!(parent_prompts[0].contains("FATAL: out of memory"));

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn terminal_backed_parent_emits_manual_notice_without_blind_prompt() {
    let root = temp_dir("term-root");
    let data = temp_dir("term-data");
    let rt = FakeRuntime::new(root.clone());
    // Default state for "parent-term" is TerminalOrOffline.
    let svc =
        OrchestrationService::start(&data, Arc::clone(&rt) as Arc<dyn OrchRuntime>).unwrap();
    let auth = format!("Bearer {}", svc.token());

    let (st, res) = raw_http(
        svc.addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "parent-term")],
        Some(&json!({ "task": "Audit deps" }).to_string()),
    );
    assert_eq!(st, 200);
    let worker_session = res["worker"]["sessionId"].as_str().unwrap().to_string();

    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/done",
        &[
            ("Authorization", &auth),
            ("X-MT-Session-Id", &worker_session),
        ],
        Some(&json!({ "summary": "No vulnerabilities found" }).to_string()),
    );
    assert_eq!(st, 200);

    // No prompt was blindly injected into a non-RPC parent.
    assert_eq!(rt.prompts.lock_or_recover().len(), 1); // only the worker's initial task
    let notices = svc.peek_manual_notices("parent-term");
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].text, "No vulnerabilities found");

    let has_notice_event = rt.events.lock_or_recover().iter().any(|ev| {
        matches!(
            ev,
            OrchEvent::ParentNotice {
                parent_session_id,
                ..
            } if parent_session_id == "parent-term"
        )
    });
    assert!(has_notice_event);

    // Taking notices clears the buffer.
    assert_eq!(svc.take_manual_notices("parent-term").len(), 1);
    assert!(svc.peek_manual_notices("parent-term").is_empty());

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn ui_stop_worker_stop_all_and_list_all_notices() {
    let root = temp_dir("ui-ops");
    let data = temp_dir("ui-ops-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, rt.clone()).unwrap();
    let addr = svc.addr;
    let auth = format!("Bearer {}", svc.token());

    let (s1, w1) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Task A", "title": "A" }).to_string()),
    );
    assert_eq!(s1, 200);
    let id1 = w1["worker"]["id"].as_str().unwrap().to_string();
    let tab1 = w1["worker"]["tabId"].as_str().unwrap().to_string();

    let (s2, w2) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Task B", "title": "B" }).to_string()),
    );
    assert_eq!(s2, 200);
    let id2 = w2["worker"]["id"].as_str().unwrap().to_string();

    let (s3, w3) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p2")],
        Some(&json!({ "task": "Task C", "title": "C" }).to_string()),
    );
    assert_eq!(s3, 200);
    let tab3 = w3["worker"]["tabId"].as_str().unwrap().to_string();

    assert_eq!(svc.list_all_workers().len(), 3);

    // Single stop from UI (clears approval state too).
    svc.on_worker_approval_changed(&tab1, true, Some("Bash".into()));
    let before_stop = svc.list_workers("p1").into_iter().find(|w| w.id == id1).unwrap();
    assert!(before_stop.waiting_approval);
    assert_eq!(before_stop.approval_tool.as_deref(), Some("Bash"));
    let stopped1 = svc.stop_worker_from_ui(&id1).unwrap();
    assert_eq!(stopped1.status, WorkerStatus::Cancelled);
    assert!(!stopped1.waiting_approval);
    assert_eq!(stopped1.approval_tool, None);

    // Stop All for p1 cancels remaining active worker under p1 without touching p2.
    let stopped_p1 = svc.stop_all_for_parent_from_ui("p1");
    assert_eq!(stopped_p1.len(), 1);
    assert_eq!(stopped_p1[0].id, id2);
    assert_eq!(svc.list_workers("p2")[0].status, WorkerStatus::Running);

    // p2 worker finishes while parent is Terminal/offline -> list_manual_notices exposes it.
    rt.set_parent_state("p2", ParentSessionState::TerminalOrOffline);
    svc.on_worker_turn_end(&tab3, "Report ready", false);
    let notices = svc.list_manual_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].parent_session_id, "p2");
    assert!(notices[0].formatted_prompt.contains("Report ready"));
    let dismissed = svc.take_manual_notices("p2");
    assert_eq!(dismissed.len(), 1);
    assert!(svc.list_manual_notices().is_empty());

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn build_worker_spec_passes_chat_process_validate_for_pi_claude_and_codex() {
    let sid = mt_host::mint_uuid_v4();
    assert_eq!(sid.len(), 36);
    assert_eq!(&sid[14..15], "4");

    let pi_launch = WorkerLaunch {
        worker_id: "wrk-1".into(),
        parent_session_id: "parent-1".into(),
        tab_id: "orch-wrk-1".into(),
        session_id: sid.clone(),
        agent: "pi".into(),
        cwd: "C:\\repo".into(),
        provider: Some("neon".into()),
        model: Some("gemini-neon".into()),
        effort: Some("high".into()),
        permission: "default".into(),
        resume: false,
    };
    let pi_spec = build_worker_spec(&pi_launch).expect("pi worker spec valid");
    assert_eq!(pi_spec.provider.as_deref(), Some("neon"));
    assert_eq!(pi_spec.model.as_deref(), Some("gemini-neon"));
    assert!(crate::chat_process::validate(&pi_spec).is_ok());
    assert_eq!(
        pi_spec.extra_args,
        vec!["--thinking".to_string(), "high".to_string()]
    );
    assert_eq!(pi_spec.permission, None);
    assert_eq!(pi_spec.session_id.as_deref(), Some(sid.as_str()));

    let claude_default = WorkerLaunch {
        agent: "claude".into(),
        provider: None,
        model: Some("deepseek-chat".into()),
        permission: "default".into(),
        ..pi_launch.clone()
    };
    let cd_spec = build_worker_spec(&claude_default).expect("claude default worker spec valid");
    assert_eq!(cd_spec.provider, None);
    assert_eq!(cd_spec.model.as_deref(), Some("deepseek-chat"));
    assert!(crate::chat_process::validate(&cd_spec).is_ok());
    assert_eq!(cd_spec.extra_args, vec!["--effort=high".to_string()]);
    assert_eq!(cd_spec.permission.as_deref(), Some("acceptEdits"));

    let claude_full = WorkerLaunch {
        agent: "claude".into(),
        permission: "full".into(),
        ..pi_launch.clone()
    };
    let cf_spec = build_worker_spec(&claude_full).expect("claude full worker spec valid");
    assert!(crate::chat_process::validate(&cf_spec).is_ok());
    assert_eq!(cf_spec.permission.as_deref(), Some("bypassPermissions"));

    // Codex takes the same permission list (translated by `codex_policy`), has no
    // provider, and takes its effort as the config key its app-server documents.
    let codex = WorkerLaunch {
        agent: "codex".into(),
        provider: None,
        model: Some("gpt-5.1-codex".into()),
        permission: "default".into(),
        ..pi_launch.clone()
    };
    let cx_spec = build_worker_spec(&codex).expect("codex worker spec valid");
    assert_eq!(cx_spec.provider, None);
    assert_eq!(cx_spec.model.as_deref(), Some("gpt-5.1-codex"));
    assert!(crate::chat_process::validate(&cx_spec).is_ok());
    assert_eq!(
        cx_spec.extra_args,
        vec!["--config=model_reasoning_effort=high".to_string()]
    );
    assert_eq!(cx_spec.permission.as_deref(), Some("acceptEdits"));
    assert_eq!(cx_spec.fresh, Some(true));

    let codex_full = WorkerLaunch {
        permission: "full".into(),
        ..codex.clone()
    };
    let cxf_spec = build_worker_spec(&codex_full).expect("codex full worker spec valid");
    assert!(crate::chat_process::validate(&cxf_spec).is_ok());
    assert_eq!(cxf_spec.permission.as_deref(), Some("bypassPermissions"));
}

/// The three ladders differ, so a level the CLI would reject must fail here rather than
/// become a worker that exits on its first flag.
#[test]
fn each_agent_accepts_only_its_own_effort_levels() {
    for (agent, rejected) in [
        ("codex", &["off", "max"][..]),
        ("claude", &["off", "minimal", "none"][..]),
        ("pi", &["none"][..]),
    ] {
        let ladder = crate::chat_process::effort_levels(agent);
        for level in ladder {
            assert_eq!(
                resolve_effort(agent, Some(level)).unwrap().as_deref(),
                Some(*level),
                "{agent}/{level}"
            );
        }
        for level in rejected {
            assert!(resolve_effort(agent, Some(level)).is_err(), "{agent}/{level}");
        }
    }
    assert_eq!(resolve_effort("codex", Some(" XHIGH ")).unwrap().as_deref(), Some("xhigh"));
    assert_eq!(resolve_effort("codex", None).unwrap(), None);
    assert_eq!(resolve_effort("codex", Some("  ")).unwrap(), None);
    assert_eq!(resolve_effort("claude", Some("xhigh")).unwrap().as_deref(), Some("xhigh"));
    assert!(resolve_effort("pi", Some("max")).unwrap().is_some());
}


#[test]
fn resolves_provider_model_and_exposes_models_endpoint() {
    let root = temp_dir("models");
    let data = temp_dir("models-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, rt.clone()).unwrap();
    let addr = svc.addr;
    let auth = format!("Bearer {}", svc.token());

    // 1. pi accepts provider/model shorthand and splits into (provider, model).
    let (s1, b1) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Run neon", "agent": "pi", "model": "neon/gemini-neon" }).to_string()),
    );
    assert_eq!(s1, 200);
    assert_eq!(b1["worker"]["provider"], "neon");
    assert_eq!(b1["worker"]["model"], "gemini-neon");

    // 2. claude preserves model IDs verbatim (even with slashes) and rejects --provider.
    let (s2, b2) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Run deepseek", "agent": "claude", "model": "deepseek/deepseek-chat" }).to_string()),
    );
    assert_eq!(s2, 200);
    assert!(b2["worker"]["provider"].is_null());
    assert_eq!(b2["worker"]["model"], "deepseek/deepseek-chat");

    // Codex is the same shape: a model id is the whole name, and a provider is refused.
    let (s2c, b2c) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Run codex", "agent": "codex", "model": "gpt-5.1-codex/high" }).to_string()),
    );
    assert_eq!(s2c, 200, "body={b2c}");
    assert!(b2c["worker"]["provider"].is_null());
    assert_eq!(b2c["worker"]["model"], "gpt-5.1-codex/high");

    let (s3, _) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Bad claude", "agent": "claude", "provider": "deepseek", "model": "deepseek-chat" }).to_string()),
    );
    assert_eq!(s3, 400);

    let (s3c, _) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Bad codex", "agent": "codex", "provider": "openai", "model": "gpt-5.1-codex" }).to_string()),
    );
    assert_eq!(s3c, 400);

    // 3. pi rejects provider without model.
    let (s4, _) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Bad pi", "agent": "pi", "provider": "neon" }).to_string()),
    );
    assert_eq!(s4, 400);

    // 4. GET /v1/models returns both or filtered agent catalog.
    let (sm, bm) = raw_http(
        addr,
        "GET",
        "/v1/models",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        None,
    );
    assert_eq!(sm, 200);
    assert_eq!(bm["models"]["pi"][0]["spec"], "neon/gemini-neon");
    assert_eq!(bm["models"]["claude"][0]["id"], "deepseek-chat");
    assert_eq!(bm["models"]["codex"][0]["id"], "gpt-5.1-codex");

    let (sm_pi, bm_pi) = raw_http(
        addr,
        "GET",
        "/v1/models?agent=pi",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        None,
    );
    assert_eq!(sm_pi, 200);
    assert!(bm_pi["models"]["pi"].is_array());
    assert!(bm_pi["models"].get("claude").is_none());
    assert!(bm_pi["models"].get("codex").is_none());

    let (sm_codex, bm_codex) = raw_http(
        addr,
        "GET",
        "/v1/models?agent=codex",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        None,
    );
    assert_eq!(sm_codex, 200);
    assert_eq!(bm_codex["models"]["codex"][0]["id"], "gpt-5.1-codex");
    assert!(bm_codex["models"].get("pi").is_none());

    let (sm_bad, _) = raw_http(
        addr,
        "GET",
        "/v1/models?agent=gemini",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        None,
    );
    assert_eq!(sm_bad, 400);

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}


#[test]
fn spawn_without_agent_inherits_parent_session_agent() {
    for (parent_agent, payload, expected_provider, expected_model) in [
        (
            "claude",
            json!({ "task": "audit with deepseek", "model": "deepseek-chat" }),
            None,
            Some("deepseek-chat"),
        ),
        (
            "pi",
            json!({ "task": "audit with neon", "model": "neon/gemini-neon" }),
            Some("neon"),
            Some("gemini-neon"),
        ),
        (
            "codex",
            json!({ "task": "audit with codex", "model": "gpt-5.1-codex" }),
            None,
            Some("gpt-5.1-codex"),
        ),
    ] {
        let root = temp_dir(&format!("inherit-{parent_agent}-root"));
        let data = temp_dir(&format!("inherit-{parent_agent}-data"));
        let rt = FakeRuntime::with_default_agent(root.clone(), parent_agent);
        let svc = OrchestrationService::start(&data, rt.clone()).unwrap();
        let auth = format!("Bearer {}", svc.token());

        let (status, body) = raw_http(
            svc.addr,
            "POST",
            "/v1/spawn",
            &[("Authorization", &auth), ("X-MT-Session-Id", "p-inherit")],
            Some(&payload.to_string()),
        );
        assert_eq!(status, 200, "body={body}");
        assert_eq!(body["worker"]["agent"], parent_agent);
        assert_eq!(body["worker"]["provider"].as_str(), expected_provider);
        assert_eq!(body["worker"]["model"].as_str(), expected_model);

        let launches = rt.spawned.lock_or_recover();
        assert_eq!(launches.len(), 1);
        assert_eq!(launches[0].agent, parent_agent);
        assert_eq!(launches[0].provider.as_deref(), expected_provider);
        assert_eq!(launches[0].model.as_deref(), expected_model);
        drop(launches);

        svc.shutdown();
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(data);
    }
}


#[test]
fn effort_send_key_circuit_breaker_stall_and_usage_guardrails() {
    let root = temp_dir("phase1");
    let data = temp_dir("phase1-data");
    let rt = FakeRuntime::new(root.clone());
    rt.set_parent_state("p1", ParentSessionState::RpcIdle {
        tab_id: "tab-p1".into(),
        agent: "pi".into(),
    });
    let svc = OrchestrationService::start(&data, rt.clone()).unwrap();
    let addr = svc.addr;
    let auth = format!("Bearer {}", svc.token());

    // 1. Effort validation + mapping.
    let (s_bad_effort, _) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "t", "agent": "claude", "effort": "minimal" }).to_string()),
    );
    assert_eq!(s_bad_effort, 400);

    // 2. Idempotent sendKey deduplication returns existing worker without spawning twice.
    let (s1, b1) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(
            &json!({
                "task": "First audit",
                "agent": "pi",
                "effort": "high",
                "sendKey": "audit-step-1",
                "timeoutSecs": 30
            })
            .to_string(),
        ),
    );
    assert_eq!(s1, 200);
    let w1 = b1["worker"]["id"].as_str().unwrap().to_string();
    let w1_tab = b1["worker"]["tabId"].as_str().unwrap().to_string();
    assert_eq!(b1["worker"]["effort"], "high");
    assert_eq!(b1["worker"]["timeoutSecs"], 30);

    let (s1_dup, b1_dup) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(
            &json!({
                "task": "First audit retry",
                "agent": "pi",
                "sendKey": "audit-step-1"
            })
            .to_string(),
        ),
    );
    assert_eq!(s1_dup, 200);
    assert_eq!(b1_dup["deduplicated"], true);
    assert_eq!(b1_dup["worker"]["id"], w1);
    assert_eq!(rt.spawned.lock_or_recover().len(), 1);

    // 3. Usage accumulation & stall watchdog (warns without killing, clears on activity).
    svc.on_worker_activity(
        &w1_tab,
        Some(WorkerUsage {
            input_tokens: 1200,
            output_tokens: 300,
            cache_read_tokens: 400,
            cache_write_tokens: 50,
            total_cost_usd: 0.012,
        }),
        None,
    );
    let after_usage = svc.list_workers("p1");
    assert_eq!(after_usage[0].usage.input_tokens, 1200);
    assert_eq!(after_usage[0].usage.output_tokens, 300);

    let future = after_usage[0].last_activity_at + 35_000;
    let stalled = svc.check_stalled_workers(future);
    assert_eq!(stalled.len(), 1);
    assert_eq!(stalled[0].id, w1);
    assert!(stalled[0].stalled);
    // Still running — never killed automatically.
    assert_eq!(stalled[0].status, WorkerStatus::Running);
    assert!(rt.stopped.lock_or_recover().is_empty());

    // Further activity clears stall flag.
    svc.on_worker_activity(&w1_tab, None, Some(0.02));
    let cleared = svc.list_workers("p1");
    assert!(!cleared[0].stalled);
    assert!((cleared[0].usage.total_cost_usd - 0.02).abs() < 1e-9);

    // 4. Consecutive failure circuit breaker (trips at 3, blocks 4th, resets via API).
    svc.on_worker_turn_end(&w1_tab, "failed 1", true);
    // Same sendKey is allowed to retry once previous attempt failed.
    let (s2, b2) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Retry 2", "sendKey": "audit-step-1" }).to_string()),
    );
    assert_eq!(s2, 200);
    let w2_tab = b2["worker"]["tabId"].as_str().unwrap().to_string();
    svc.on_worker_turn_end(&w2_tab, "failed 2", true);

    let (s3, b3) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Retry 3" }).to_string()),
    );
    assert_eq!(s3, 200);
    let w3_tab = b3["worker"]["tabId"].as_str().unwrap().to_string();
    svc.on_worker_turn_end(&w3_tab, "failed 3", true);

    let breakers = svc.list_circuit_breakers();
    assert_eq!(breakers.len(), 1);
    assert_eq!(breakers[0].failures, 3);
    assert!(breakers[0].open);

    let (s4, b4) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Blocked 4" }).to_string()),
    );
    assert_eq!(s4, 429);
    assert!(b4["error"].as_str().unwrap().contains("circuit breaker open"));

    // Reset breaker -> spawn succeeds again.
    let (sr, br) = raw_http(
        addr,
        "POST",
        "/v1/reset-breaker",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        None,
    );
    assert_eq!(sr, 200);
    assert_eq!(br["reset"], true);
    assert!(svc.list_circuit_breakers().is_empty());

    let (s5, _) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Allowed after reset" }).to_string()),
    );
    assert_eq!(s5, 200);

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}


#[test]
fn worktree_spawn_diff_merge_conflict_abort_and_clean() {
    let root = std::env::temp_dir().join(format!("mt-orch-wt-repo-{}", random_hex(4)));
    let data = std::env::temp_dir().join(format!("mt-orch-wt-data-{}", random_hex(4)));
    fs::create_dir_all(&root).unwrap();

    // Initialize a real git repository with one commit.
    git_stdout_checked(&root, &["init"]).unwrap();
    git_stdout_checked(&root, &["config", "user.name", "Tester"]).unwrap();
    git_stdout_checked(&root, &["config", "user.email", "tester@example.com"]).unwrap();
    fs::write(root.join("shared.txt"), "line1\n").unwrap();
    git_stdout_checked(&root, &["add", "."]).unwrap();
    git_stdout_checked(&root, &["commit", "-m", "init"]).unwrap();

    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, rt.clone()).unwrap();
    let auth = format!("Bearer {}", svc.token());
    let addr = svc.addr;

    // Spawn two workers with --worktree on the same repo.
    let (s1, b1) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Edit feature A", "worktree": true }).to_string()),
    );
    assert_eq!(s1, 200, "spawn 1 failed: {b1}");
    let w1_id = b1["worker"]["id"].as_str().unwrap().to_string();
    let w1_path = PathBuf::from(b1["worker"]["cwd"].as_str().unwrap());
    let w1_branch = b1["worker"]["worktree"]["branch"].as_str().unwrap().to_string();
    assert!(w1_path.starts_with(data.join("worktrees")));
    assert!(w1_path.exists());
    assert_eq!(w1_branch, format!("mt-worker/{w1_id}"));

    let (s2, b2) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Edit conflicting", "worktree": true }).to_string()),
    );
    assert_eq!(s2, 200);
    let w2_id = b2["worker"]["id"].as_str().unwrap().to_string();
    let w2_path = PathBuf::from(b2["worker"]["cwd"].as_str().unwrap());

    // Worker 1 edits shared.txt + adds a new untracked file, then finishes.
    fs::write(w1_path.join("shared.txt"), "line1\nworker1\n").unwrap();
    fs::write(w1_path.join("new_file.txt"), "hello\n").unwrap();
    svc.on_worker_turn_end(&format!("orch-{w1_id}"), "done 1", false);

    // Worker 2 makes a conflicting edit to shared.txt and finishes.
    fs::write(w2_path.join("shared.txt"), "line1\nworker2-conflict\n").unwrap();
    svc.on_worker_turn_end(&format!("orch-{w2_id}"), "done 2", false);

    // Diff preview sees both modified + untracked files.
    let diff1 = svc.worktree_diff(&w1_id).unwrap();
    assert!(diff1.has_uncommitted);
    assert!(diff1.changed_files.contains(&"shared.txt".to_string()));
    assert!(diff1.changed_files.contains(&"new_file.txt".to_string()));
    assert!(diff1.diff.contains("worker1"));
    assert!(diff1.diff.contains("hello"));

    // Dirty main repo blocks merge without touching uncommitted user edits.
    fs::write(root.join("dirty.tmp"), "do not touch\n").unwrap();
    let dirty_res = svc.worktree_merge(&w1_id).unwrap();
    assert!(!dirty_res.merged);
    assert_eq!(dirty_res.strategy, "dirty-repo");
    fs::remove_file(root.join("dirty.tmp")).unwrap();

    // Clean merge of worker 1 succeeds (--no-ff, auto-committing worker's uncommitted files).
    let merge1 = svc.worktree_merge(&w1_id).unwrap();
    assert!(merge1.merged, "merge1 failed: {}", merge1.message);
    assert_eq!(merge1.strategy, "merge-no-ff");
    assert!(merge1.worker.worktree.as_ref().unwrap().merged);
    assert_eq!(
        fs::read_to_string(root.join("shared.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "line1\nworker1\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("new_file.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "hello\n"
    );

    // Merging worker 2 hits conflict -> auto merge --abort -> main repo stays completely clean!
    let merge2 = svc.worktree_merge(&w2_id).unwrap();
    assert!(!merge2.merged);
    assert_eq!(merge2.strategy, "conflict-aborted");
    assert!(merge2.conflicts.contains(&"shared.txt".to_string()));
    let main_status = git_stdout_checked(&root, &["status", "--porcelain"]).unwrap();
    assert!(main_status.trim().is_empty(), "main repo must stay clean after aborted conflict");

    // Cleaning unmerged worker 2 without force is refused; with force succeeds.
    assert!(svc.worktree_clean(&w2_id, false).is_err());
    let cleaned2 = svc.worktree_clean(&w2_id, true).unwrap();
    assert!(cleaned2.worktree.as_ref().unwrap().cleaned);
    assert!(!w2_path.exists());

    // Cleaning merged worker 1 without force succeeds directly.
    let cleaned1 = svc.worktree_clean(&w1_id, false).unwrap();
    assert!(cleaned1.worktree.as_ref().unwrap().cleaned);
    assert!(!w1_path.exists());

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}


#[test]
fn persists_state_across_restart_marks_interrupted_and_resumes_with_same_session_id() {
    let root = temp_dir("persist-root");
    let data = temp_dir("persist-data");
    let rt1 = FakeRuntime::new(root.clone());
    let svc1 = OrchestrationService::start(&data, rt1.clone()).unwrap();
    let auth1 = format!("Bearer {}", svc1.token());
    let addr1 = svc1.addr;

    // Spawn two workers: finish one, leave the second active.
    let (s1, b1) = raw_http(
        addr1,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth1), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Done before restart", "agent": "claude" }).to_string()),
    );
    assert_eq!(s1, 200);
    let w1_id = b1["worker"]["id"].as_str().unwrap().to_string();
    svc1.on_worker_turn_end(&format!("orch-{w1_id}"), "all done", false);

    let (s2, b2) = raw_http(
        addr1,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth1), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "In progress when restart hits", "agent": "claude" }).to_string()),
    );
    assert_eq!(s2, 200);
    let w2_id = b2["worker"]["id"].as_str().unwrap().to_string();
    let w2_session_id = b2["worker"]["sessionId"].as_str().unwrap().to_string();

    // Shut down service (marks active worker Interrupted and saves orchestration.json).
    svc1.shutdown();
    assert!(data.join("orchestration.json").exists());

    // Start a brand-new service against the same data_dir (simulating app restart).
    let rt2 = FakeRuntime::new(root.clone());
    let svc2 = OrchestrationService::start(&data, rt2.clone()).unwrap();
    let all = svc2.list_all_workers();
    assert_eq!(all.len(), 2);
    let w1_after = all.iter().find(|w| w.id == w1_id).unwrap();
    let w2_after = all.iter().find(|w| w.id == w2_id).unwrap();
    assert_eq!(w1_after.status, WorkerStatus::Completed);
    assert_eq!(w2_after.status, WorkerStatus::Interrupted);
    assert_eq!(w2_after.session_id, w2_session_id);

    // Resume the interrupted worker -> reuses exact same session_id with resume=true.
    let resumed = svc2.resume_worker(&w2_id, Some("Please continue")).unwrap();
    assert_eq!(resumed.status, WorkerStatus::Running);
    assert_eq!(resumed.session_id, w2_session_id);
    let launches = rt2.spawned.lock().unwrap();
    assert_eq!(launches.len(), 1);
    assert!(launches[0].resume);
    assert_eq!(launches[0].session_id, w2_session_id);
    drop(launches);

    // Verify build_worker_spec for resumed Claude sets fresh=Some(false) (triggers --resume).
    let spec = build_worker_spec(&rt2.spawned.lock().unwrap()[0]).expect("resumed worker spec valid");
    assert_eq!(spec.fresh, Some(false));
    assert_eq!(spec.session_id.as_deref(), Some(w2_session_id.as_str()));
    assert!(crate::chat_process::validate(&spec).is_ok());

    svc2.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn task_dag_dependencies_decision_gate_and_ready_wake() {
    let root = temp_dir("dag-root");
    let data = temp_dir("dag-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, rt.clone()).unwrap();
    let auth = format!("Bearer {}", svc.token());
    let addr = svc.addr;

    // Create run.
    let (sr, br) = raw_http(
        addr,
        "POST",
        "/v1/run/create",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "title": "Feature Rollout" }).to_string()),
    );
    assert_eq!(sr, 200);
    let run_id = br["run"]["id"].as_str().unwrap().to_string();

    // Create T1 (no deps -> ready) and T2 (depends on T1, requires_gate=true -> pending).
    let (st1, bt1) = raw_http(
        addr,
        "POST",
        "/v1/task/create",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "runId": run_id, "title": "Draft API" }).to_string()),
    );
    assert_eq!(st1, 200);
    assert_eq!(bt1["task"]["status"], "ready");
    let t1_id = bt1["task"]["id"].as_str().unwrap().to_string();

    let (st2, bt2) = raw_http(
        addr,
        "POST",
        "/v1/task/create",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(
            &json!({
                "runId": run_id,
                "title": "Deploy to prod",
                "deps": [t1_id],
                "requiresGate": true
            })
            .to_string(),
        ),
    );
    assert_eq!(st2, 200);
    assert_eq!(bt2["task"]["status"], "pending");
    let t2_id = bt2["task"]["id"].as_str().unwrap().to_string();

    // Attempting to spawn T2 while pending is refused with 409.
    let (sb, _) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Skip ahead", "taskId": t2_id }).to_string()),
    );
    assert_eq!(sb, 409);

    // Spawn T1 -> task becomes running.
    let (ss1, bs1) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Implement API", "taskId": t1_id }).to_string()),
    );
    assert_eq!(ss1, 200);
    let w1_id = bs1["worker"]["id"].as_str().unwrap().to_string();

    // Finish T1 -> T2 advances to waiting_gate (still blocked from spawning until approved!).
    svc.on_worker_turn_end(&format!("orch-{w1_id}"), "API done", false);
    let tasks_mid = svc.list_tasks(Some("p1"), Some(&run_id), false);
    let t2_mid = tasks_mid.iter().find(|t| t.id == t2_id).unwrap();
    assert_eq!(t2_mid.status, TaskStatus::WaitingGate);

    let (sg_block, _) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Bypass gate", "taskId": t2_id }).to_string()),
    );
    assert_eq!(sg_block, 409);

    // Coordinator finishes processing T1 completion and returns idle.
    rt.set_parent_state(
        "p1",
        ParentSessionState::RpcIdle {
            tab_id: "tab-p1".into(),
            agent: "pi".into(),
        },
    );
    svc.on_session_idle("p1");
    // User approves Decision Gate -> T2 becomes ready and coordinator is woken!
    let approved = svc.decide_gate(&t2_id, true, Some("LGTM")).unwrap();
    assert_eq!(approved.status, TaskStatus::Ready);
    let prompts = rt.prompts.lock().unwrap();
    assert!(prompts.iter().any(|(_, _, txt)| txt.contains("Decision gate APPROVED")));
    drop(prompts);

    // Now spawning T2 succeeds and completing T2 marks the Run Completed!
    let (ss2, bs2) = raw_http(
        addr,
        "POST",
        "/v1/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "task": "Deploy now", "taskId": t2_id }).to_string()),
    );
    assert_eq!(ss2, 200);
    let w2_id = bs2["worker"]["id"].as_str().unwrap().to_string();
    svc.on_worker_turn_end(&format!("orch-{w2_id}"), "Deployed", false);

    let runs = svc.list_runs(Some("p1"));
    assert_eq!(runs[0].status, RunStatus::Completed);

    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn worker_stop_reason_and_orch_spawn_alias_with_item_id_roundtrip() {
    let root = temp_dir("stop-root");
    let data = temp_dir("stop-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, rt.clone()).unwrap();
    let auth = format!("Bearer {}", svc.token());
    let addr = svc.addr;

    // Verify `/v1/orch/spawn` alias works identically to `/v1/spawn` and accepts `itemId`.
    let (status, body) = raw_http(
        addr,
        "POST",
        "/v1/orch/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(
            &json!({
                "title": "Completed worker",
                "task": "Finish cleanly",
                "agent": "pi",
                "itemId": "item_demo"
            })
            .to_string(),
        ),
    );
    assert_eq!(status, 200, "body={body}");
    let w1_id = body["worker"]["id"].as_str().unwrap().to_string();
    svc.on_worker_turn_end_with_limit(&format!("orch-{w1_id}"), "All set", false, false);
    let w1 = svc.list_workers("p1").into_iter().find(|w| w.id == w1_id).unwrap();
    assert_eq!(w1.status, WorkerStatus::Completed);
    assert_eq!(w1.stop_reason.as_deref(), Some("completed"));

    // Usage-limit stop sets `stop_reason = "usage_limit"`.
    let (s2, b2) = raw_http(
        addr,
        "POST",
        "/v1/orch/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "title": "Limited worker", "task": "Hit quota", "agent": "pi" }).to_string()),
    );
    assert_eq!(s2, 200);
    let w2_id = b2["worker"]["id"].as_str().unwrap().to_string();
    svc.on_worker_turn_end_with_limit(&format!("orch-{w2_id}"), "429 quota", true, true);
    let w2 = svc.list_workers("p1").into_iter().find(|w| w.id == w2_id).unwrap();
    assert_eq!(w2.status, WorkerStatus::Failed);
    assert_eq!(w2.stop_reason.as_deref(), Some("usage_limit"));

    // Explicit stop sets `stop_reason = "cancelled"`.
    let (s3, b3) = raw_http(
        addr,
        "POST",
        "/v1/orch/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "title": "Cancelled worker", "task": "Run forever", "agent": "pi" }).to_string()),
    );
    assert_eq!(s3, 200);
    let w3_id = b3["worker"]["id"].as_str().unwrap().to_string();
    let stopped = svc.stop_worker_from_ui(&w3_id).unwrap();
    assert_eq!(stopped.status, WorkerStatus::Cancelled);
    assert_eq!(stopped.stop_reason.as_deref(), Some("cancelled"));

    // Plain error turn sets `stop_reason = "error"`.
    let (s4, b4) = raw_http(
        addr,
        "POST",
        "/v1/orch/spawn",
        &[("Authorization", &auth), ("X-MT-Session-Id", "p1")],
        Some(&json!({ "title": "Error worker", "task": "Boom", "agent": "pi" }).to_string()),
    );
    assert_eq!(s4, 200);
    let w4_id = b4["worker"]["id"].as_str().unwrap().to_string();
    svc.on_worker_turn_end_with_limit(&format!("orch-{w4_id}"), "Crash", true, false);
    let w4 = svc.list_workers("p1").into_iter().find(|w| w.id == w4_id).unwrap();
    assert_eq!(w4.status, WorkerStatus::Failed);
    assert_eq!(w4.stop_reason.as_deref(), Some("error"));

    // Verify legacy WorkerRecord JSON without `botItemId` / `stopReason` deserializes cleanly.
    let mut val = serde_json::to_value(&w1).unwrap();
    val.as_object_mut().unwrap().remove("botItemId");
    val.as_object_mut().unwrap().remove("stopReason");
    let decoded: WorkerRecord = serde_json::from_value(val).unwrap();
    assert_eq!(decoded.bot_item_id, None);
    assert_eq!(decoded.stop_reason, None);

    let _ = rt;
    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn non_fatal_send_rejection_keeps_running_worker_alive() {
    let root = temp_dir("nonfatal-send");
    let data = temp_dir("nonfatal-send-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, rt.clone()).unwrap();
    let auth = format!("Bearer {}", svc.token());
    let headers = [
        ("Authorization", auth.as_str()),
        ("X-MT-Session-Id", "p-send"),
    ];
    let (st, spawned) = raw_http(
        svc.addr,
        "POST",
        "/v1/orch/spawn",
        &headers,
        Some(&json!({ "title": "Busy worker", "task": "Work", "agent": "pi" }).to_string()),
    );
    assert_eq!(st, 200);
    let worker_id = spawned["worker"]["id"].as_str().unwrap().to_string();
    *rt.fail_next_prompt.lock_or_recover() = Some(
        "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message.".into(),
    );
    let (st, _) = raw_http(
        svc.addr,
        "POST",
        "/v1/send",
        &headers,
        Some(&json!({ "workerId": worker_id, "message": "follow up" }).to_string()),
    );
    assert_eq!(st, 500);
    let worker = svc.list_workers("p-send").into_iter().find(|w| w.id == worker_id).unwrap();
    assert_eq!(worker.status, WorkerStatus::Running);
    assert_eq!(worker.stop_reason, None);
    svc.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

#[test]
fn close_workers_stops_removes_and_persists_dismissal_across_restart() {
    let root = temp_dir("close-root");
    let data = temp_dir("close-data");
    let rt = FakeRuntime::new(root.clone());
    let svc = OrchestrationService::start(&data, rt.clone()).unwrap();
    let addr = svc.addr;
    let auth = format!("Bearer {}", svc.token());
    let spawn = |session: &str, title: &str| {
        let (st, body) = raw_http(
            addr,
            "POST",
            "/v1/spawn",
            &[("Authorization", &auth), ("X-MT-Session-Id", session)],
            Some(&json!({ "task": title, "title": title }).to_string()),
        );
        assert_eq!(st, 200);
        body["worker"]["id"].as_str().unwrap().to_string()
    };
    let w_done = spawn("p1", "done");
    let w_live = spawn("p1", "live");
    let w_other = spawn("p2", "other");
    svc.on_worker_turn_end(&format!("orch-{w_done}"), "finished", false);

    assert_eq!(svc.list_workers("p1").len(), 2);
    assert_eq!(svc.close_workers_from_ui(&[w_done.clone(), w_live.clone()]), 2);
    assert!(svc.list_workers("p1").is_empty(), "closed workers must vanish from snapshots");
    assert_eq!(svc.list_workers("p2").len(), 1, "other sessions stay intact");
    {
        let stopped = rt.stopped.lock_or_recover();
        assert!(stopped.iter().any(|(tab, reason)| tab == &format!("orch-{w_done}") && reason == "closed"));
        assert!(stopped.iter().any(|(tab, reason)| tab == &format!("orch-{w_live}") && reason == "closed"));
        assert!(!stopped.iter().any(|(tab, _)| tab == &format!("orch-{w_other}")));
    }

    svc.shutdown();
    let rt2 = FakeRuntime::new(root.clone());
    let svc2 = OrchestrationService::start(&data, rt2.clone()).unwrap();
    let all = svc2.list_all_workers();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].id, w_other);
    assert!(svc2.list_workers("p1").is_empty(), "dismissal must survive reload");
    svc2.shutdown();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(data);
}

