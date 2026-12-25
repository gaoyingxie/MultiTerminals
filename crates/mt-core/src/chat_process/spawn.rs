//! Agent executable resolution, command construction, guidance injection and process spawning.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use serde_json::Value;

use super::spec::{build_args, parse_agent, Agent};
use super::wire::claude_capability_env;
use super::{agent_kind, ChatProcessSpec};

/// The executable that will speak the protocol. On Windows an npm install exposes `pi` as a shell shim plus `pi.cmd`; only the `.cmd` is executable through `CreateProcess`, and `which` can return the shim first (it has no extension). Prefer the batch entry when both exist.
pub(crate) fn agent_program(agent: Agent) -> Result<String, String> {
    let name = agent.command();
    let found = crate::which::which(name).ok_or_else(|| {
        format!("Could not find {name}: check that it is on PATH, or point at an executable in settings")
    })?;
    #[cfg(windows)]
    {
        let lower = found.to_ascii_lowercase();
        if lower.ends_with(".cmd") || lower.ends_with(".bat") {
            return Ok(found);
        }
        let cmd = format!("{found}.cmd");
        if Path::new(&cmd).is_file() {
            return Ok(cmd);
        }
    }
    Ok(found)
}

/// Quote one argv entry for `cmd.exe`. Values are already free of `"` (see `validate_value`), so wrapping is the whole job. The caller wraps the finished line in one more pair: with `/S`, `cmd` strips exactly the outer quotes and leaves the rest for the child.
#[cfg(windows)]
pub(super) fn quote_cmd(value: &str) -> String {
    format!("\"{value}\"")
}

/// Build the child command for one agent, with the Windows shim handled once.
pub(super) fn agent_command(program: &str, args: &[String], cwd: &str) -> Result<Command, String> {
    if !Path::new(cwd).is_dir() {
        return Err(format!("Working directory does not exist: {cwd}"));
    }

    let mut command;
    #[cfg(windows)]
    {
        let lower = program.to_ascii_lowercase();
        if lower.ends_with(".cmd") || lower.ends_with(".bat") {
            // `cmd /S /C` is how a batch shim is started. The doubled outer quote is the documented form that keeps a path with spaces intact.
            let mut line = quote_cmd(program);
            for arg in args {
                line.push(' ');
                line.push_str(&quote_cmd(arg));
            }
            command = Command::new("cmd.exe");
            command.args(["/D", "/S", "/C"]);
            // `raw_arg`, not `arg`: std quotes arguments for a C runtime, which is not what `cmd /C` parses. Handing it the finished line verbatim is the only form that survives a path with spaces (verified against the npm shim: without this, `--version` printed nothing and exited 0).
            use std::os::windows::process::CommandExt;
            command.raw_arg(format!("\"{line}\""));
        } else {
            command = Command::new(program);
            command.args(args);
        }
    }
    #[cfg(not(windows))]
    {
        command = Command::new(program);
        command.args(args);
    }

    command.current_dir(cwd);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// A console must not flash for a background protocol process.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    super::apply_path_budget_to_command(&mut command, Some(program));

    Ok(command)
}

/// Where a launch keeps its inline visuals, when they are on. Created before the launch, so the folder the guidance names exists by the agent's first reply.
pub(super) fn visuals_dir_for(spec: &ChatProcessSpec, visuals_enabled: bool) -> Option<PathBuf> {
    if !visuals_enabled {
        return None;
    }
    match crate::chat_visuals::ensure_session_dir(&spec.tab_id, spec.session_id.as_deref()) {
        Ok(dir) => Some(dir),
        Err(err) => {
            crate::log::log(
                "chat",
                "failed to prepare chat visuals directory; continuing without inline visuals",
                Some(&format!("tab={} {err}", spec.tab_id)),
            );
            None
        }
    }
}

