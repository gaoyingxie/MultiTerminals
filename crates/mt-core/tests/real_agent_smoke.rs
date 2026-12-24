//! Opt-in smoke test against the real `pi`, `claude` and `codex` CLIs.
//!
//! Skipped unless `MT_REAL_AGENTS=1`, so `cargo test --workspace` stays fast and
//! network-free by default:
//!
//! ```text
//! MT_REAL_AGENTS=1 cargo test -p mt-core --test real_agent_smoke -- --nocapture
//! ```
//!
//! Every agent runs in a private temp cwd with an isolated `USERPROFILE`/`HOME`
//! (and an isolated `MT_USER_DATA_DIR`) so nothing writes to the owner's
//! `~/.claude`, `~/.codex` or `~/.pi`. Existing login/provider config is copied
//! **into** the temp home read-only-from-source (never printed, never modified in
//! place) because the local gateway credentials live in those files. Agent
//! processes are then started through the real `mt_core::chat_process` backend
//! (`open_headless` + `open` for the event sink), prompted via `send_prompt`, and
//! torn down with `close_and_wait` + `shutdown_all`.
//!
//! The test asserts that each agent answers with `GPUI_AGENT_OK` within 120 s and
//! prints one diagnostic line per agent (elapsed ms, marker observed, status).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mt_core::chat_process::{
    self, ChatEventSink, ChatProcessSpec, ChatRpcEvent,
};
use mt_core::orchestration::LaunchContext;
use serde_json::Value;

const MARKER: &str = "GPUI_AGENT_OK";
const PROMPT: &str = "Reply with exactly: GPUI_AGENT_OK";
const TIMEOUT: Duration = Duration::from_secs(120);

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

fn real_home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_default()
}

fn temp_root() -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "mt-real-agents-{}-{n}",
        std::process::id()
    ))
}

fn remove_dir_with_retries(dir: &Path, timeout: Duration) -> bool {
    if !dir.exists() {
        return true;
    }
    let deadline = Instant::now() + timeout;
    loop {
        let _ = fs::remove_dir_all(dir);
        if !dir.exists() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

struct TempGuard(PathBuf);

impl Drop for TempGuard {
    fn drop(&mut self) {
        let _ = remove_dir_with_retries(&self.0, Duration::from_secs(5));
    }
}

// ---------------------------------------------------------------------- setup

/// Copy the provider/credential config the real CLIs need into the temp home,
/// stripping hooks and MCP servers so a smoke prompt cannot run the owner's
/// custom automation. Source files are only read, never written.
fn seed_isolated_home(real_home: &Path, temp_home: &Path) -> Result<(), String> {
    fs::create_dir_all(temp_home.join(".pi").join("agent"))
        .map_err(|e| format!("create temp .pi/agent: {e}"))?;
    fs::create_dir_all(temp_home.join(".claude"))
        .map_err(|e| format!("create temp .claude: {e}"))?;
    fs::create_dir_all(temp_home.join(".codex"))
        .map_err(|e| format!("create temp .codex: {e}"))?;

    seed_pi(real_home, temp_home)?;
    seed_claude(real_home, temp_home)?;
    seed_codex(real_home, temp_home)?;
    Ok(())
}

fn seed_pi(real_home: &Path, temp_home: &Path) -> Result<(), String> {
    let src = real_home.join(".pi").join("agent");
    let dst = temp_home.join(".pi").join("agent");
    for name in ["models.json", "auth.json", "trust.json"] {
        let from = src.join(name);
        if from.is_file() {
            fs::copy(&from, dst.join(name))
                .map_err(|e| format!("copy pi {name} into temp home: {e}"))?;
        }
    }
    // Only the provider defaults are needed; packages/extensions/themes stay out
    // of the isolated profile so startup does not install or load extra modules.
    let settings_path = src.join("settings.json");
    let raw = fs::read_to_string(&settings_path)
        .map_err(|e| format!("read pi settings.json: {e}"))?;
    let value: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("parse pi settings.json: {e}"))?;
    let provider = value
        .get("defaultProvider")
        .and_then(Value::as_str)
        .unwrap_or("codemaker");
    let model = value
        .get("defaultModel")
        .and_then(Value::as_str)
        .unwrap_or("deepseek-flash");
    let minimal = serde_json::json!({
        "defaultProvider": provider,
        "defaultModel": model,
        "defaultThinkingLevel": "off",
        "hideThinkingBlock": true,
    });
    fs::write(
        dst.join("settings.json"),
        serde_json::to_string_pretty(&minimal).unwrap_or_default(),
    )
    .map_err(|e| format!("write temp pi settings.json: {e}"))?;
    Ok(())
}

fn seed_claude(real_home: &Path, temp_home: &Path) -> Result<(), String> {
    let src = real_home.join(".claude");
    let dst = temp_home.join(".claude");
    let settings_path = src.join("settings.json");
    if settings_path.is_file() {
        let raw = fs::read_to_string(&settings_path)
            .map_err(|e| format!("read claude settings.json: {e}"))?;
        let value: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("parse claude settings.json: {e}"))?;
        // Keep only env (gateway URL/token/model aliases) and model; hooks and
        // permission overrides from the owner's profile stay out of the test.
        let mut minimal = serde_json::Map::new();
        if let Some(env) = value.get("env") {
            minimal.insert("env".into(), env.clone());
        }
        if let Some(model) = value.get("model") {
            minimal.insert("model".into(), model.clone());
        }
        fs::write(
            dst.join("settings.json"),
            serde_json::to_string_pretty(&Value::Object(minimal)).unwrap_or_default(),
        )
        .map_err(|e| format!("write temp claude settings.json: {e}"))?;
    }
    let creds = src.join(".credentials.json");
    if creds.is_file() {
        fs::copy(&creds, dst.join(".credentials.json"))
            .map_err(|e| format!("copy claude credentials into temp home: {e}"))?;
    }
    Ok(())
}

fn seed_codex(real_home: &Path, temp_home: &Path) -> Result<(), String> {
    let src = real_home.join(".codex");
    let dst = temp_home.join(".codex");
    let auth = src.join("auth.json");
    if auth.is_file() {
        fs::copy(&auth, dst.join("auth.json"))
            .map_err(|e| format!("copy codex auth into temp home: {e}"))?;
    }
    let config = src.join("config.toml");
    if config.is_file() {
        let raw = fs::read_to_string(&config)
            .map_err(|e| format!("read codex config.toml: {e}"))?;
        let filtered = strip_codex_tables(&raw);
        fs::write(dst.join("config.toml"), filtered)
            .map_err(|e| format!("write temp codex config.toml: {e}"))?;
    }
    let catalog = src.join("codemaker-models.json");
    if catalog.is_file() {
        fs::copy(&catalog, dst.join("codemaker-models.json"))
            .map_err(|e| format!("copy codex model catalog into temp home: {e}"))?;
    }
    Ok(())
}

/// Drop `[mcp_servers...]` tables and the top-level `notify` array from the copied
/// Codex config: neither is needed for a one-line reply, and both can start the
/// owner's helper processes or touch the owner's profile.
fn strip_codex_tables(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut skip_table = false;
    let mut skipping_notify = false;
    let mut bracket_depth = 0i32;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if skipping_notify {
            bracket_depth += line.matches('[').count() as i32;
            bracket_depth -= line.matches(']').count() as i32;
            if bracket_depth <= 0 {
                skipping_notify = false;
            }
            continue;
        }
        if trimmed.starts_with('[') {
            skip_table = trimmed.starts_with("[mcp_servers");
        }
        if !skip_table && !trimmed.starts_with('#') && trimmed.starts_with("notify") {
            if let Some(rest) = trimmed.split_once('=').map(|(_, rest)| rest) {
                if rest.contains('[') {
                    bracket_depth = rest.matches('[').count() as i32
                        - rest.matches(']').count() as i32;
                    if bracket_depth > 0 {
                        skipping_notify = true;
                        continue;
                    }
                }
                if rest.trim().ends_with(']') || !rest.contains('[') {
                    continue;
                }
            }
        }
        if !skip_table {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn apply_isolated_env(root: &Path) -> Result<PathBuf, String> {
    let temp_home = root.join("home");
    let data_dir = root.join("data");
    let cwd = root.join("cwd");
    for dir in [&temp_home, &data_dir, &cwd] {
        fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    apply_isolated_env_inner(&temp_home, &data_dir)
}

fn apply_isolated_env_inner(temp_home: &Path, data_dir: &Path) -> Result<PathBuf, String> {
    let cwd = temp_home
        .parent()
        .map(|p| p.join("cwd"))
        .unwrap_or_else(|| temp_home.join("cwd"));
    // Inherited pi worker env (this test may itself run under MultiTerminals/pi)
    // must not leak into the child agents.
    for key in [
        "PI_SESSION_FILE",
        "PI_SESSION_ID",
        "PI_CODING_AGENT",
        "PI_PROVIDER",
        "PI_MODEL",
        "PI_REASONING_LEVEL",
        "MT_ORCH_ROLE",
        "MT_ORCH_CMD",
        "MT_ORCH_SCRIPT",
        "MT_SESSION_ID",
        "MT_WORKER_ID",
        "MT_BOT_ID",
        "MT_BOT_HOME",
        "MT_CHAT_VISUALS_DIR",
    ] {
        std::env::remove_var(key);
    }
    std::env::set_var("USERPROFILE", temp_home);
    std::env::set_var("HOME", temp_home);
    std::env::set_var("APPDATA", temp_home.join("AppData").join("Roaming"));
    std::env::set_var("LOCALAPPDATA", temp_home.join("AppData").join("Local"));
    std::env::set_var("CLAUDE_CONFIG_DIR", temp_home.join(".claude"));
    std::env::set_var("CODEX_HOME", temp_home.join(".codex"));
    std::env::set_var("PI_CODING_AGENT_DIR", temp_home.join(".pi").join("agent"));
    std::env::set_var("MT_USER_DATA_DIR", data_dir);
    Ok(cwd)
}

// ------------------------------------------------------------------ protocol

fn extract_content_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => {
            let parts: Vec<String> = items
                .iter()
                .filter_map(|item| match item {
                    Value::String(text) => Some(text.clone()),
                    Value::Object(obj) => {
                        let kind = obj.get("type").and_then(Value::as_str);
                        if kind == Some("text") || kind == Some("output_text") {
                            obj.get("text")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned)
                        } else {
                            None
                        }
                    }
                    _ => None,
                })
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("\n"))
            }
        }
        _ => None,
    }
}