/// The app's own guidance for an agent that takes it as text — Claude's `--append-system-prompt`, Codex's `developerInstructions` — so the two read the same words: orchestration first, then inline visuals.
pub(super) fn browser_prompt_enabled(bot_id: Option<&str>, bot_inherited_worker: bool) -> bool { bot_id.is_none() && !bot_inherited_worker && crate::host_spi::browser_open() }
pub(super) fn agent_guidance(agent: Agent, orch: Option<&crate::orchestration::LaunchContext>, visuals_dir: Option<&Path>, bot_id: Option<&str>, tab_id: Option<&str>) -> Option<String> {
    let visuals_prompt: fn(&str) -> Option<String> = match agent {
        // Pi loads both as extensions instead (see `spawn_agent`).
        Agent::Pi => return None,
        Agent::Claude => crate::chat_visuals::claude_system_prompt,
        Agent::Codex => crate::chat_visuals::agent_system_prompt,
    };
    let mut prompts: Vec<String> = Vec::new();
    if let Some(prompt) = orch.and_then(|ctx| crate::orchestration::claude_system_prompt(ctx.role)) {
        prompts.push(prompt);
    }
    if let Some(ctx) = orch {
        let bot_inherited_worker = bot_id.is_none()
            && matches!(ctx.role, crate::orchestration::OrchRole::Worker)
            && crate::host_spi::is_bot_or_inherited_session(&ctx.session_id);
        if browser_prompt_enabled(bot_id, bot_inherited_worker) {
            if let Some(prompt) = crate::orchestration::browser_system_prompt() {
                prompts.push(prompt);
            }
        }
    }
    // The folder's own name is its scope: `ensure_session_dir` chose it, and the text must name the folder `MT_CHAT_VISUALS_DIR` points at.
    if let Some(prompt) = visuals_dir
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .and_then(visuals_prompt)
    {
        prompts.push(prompt);
    }
    // A person's chat — not a Bot's, whose preamble already says this: keep choices clickable instead of writing them out as `Q1 = (a) …` prose.
    if bot_id.is_none() {
        prompts.push(crate::chat_visuals::asking_prompt().to_string());
    }
    if let Some(prompt) = bot_id.and_then(|id| {
        tab_id.filter(|t| !t.is_empty()).and_then(|t| crate::host_spi::preamble_for_tab(id, t, false))
            .or_else(|| crate::host_spi::preamble_for_session(id, false))
    }) { prompts.push(prompt); }
    (!prompts.is_empty()).then(|| prompts.join("\n\n"))
}
/// Per-session Bot MCP runtime artifacts prepared just before spawning an agent. Zero global configuration files (`~/.claude*`, `~/.codex/config.toml`, `~/.pi/`) are ever touched: Claude receives a per-process temp `--mcp-config`, Codex receives `thread/start` `params.config` dotted overrides, and Pi receives a one-shot `MT_PI_BOT_TOOLS` env var immediately scrubbed by `pi-bot.ts`. RAII cleanup guard ensuring a temporary Claude `--mcp-config` file is always deleted on spawn error or automation run completion.
pub(super) struct TempFileGuard(pub(super) Option<PathBuf>);

impl TempFileGuard {
    pub(super) fn take(&mut self) -> Option<PathBuf> {
        self.0.take()
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}
pub(super) fn prepare_session_mcp_runtime(
    agent: Agent,
    owner_id: Option<&str>,
) -> crate::host_spi::SessionMcpConfig {
    let Some(owner_id) = owner_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return crate::host_spi::SessionMcpConfig::default();
    };
    crate::host_spi::resolve_mcp(owner_id, agent_kind(agent)).unwrap_or_default()
}