/// Assistant text carried by one protocol record, per agent wire format. Only
/// assistant-role records are read, so a Codex `userMessage` echo of the prompt
/// cannot satisfy the marker on its own.
fn assistant_text(agent: &str, record: &Value) -> Option<String> {
    match agent {
        "pi" => {
            let kind = record.get("type").and_then(Value::as_str)?;
            match kind {
                "message_end" | "message_update" => {
                    let msg = record.get("message")?;
                    if msg.get("role").and_then(Value::as_str) != Some("assistant") {
                        return None;
                    }
                    msg.get("content").and_then(extract_content_text)
                }
                "agent_end" => {
                    let messages = record.get("messages")?.as_array()?;
                    messages.iter().rev().find_map(|msg| {
                        (msg.get("role").and_then(Value::as_str) == Some("assistant"))
                            .then(|| msg.get("content").and_then(extract_content_text))
                            .flatten()
                    })
                }
                _ => None,
            }
        }
        "claude" => {
            let kind = record.get("type").and_then(Value::as_str)?;
            match kind {
                "assistant" => record
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(extract_content_text),
                "result" => record
                    .get("result")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                _ => None,
            }
        }
        "codex" => {
            let method = record.get("method").and_then(Value::as_str)?;
            match method {
                "item/completed" => {
                    let item = record.pointer("/params/item")?;
                    if item.get("type").and_then(Value::as_str) != Some("agentMessage") {
                        return None;
                    }
                    item.get("text")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                }
                "item/agentMessage/delta" => record
                    .pointer("/params/delta")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                _ => None,
            }
        }
        _ => None,
    }
}

fn sanitize(text: &str) -> String {
    let lowered = text.to_ascii_lowercase();
    for needle in ["token", "secret", "password", "authorization", "api_key", "api-key", "bearer"] {
        if lowered.contains(needle) {
            return format!("<redacted line: {} chars>", text.chars().count());
        }
    }
    text.chars().take(400).collect()
}

struct AgentOutcome {
    agent: &'static str,
    elapsed_ms: u128,
    marker_observed: bool,
    excerpt: String,
    records: usize,
    stderr_count: usize,
    failure: Option<String>,
}

fn run_agent(agent: &'static str, cwd: &Path, root: &Path) -> AgentOutcome {
    let started = Instant::now();
    let tab_id = format!(
        "real-agent-{agent}-{}-{}",
        std::process::id(),
        started.elapsed().as_nanos()
    );
    let cwd_string = cwd.to_string_lossy().into_owned();
    let prompt = PROMPT.to_string();
    let session_file = if agent == "pi" {
        Some(
            root.join("pi-session.jsonl")
                .to_string_lossy()
                .into_owned(),
        )
    } else {
        None
    };
    let extra_args: Vec<String> = match agent {
        "pi" => [
            "--approve",
            "--no-tools",
            "--no-context-files",
            "--no-mcp",
            "--no-skills",
            "--no-prompt-templates",
        ]
        .into_iter()
        .map(String::from)
        .collect(),
        "claude" => vec!["--no-session-persistence".to_string()],
        _ => Vec::new(),
    };
    let spec = ChatProcessSpec {
        tab_id: tab_id.clone(),
        cwd: cwd_string,
        agent: Some(agent.to_string()),
        permission: None,
        session_file,
        session_id: None,
        fork_from: None,
        fresh: None,
        provider: None,
        model: None,
        extra_args,
        bot_id: None,
    };
    if let Err(error) = chat_process::validate(&spec) {
        return AgentOutcome {
            agent,
            elapsed_ms: started.elapsed().as_millis(),
            marker_observed: false,
            excerpt: String::new(),
            records: 0,
            stderr_count: 0,
            failure: Some(format!("validate failed: {error}")),
        };
    }

    // Real backend wiring: open_headless starts the process; `open` with the same
    // spec re-attaches only an event sink and returns the live process.
    if let Err(error) =
        chat_process::open_headless(spec.clone(), LaunchContext::coordinator(tab_id.clone()))
    {
        return AgentOutcome {
            agent,
            elapsed_ms: started.elapsed().as_millis(),
            marker_observed: false,
            excerpt: String::new(),
            records: 0,
            stderr_count: 0,
            failure: Some(format!("open_headless failed: {error}")),
        };
    }
    let (tx, rx): (mpsc::Sender<ChatRpcEvent>, Receiver<ChatRpcEvent>) = mpsc::channel();
    let sink: ChatEventSink = Arc::new(move |event| {
        let _ = tx.send(event);
    });
    if let Err(error) = chat_process::open(spec.clone(), sink) {
        let _ = chat_process::close_and_wait(&tab_id, "smoke-open-failed");
        return AgentOutcome {
            agent,
            elapsed_ms: started.elapsed().as_millis(),
            marker_observed: false,
            excerpt: String::new(),
            records: 0,
            stderr_count: 0,
            failure: Some(format!("open(attach sink) failed: {error}")),
        };
    }

    if let Err(error) = chat_process::send_prompt(&tab_id, agent, &prompt) {
        let _ = chat_process::close_and_wait(&tab_id, "smoke-send-failed");
        return AgentOutcome {
            agent,
            elapsed_ms: started.elapsed().as_millis(),
            marker_observed: false,
            excerpt: String::new(),
            records: 0,
            stderr_count: 0,
            failure: Some(format!("send_prompt failed: {error}")),
        };
    }

    let deadline = Instant::now() + TIMEOUT;
    let mut records = 0usize;
    let mut stderr_lines: Vec<String> = Vec::new();
    let mut delta_buffer = String::new();
    let mut excerpt = String::new();
    let mut marker_observed = false;
    let mut exit_code: Option<Option<i32>> = None;
    let mut bad_lines = 0usize;

    while !marker_observed {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(200))) {
            Ok(ChatRpcEvent::Batch { records: batch }) => {
                for record in &batch {
                    records += 1;
                    if let Some(text) = assistant_text(agent, record) {
                        if agent == "codex" {
                            delta_buffer.push_str(&text);
                        }
                        let candidate = if agent == "codex" {
                            delta_buffer.as_str()
                        } else {
                            text.as_str()
                        };
                        if candidate.contains(MARKER) {
                            marker_observed = true;
                            excerpt = candidate.trim().chars().take(240).collect();
                            break;
                        }
                        if !text.trim().is_empty() {
                            excerpt = text.trim().chars().take(240).collect();
                        }
                    }
                    if let Some(err) = record.get("error") {
                        if !err.is_null() && excerpt.is_empty() {
                            excerpt = format!("protocol error: {}", err);
                        }
                    }
                }
            }
            Ok(ChatRpcEvent::Stderr { line }) => {
                stderr_lines.push(sanitize(&line));
            }
            Ok(ChatRpcEvent::Bad { error, .. }) => {
                bad_lines += 1;
                if excerpt.is_empty() {
                    excerpt = format!("bad record: {}", sanitize(&error));
                }
            }
            Ok(ChatRpcEvent::Exit { code }) => {
                exit_code = Some(code);
                break;
            }
            Ok(ChatRpcEvent::Sequenced { event, .. }) => {
                match *event {
                    ChatRpcEvent::Batch { records: batch } => {
                        records += batch.len();
                        for record in &batch {
                            if excerpt.is_empty() {
                                if let Some(text) = assistant_text(agent, record) {
                                    if !text.trim().is_empty() {
                                        excerpt = text.trim().chars().take(240).collect();
                                    }
                                    if text.contains(MARKER) {
                                        marker_observed = true;
                                    }
                                }
                            }
                        }
                    }
                    ChatRpcEvent::Exit { code } => {
                        exit_code = Some(code);
                        break;
                    }
                    _ => {}
                }
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    let status = chat_process::status(&tab_id);
    let elapsed_ms = started.elapsed().as_millis();
    let failure = if marker_observed {
        None
    } else {
        let status_line = match &status {
            Some(s) => format!(
                "running={} pid={} code={:?} stderr_tail={:?}",
                s.running,
                s.pid,
                s.code,
                s.stderr
                    .iter()
                    .rev()
                    .take(4)
                    .map(|line| sanitize(line))
                    .collect::<Vec<_>>()
            ),
            None => "status=None".to_string(),
        };
        Some(format!(
            "marker {MARKER} not observed within {}s (records={records}, stderr={stderr_lines:?}, bad={bad_lines}, exit={exit_code:?}, excerpt={excerpt:?}, {status_line})",
            TIMEOUT.as_secs()
        ))
    };

    let _ = chat_process::close_and_wait(&tab_id, "smoke-complete");
    let stderr_count = status.as_ref().map(|s| s.stderr.len()).unwrap_or(0) + stderr_lines.len();
    AgentOutcome {
        agent,
        elapsed_ms,
        marker_observed,
        excerpt,
        records,
        stderr_count,
        failure,
    }
}

struct SilentSink;

impl mt_core::host_spi::SingleTurnSink for SilentSink {
    fn on_event(&self, _event: mt_core::host_spi::SingleTurnEvent) {}
}
#[test]
fn real_agent_smoke() {
    if !env_flag("MT_REAL_AGENTS") {
        println!("REAL_AGENT_SMOKE_SKIP: set MT_REAL_AGENTS=1 to run against real pi/claude/codex");
        return;
    }

    let root = temp_root();
    let _ = fs::remove_dir_all(&root);
    let guard = TempGuard(root.clone());
    let real_home = real_home();
    if real_home.as_os_str().is_empty() {
        panic!("REAL_AGENT_SMOKE_FAIL: USERPROFILE/HOME is not set");
    }

    let setup = (|| -> Result<(PathBuf, PathBuf), String> {
        let temp_home = root.join("home");
        let data_dir = root.join("data");
        fs::create_dir_all(&temp_home).map_err(|e| format!("create temp home: {e}"))?;
        fs::create_dir_all(&data_dir).map_err(|e| format!("create temp data dir: {e}"))?;
        seed_isolated_home(&real_home, &temp_home)?;
        let cwd = apply_isolated_env(&root)?;
        Ok((temp_home, cwd))
    })();
    let (_temp_home, cwd) = match setup {
        Ok(value) => value,
        Err(error) => panic!("REAL_AGENT_SMOKE_FAIL setup: {error}"),
    };

    // Optional subset selection for debugging: MT_REAL_AGENTS_ONLY=pi,claude
    let only: Vec<String> = std::env::var("MT_REAL_AGENTS_ONLY")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let agents: Vec<&'static str> = ["pi", "claude", "codex"]
        .into_iter()
        .filter(|agent| only.is_empty() || only.iter().any(|name| name == agent))
        .collect();

    let mut outcomes = Vec::new();
    for agent in &agents {
        println!("REAL_AGENT_SMOKE: starting agent={agent}");
        let outcome = run_agent(agent, &cwd, &root);
        println!(
            "REAL_AGENT_SMOKE: agent={} result={} elapsed_ms={} marker_observed={} records={} stderr_lines={} excerpt={:?}",
            outcome.agent,
            if outcome.marker_observed { "PASS" } else { "FAIL" },
            outcome.elapsed_ms,
            outcome.marker_observed,
            outcome.records,
            outcome.stderr_count,
            outcome.excerpt
        );
        if let Some(failure) = &outcome.failure {
            println!("REAL_AGENT_SMOKE: agent={} failure={failure}", outcome.agent);
        }
        outcomes.push(outcome);
    }
    if agents.contains(&"claude") {
        println!("REAL_AGENT_SMOKE: starting claude single-turn with synthetic run_session_id");
        mt_core::chat_process::init_host_spi();
        let sink = SilentSink;
        let req = mt_core::host_spi::SingleTurnRequest {
            agent: mt_core::host_spi::ChatAgentKind::Claude,
            owner_id: String::new(),
            home_path: cwd.clone(),
            run_id: "run_single_turn_smoke".to_string(),
            run_session_id: "botrun_run_single_turn_smoke".to_string(),
            execution_policy: mt_core::execution_policy::SessionExecutionPolicy::MemoryOnly,
            prompt: PROMPT.to_string(),
            model: None,
            provider: None,
            effort: None,
            permission: "default".to_string(),
        };
        let started = Instant::now();
        match mt_core::host_spi::run_single_turn(req, &sink) {
            Ok(result) if result.reply_text.contains(MARKER) => {
                println!(
                    "REAL_AGENT_SMOKE: claude single-turn PASS elapsed_ms={} session_id={:?}",
                    started.elapsed().as_millis(),
                    result.session_id
                );
            }
            Ok(result) => {
                let failure = format!(
                    "single-turn reply did not contain {MARKER}: excerpt={:?}",
                    sanitize(&result.reply_text)
                );
                println!("REAL_AGENT_SMOKE: claude single-turn failure={failure}");
                outcomes.push(AgentOutcome {
                    agent: "claude-single-turn",
                    elapsed_ms: started.elapsed().as_millis(),
                    marker_observed: false,
                    excerpt: sanitize(&result.reply_text),
                    records: 0,
                    stderr_count: 0,
                    failure: Some(failure),
                });
            }
            Err(error) => {
                let failure = format!("single-turn failed: {}", sanitize(&error));
                println!("REAL_AGENT_SMOKE: claude single-turn failure={failure}");
                outcomes.push(AgentOutcome {
                    agent: "claude-single-turn",
                    elapsed_ms: started.elapsed().as_millis(),
                    marker_observed: false,
                    excerpt: String::new(),
                    records: 0,
                    stderr_count: 0,
                    failure: Some(failure),
                });
            }
        }
    }

    chat_process::shutdown_all();
    // Give killed children a moment to release files before the temp cleanup.
    std::thread::sleep(Duration::from_millis(400));
    let removed = remove_dir_with_retries(&root, Duration::from_secs(5));
    if !removed {
        println!(
            "REAL_AGENT_SMOKE_WARN: could not remove temp root {}",
            root.display()
        );
    } else {
        std::mem::forget(guard);
    }

    let failed: Vec<&AgentOutcome> = outcomes
        .iter()
        .filter(|outcome| !outcome.marker_observed)
        .collect();
    assert!(
        failed.is_empty(),
        "REAL_AGENT_SMOKE_FAIL: {} of {} agents failed: {}",
        failed.len(),
        outcomes.len(),
        failed
            .iter()
            .map(|o| format!("{}: {}", o.agent, o.failure.clone().unwrap_or_default()))
            .collect::<Vec<_>>()
            .join(" | ")
    );
    println!(
        "REAL_AGENT_SMOKE_PASS agents={}",
        outcomes
            .iter()
            .map(|o| format!("{}({}ms)", o.agent, o.elapsed_ms))
            .collect::<Vec<_>>()
            .join(" ")
    );
}