pub(super) fn merge_codex_thread_start_mcp_config(
    value: &mut Value,
    mcp_config: &serde_json::Map<String, Value>,
) {
    if mcp_config.is_empty() {
        return;
    }
    if value.get("method").and_then(Value::as_str) != Some("thread/start") {
        return;
    }
    let Some(params) = value.get_mut("params").and_then(Value::as_object_mut) else {
        return;
    };
    let config_entry = params
        .entry("config".to_string())
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if let Some(cfg_map) = config_entry.as_object_mut() {
        for (k, v) in mcp_config {
            cfg_map.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
}
pub(super) fn apply_pi_cache_env(command: &mut std::process::Command, agent: Agent) {
    if agent == Agent::Pi {
        // Pi compiles user extensions with jiti into {TEMP}/jiti. Concurrent Pi launches (chat + model probe, or two chats on a cold temp dir) race on those cache writes and fail with EBUSY on Windows, killing the session before it starts. Disabling the on-disk transform cache keeps each process self-contained.
        command.env("JITI_FS_CACHE", "false");
    }
}

pub(super) fn write_claude_mcp_json_temp(json: &Value) -> Result<PathBuf, String> {
    let path = std::env::temp_dir().join(format!(
        "mt-claude-mcp-{}-{}.json",
        std::process::id(),
        crate::state::mint_id("cfg")
    ));
    let bytes = serde_json::to_vec_pretty(json)
        .map_err(|error| format!("failed to serialize Claude MCP config: {error}"))?;
    mt_host::fs_atomic::atomic_write(&path, &bytes)?;
    Ok(path)
}
pub(super) fn spawn_agent_with_env(
    spec: &ChatProcessSpec,
    orch: Option<&crate::orchestration::LaunchContext>,
    visuals_dir: Option<&Path>,
    guidance: Option<&str>,
    policy: crate::execution_policy::SessionExecutionPolicy,
    mcp_runtime: &crate::host_spi::SessionMcpConfig,
    extra_env: Option<&[(String, String)]>,
    clear_env_keys: Option<&[String]>,
) -> Result<Child, String> {
    let agent = parse_agent(spec)?;
    let program = agent_program(agent)?;
    let mut args = build_args(spec);
    if agent == Agent::Pi {
        // Every pi extension this app ships rides one `-e` entry (`pi_ext.rs`): the title, the background-subagent roster the chat surface alone needs, and the parts that guide or gate a turn — all of them inert unless this launch exported their variables, so one fixed entry covers every chat. Never the user's pi configuration.
        args.extend(crate::pi_ext::chat_args());
    }
    if let Some(text) = guidance.filter(|_| agent == Agent::Claude) {
        // One `--append-system-prompt` for every text, so we never depend on how a particular Claude CLI build handles repeated flags.
        args.push("--append-system-prompt".into());
        args.push(text.to_string());
    }
    if agent == Agent::Claude {
        if let Some(disallowed) = crate::execution_policy::claude_disallowed_tools(policy) {
            args.push("--disallowedTools".into());
            args.push(disallowed.to_string());
        }
        if let Some(mcp_path) = mcp_runtime.claude_mcp_config_path.as_deref() {
            args.push("--mcp-config".into());
            args.push(mcp_path.to_string_lossy().into_owned());
        }
    }
    let mut command = agent_command(&program, &args, &spec.cwd)?;
    // See `claude_capability_env`: the gateway this CLI talks to rejects the mid-conversation tool-change blocks a resumed session sends.
    if agent == Agent::Claude {
        let existing = std::env::var("CLAUDE_CODE_MODEL_CAPABILITIES").ok();
        command.env(
            "CLAUDE_CODE_MODEL_CAPABILITIES",
            claude_capability_env(existing.as_deref()),
        );
        // The Agent SDK's `enableFileCheckpointing`: without it a stream-json host cannot rewind files at all ("File rewinding is not enabled."), which is what the rewind dialog's "Discard file changes" needs. The CLI's own `CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING` still wins.
        command.env("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "true");
    }
    // Every agent gets these: pi's extensions read them, and Claude's and Codex's shell commands inherit them — the guidance tells the model to use the variable.
    if let Some(dir) = visuals_dir {
        command.env("MT_CHAT_VISUALS_DIR", dir);
    }
    if let Some(ctx) = orch {
        let bot_inherited = crate::host_spi::is_bot_or_inherited_session(&ctx.session_id);
        match spec.bot_id.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(bot_id) => {
                crate::host_spi::record_bot_session_identity(&ctx.session_id, Some(bot_id));
                crate::host_spi::record_bot_session_identity(&spec.tab_id, Some(bot_id));
            }
            None if bot_inherited => {
                let bot = crate::host_spi::resolve_session_bot_id(&ctx.session_id);
                crate::host_spi::record_bot_worker_identity(&ctx.session_id, bot.as_deref());
            }
            None => {
                crate::host_spi::record_non_bot_session_identity(&ctx.session_id);
                crate::host_spi::record_non_bot_session_identity(&spec.tab_id);
            }
        }
        for (key, value) in crate::orchestration::env_for_launch(ctx) {
            if (spec.bot_id.is_some() || bot_inherited)
                && (key == "MT_BROWSER_CMD" || key == "MT_BROWSER_SCRIPT")
            {
                continue;
            }
            command.env(key, value);
        }
    }
    if let Some(bot_id) = spec.bot_id.as_deref() {
        command.env_remove("MT_BROWSER_CMD").env_remove("MT_BROWSER_SCRIPT").env_remove("MT_BROWSER_OPEN");
        if let Some(envs) = extra_env {
            for (key, value) in envs {
                if key == "MT_BROWSER_CMD" || key == "MT_BROWSER_SCRIPT" {
                    continue;
                }
                command.env(key, value);
            }
        } else {
            for (key, value) in crate::host_spi::env_for_session(bot_id, &spec.tab_id) {
                command.env(key, value);
            }
        }
    } else if orch.is_some_and(|ctx| crate::host_spi::is_bot_or_inherited_session(&ctx.session_id)) {
        command.env_remove("MT_BROWSER_CMD").env_remove("MT_BROWSER_SCRIPT");
    } else {
        let open = extra_env.and_then(|envs| envs.iter().find(|(k, _)| k == "MT_BROWSER_OPEN").map(|(_, v)| v == "1")).unwrap_or_else(crate::host_spi::browser_open);
        if open { command.env("MT_BROWSER_OPEN", "1"); } else { command.env_remove("MT_BROWSER_OPEN"); }
    }
    if agent == Agent::Pi {
        // The chat entry is one fixed set of parts, so a part this chat did not ask for is switched off by clearing the variable it gates on: a stale `MT_*` inherited from whatever shell launched this app must not turn on guidance that belongs to a parent's session.
        if orch.is_none() {
            command
                .env_remove("MT_ORCH_ROLE")
                .env_remove("MT_ORCH_CMD")
                .env_remove("MT_BROWSER_CMD")
                .env_remove("MT_BROWSER_SCRIPT");
        }
        if visuals_dir.is_none() {
            command.env_remove("MT_CHAT_VISUALS_DIR");
        }
        if spec.bot_id.is_none() {
            command.env_remove("MT_BOT_ID").env_remove("MT_BOT_HOME");
            let keys: Vec<String> = match clear_env_keys {
                Some(keys) => keys.to_vec(),
                None => crate::host_spi::cleared_env_keys(),
            };
            for key in keys {
                command.env_remove(key);
            }
        }
        if let Some(policy_env) = policy.as_env_str() {
            command.env("MT_BOT_EXEC_POLICY", policy_env);
        } else {
            command.env_remove("MT_BOT_EXEC_POLICY");
        }
        if let Some((env_key, payload)) = mcp_runtime.pi_mcp_env.as_ref() {
            command.env(env_key, payload);
        }
        apply_pi_cache_env(&mut command, agent);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to start {} ({program}): {e}", agent.command()))
}

